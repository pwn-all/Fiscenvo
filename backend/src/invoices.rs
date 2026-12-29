//! Invoices and credit notes: drafts, issuing (numbering + immutable snapshot), payments,
//! e-invoice submission, the dashboard and the VAT return helper.

pub(crate) mod charge;
pub(crate) mod credits;

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::calc::{self, Totals, round2};
use crate::company::{CompanyCtx, CompanyProfile, Role, load_asp, open_doc, seal_doc};
use crate::customers::{self, Customer};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, pint_ae, rfc3339, statements};

/// The payment means of the UAE list (PINT AE 1.0.5 codelist/UNCL4461.gc, MoF guidelines §12.2(19)): instrument not
/// defined (a deemed supply, nothing is paid), cash, cheque, banker's draft, credit transfer, direct debit, credit
/// card, debit card, online payment service.
pub const PAYMENT_MEANS: [&str; 9] = ["1", "10", "20", "21", "30", "49", "54", "55", "68"];
pub const EXEMPTION_CODES: [&str; 4] = ["DL8.46.1", "DL8.46.2", "DL8.46.3", "DL8.46.4"];
pub const RC_GOODS: [&str; 6] = ["DL8.48.3.1", "DL8.48.3.2", "DL8.48.3.3", "DL8.48.8.1", "DL8.48.8.2", "DL8.48.8.3"];
/// Metal scrap (Cabinet Decision 153/2025): its buyer declares for each supply (FTA VATP047).
pub const RC_SCRAP: &str = "DL8.48.8.3";

/// The first day the domestic reverse charge applies to supplies of `goods` (`RC_GOODS`): gold and diamonds from 1 June
/// 2018 (Cabinet Decision 25/2018), other precious metals and stones, under the same code, from 26 February 2025 (Cabinet
/// Decision 127/2024); electronic devices from 30 October 2023 (Cabinet Decision 91/2023, VATP034); metal scrap from 14
/// January 2026 (Cabinet Decision 153/2025, VATP047); oil, gas and hydrocarbons since VAT began (Decree-Law Art. 48(3)).
fn rc_since(goods: &str) -> Date {
    match goods {
        "DL8.48.8.1" => time::macros::date!(2018 - 06 - 01),
        "DL8.48.8.2" => time::macros::date!(2023 - 10 - 30),
        RC_SCRAP => time::macros::date!(2026 - 01 - 14),
        _ => time::macros::date!(2018 - 01 - 01),
    }
}

/// The Incoterms 2020 rules, BTAE-22's codes.
pub const INCOTERMS: [&str; 11] = ["EXW", "FCA", "CPT", "CIP", "DAP", "DPU", "DDP", "FAS", "FOB", "CFR", "CIF"];
pub const CREDIT_REASONS: [&str; 6] = ["DL8.61.1.A", "DL8.61.1.B", "DL8.61.1.C", "DL8.61.1.D", "DL8.61.1.E", "VD"];
/// The Art. 61(1) cases that can raise the tax on a supply: the tax treatment changed, the consideration
/// went up, or too little tax was charged.
pub const DEBIT_REASONS: [&str; 3] = ["DL8.61.1.B", "DL8.61.1.C", "DL8.61.1.E"];
/// Number prefix of self-billed invoices, a series of their own (Executive Regulation Art. 59(1)(d)).
pub const SELF_BILLING_PREFIX: &str = "SB-";
/// Number prefix of self-billed credit notes, a series of their own like other credit notes.
pub const SELF_BILLING_CREDIT_PREFIX: &str = "SBCN-";

/// A normal series with this prefix plus a numeric counter could generate a self-bill number.
pub fn self_billing_series(prefix: &str) -> bool {
    [SELF_BILLING_PREFIX, SELF_BILLING_CREDIT_PREFIX]
        .iter()
        .any(|p| prefix.strip_prefix(p).is_some_and(|tail| tail.bytes().all(|c| c.is_ascii_digit())))
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// The original goods, consideration and tax a margin credit reverses, frozen on issue.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MarginPart {
    pub sale: Uuid,
    pub index: usize,
    pub amount: Decimal,
    pub qty: Decimal,
    pub vat: Decimal,
    pub vat_aed: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Line {
    pub description: String,
    pub name: Option<String>,
    pub item_type: String,
    pub hs_code: Option<String>,
    /// Service accounting code (PINT AE BTAE-17), from the item: required for services under PINT AE 1.0.4 only
    /// (`pint_ae::VERSIONS`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_code: Option<String>,
    pub quantity: Decimal,
    pub unit_code: String,
    pub unit_price: Decimal,
    pub discount_percent: Option<Decimal>,
    pub tax_category: String,
    pub exemption_code: Option<String>,
    pub rc_goods_type: Option<String>,
    pub gtin: Option<String>,
    /// Catalogue item this line sells; stock-tracked items move inventory when the invoice is issued.
    pub item_id: Option<Uuid>,
    /// Project the line bills (project profitability).
    pub project_id: Option<Uuid>,
    /// Bills time or a cost of its project, not its fixed fee: set on the lines `projects::invoice_project` makes for them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub project_work: bool,
    /// The fixed asset this line sells (an id of the register: a manual asset or a capitalised purchase). Its net
    /// is the disposal's proceeds and goes to the disposal, not to sales (docs/LEDGER.md "Selling a fixed asset").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<Uuid>,
    /// An out-of-scope line (`O`) for a supply made outside the UAE that would be taxable had it been made here
    /// (Decree-Law Art. 54(1)(b)): it counts as a taxable supply in the supplies-based recovery percentage of tax years
    /// commencing after 1 October 2027 (`recovery::Docs::supplies`). Nothing else reads it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub would_be_taxable: bool,
    /// The total of many sales (or refunds) kept elsewhere: its quantity counts no goods, so a credit note of it is
    /// limited by value only (`credits::Balance`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub summary: bool,
    /// Profit margin scheme (`N` lines): what one unit cost when it was bought, in the document's currency,
    /// with the purchase costs whose input tax could not be recovered (Executive Regulation Art. 29(4)-(5)).
    pub purchase_price: Option<Decimal>,
    /// The sales order line (or standalone delivery note line) this line bills (docs/SALES-ORDERS.md). Goods
    /// billed this way left stock with their delivery note, so the invoice moves none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_line: Option<OrderLine>,
    /// Deducts the advance invoiced on this deposit invoice: quantity −1, the advance as the unit price, in the
    /// deposit's tax category (Executive Regulation Art. 19: its tax was due when the advance was invoiced).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deposit_id: Option<Uuid>,
    /// The exchange rate of that deposit, set on issue (`orders::check_invoice`): a foreign-currency advance
    /// leaves 2400 at the rate it came in at (IAS 21.23, IFRIC 22), so nothing is stranded there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deposit_rate: Option<Decimal>,
    /// What the line takes out of 2400 in AED when not its net at `deposit_rate`, set on issue: the line that
    /// leaves nothing of a foreign deposit (or, on a credit note, of what its invoice deducted) takes the AED
    /// left there, so rounding the parts strands nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deposit_aed: Option<Decimal>,
    /// Batches, serials and bins of a stock item's units (docs/ITEMS.md "Batches, serials and bins"); filled in
    /// and frozen when the document is issued.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<crate::items::LotLine>,
    /// A kit's components per unit, frozen when the document is issued (its sale issues them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<crate::items::Component>,
    /// Different compositions on one billed line, in delivery order. A uniform line uses components.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kit_deliveries: Vec<KitDelivery>,
    /// The item's custom fields marked "print", frozen when the document is issued: on the PDF and as PINT AE
    /// item attributes (IBG-32). Set by the app only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attribute>,
    /// Country of origin of the goods (IBT-159, ISO 3166-1), for an export's e-invoice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_country: Option<String>,
    /// Profit margin scheme (`N` lines): the purchases the goods were bought with, and the costs of buying them whose
    /// input tax was not recovered (Executive Regulation Art. 29(5)); their cost is the purchase price.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub margin_sources: Vec<Uuid>,
    /// Total allocated cost in document currency, before rounding a unit price for display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_cost: Option<Decimal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub margin_credit: Vec<MarginPart>,
    /// Retention left off this tax invoice (B151, `Retention::vat` "on_release"): quantity −1, what is withheld as the
    /// price, in one tax category. Set by the app from the invoice's `retention` (`normalize`); work certified all the
    /// same, so the ledger books it in retention receivable (1105), not as less revenue.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retention: bool,
    /// Bills retention withheld on this earlier invoice ("on_release"), released now: the ledger takes it out of
    /// retention receivable instead of booking revenue again (docs/SALES-ORDERS.md "Retention").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_of: Option<Uuid>,
    /// The exchange rate of that invoice, set on issue: the retention leaves 1105 at the rate it came in at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_rate: Option<Decimal>,
    /// What the line takes out of 1105 in AED (as its net is signed) when not its net at `retention_rate`, set on issue:
    /// the release that leaves nothing of a foreign retention takes the AED left there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_aed: Option<Decimal>,
    /// The fils a line of a progress certificate is more (or less) than its quantity at its price, so the certificates
    /// of a contract add up to it (`orders::certified_rounding`); a credit note of it copies them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rounding: Option<Decimal>,
    /// The income account its revenue is booked to (B116, docs/LEDGER.md "Income accounts"): an income account of the
    /// chart, from its item's sales account when left out; none: sales (4000). Lines that book no revenue (a deposit
    /// deducted, an asset sold, retention) have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Tracking dimension values (B115, docs/DIMENSIONS.md): its revenue and cost of sales are reported in them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

impl Line {
    /// An advance deduction or retention moves a balance without supplying more goods or services.
    pub(crate) fn is_supply(&self) -> bool {
        self.deposit_id.is_none() && !self.retention && self.retention_of.is_none()
    }
}

/// A quantity of kits delivered with the same components per unit.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct KitDelivery {
    pub quantity: Decimal,
    pub components: Vec<crate::items::Component>,
}

impl KitDelivery {
    pub(crate) fn add(parts: &mut Vec<Self>, quantity: Decimal, components: &[crate::items::Component]) {
        if let Some(last) = parts.last_mut().filter(|x| x.components == components) {
            last.quantity += quantity;
        } else {
            parts.push(Self { quantity, components: components.to_vec() });
        }
    }
}

impl Line {
    pub(crate) fn freeze_kits(&mut self, mut parts: Vec<KitDelivery>) {
        self.components = if parts.len() == 1 { parts.remove(0).components } else { Vec::new() };
        self.kit_deliveries = parts;
    }

    pub(crate) fn kit_units(&self) -> impl Iterator<Item = (Decimal, &[crate::items::Component])> {
        std::iter::once((self.quantity, self.components.as_slice()))
            .filter(|_| self.kit_deliveries.is_empty())
            .chain(self.kit_deliveries.iter().map(|p| (p.quantity, p.components.as_slice())))
    }
}

/// A line of a sales order (or of a standalone delivery note): the document's id and the line's index.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OrderLine {
    pub id: Uuid,
    pub line: u32,
}

/// Units an issued invoice bills of one line of a delivery note (`InvoiceDoc::billed_deliveries`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct BilledDelivery {
    pub order_line: OrderLine,
    pub note: Uuid,
    /// The index of the note's line.
    pub line: u32,
    pub quantity: Decimal,
    /// The units of that line before them. None on invoices issued before it was kept: they took the first that waited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Decimal>,
}

/// A custom field printed on a document (docs/CUSTOMIZATION.md): its English and Arabic label and the value.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Attribute {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_ar: Option<String>,
    pub value: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CreditNoteRef {
    pub original_invoice_id: Option<Uuid>,
    pub original_number: Option<String>,
    pub original_issue_date: Option<String>,
    /// For an invoice issued elsewhere, its AED supply value after earlier credits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_aed: Option<Decimal>,
    pub reason_code: String,
    pub reason: Option<String>,
    /// A credit note: the day of the event it records (the supply cancelled, the price reduced, the goods returned:
    /// Decree-Law Art. 61(1)), from which it is due within 14 days (Art. 62(2)). A debit note: the day
    /// the increase was identified (Art. 62(1)). Defaults to the note's own date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_date: Option<String>,
    /// A credit note for several invoices (MoF e-invoicing guidelines §12.2(3)): the other invoices it also credits,
    /// after the original (IBG-03 is 0..n). Each is an issued invoice of the same buyer, currency and rate; the
    /// credit settles them in order (docs/E-INVOICING.md "One credit note for several invoices").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<InvoiceRef>,
    /// Per invoice, original first. Only set at issue, after previous credits are accounted for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<CreditValue>,
}

/// Executive Regulation Art. 60(1)(e). The tax is what's shown to the customer, excluding
/// the supplier's own profit margin VAT.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CreditValue {
    pub before_aed: Decimal,
    pub corrected_aed: Decimal,
    pub vat_aed: Decimal,
}

/// An earlier invoice a document names (IBG-03 "Preceding invoice reference"): its id here, its number and date.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct InvoiceRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invoice_id: Option<Uuid>,
    pub number: String,
    pub issue_date: String,
}

/// A file embedded in the e-invoice (IBG-24, `InvoiceInput::attachments`), frozen on issue: the version of the file
/// then, so the XML generated later carries exactly what was issued (checked against its SHA-256).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Embedded {
    pub file_id: Uuid,
    pub version_id: Uuid,
    pub filename: String,
    pub mime: String,
    pub size: u32,
    pub sha256: String,
}

/// A sale our customer recorded for us under a self-billing agreement (Executive Regulation Art. 59(9), 60(4); MD
/// 243/2025 Art. 9): its tax invoice or credit note, received as an e-invoice (389 or 261) and booked from it. The
/// buyer transmits it, never we (docs/E-INVOICING.md "Self-billed by your customers").
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RaisedByBuyer {
    /// The buyer's number for it (ours adds the buyer's TRN, as buyers' series can overlap).
    pub number: String,
    /// The received document (Incoming e-invoices), whose XML is the e-invoice.
    pub inbound_id: Uuid,
}

/// Where the goods go (IBG-13 "Deliver to", docs/E-INVOICING.md "Deliver to and free-zone beneficiaries"): an e-commerce supply
/// names its delivery address (ibr-142-ae), an export to a buyer with a UAE address the place abroad (ibr-152-ae), and
/// a triangular sale the recipient of the goods (MoF guidelines §12.2(12)). Also a customer's saved delivery addresses.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Delivery {
    /// Deliver-to party name (IBT-070).
    pub party_name: Option<String>,
    /// The recipient's TRN or TIN, or its identifier abroad ("Delivery to Party ID").
    pub party_id: Option<String>,
    /// IBG-15: like every PINT AE address, with a street, a city and an emirate or region.
    pub address: Option<crate::company::Address>,
    /// Delivery emirate for consumer orders or summaries without a full address (VATP033).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emirate: Option<String>,
    /// Actual delivery date (IBT-072).
    pub date: Option<String>,
}

impl Delivery {
    pub(crate) fn normalize(&mut self) {
        self.party_id = self.party_id.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
        if let Some(a) = &mut self.address {
            a.normalize();
            self.emirate = None;
        } else {
            self.emirate = self.emirate.take().map(|e| e.trim().to_ascii_uppercase()).filter(|e| !e.is_empty());
        }
    }

    pub fn validate(&self, e: &mut Errors, p: &str) {
        e.opt_text(&format!("{p}party_name"), &self.party_name, 200);
        e.opt_text(&format!("{p}party_id"), &self.party_id, 50);
        // A deliver-to party has a name (PINT AE syntax: cac:DeliveryParty/cac:PartyName 1..1).
        if self.party_id.is_some() && self.party_name.is_none() {
            e.add(format!("{p}party_name"), "required");
        }
        if let Some(a) = &self.address {
            a.validate(e, &format!("{p}address."));
        }
        if self.emirate.as_deref().is_some_and(|em| !v::EMIRATES.contains(&em)) {
            e.add(format!("{p}emirate"), "invalid");
        }
        opt_date(e, &format!("{p}date"), &self.date);
    }
}

/// The beneficiary of a free-zone supply when it is not the buyer (BTAE-01): who ultimately uses, consumes or owns what
/// is supplied (MoF guidelines §10.4 scenario 1, §12.2(26)), by its TRN or TIN, or abroad an identifier of its own
/// jurisdiction (§18.3.4). Left out, the buyer is the beneficiary (`pint_ae::beneficiary_id`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Beneficiary {
    pub name: Option<String>,
    pub id: String,
}

/// Retention (B151, docs/SALES-ORDERS.md "Retention"): a share of the work certified on an invoice (the net of its
/// lines before advance deductions) that the customer holds back until the work is complete or the defects-liability
/// period ends. On a sales order, the terms each of its invoices takes.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Retention {
    pub percent: Decimal,
    /// At most this much withheld, in the document's currency: on one invoice, or on an order on all its invoices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<Decimal>,
    /// `upfront`: VAT on the whole amount now; the retention is a part of the receivable not yet due (1105), released
    /// later without VAT. `on_release`: left off this tax invoice and out of its VAT, invoiced with VAT when it is
    /// released, due or paid, and at the latest a year after the work (Decree-Law Art. 26(1); FTA guide VATGRE1).
    pub vat: String,
    /// When it is due back: shares of it by date (half at completion, half when the defects-liability period ends).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub schedule: Vec<RetentionDue>,
}

pub const RETENTION_VAT: [&str; 2] = ["upfront", "on_release"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RetentionDue {
    pub date: String,
    pub percent: Decimal,
}

/// A progress certificate (B151): the work certified on the order to date, before this invoice, and so this
/// invoice's part, net of VAT in the order's currency. Set by the app when an order's progress is invoiced, and again
/// on issue.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Certificate {
    pub number: u32,
    pub order_number: String,
    /// The order's net (the contract value).
    pub contract: Decimal,
    pub to_date: Decimal,
    pub previous: Decimal,
}

/// The contract an invoice bills under (B106; PINT AE IBT-012 and BTAE-05, MoF guidelines §12.2(18)): its reference
/// and value, typed on the document, or on issue taken from a customer contract of the CRM that links the invoice.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ContractRef {
    pub reference: String,
    /// In the document's currency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Decimal>,
}

/// The billing frequencies of PINT AE's FreqBilling code list (IBT-008, ibr-005-ae): daily, weekly, every 15 days,
/// monthly, every 45 and 60 days, quarterly, yearly, half-yearly and other (which a note must explain, ibr-160-ae).
pub const BILLING_FREQUENCIES: [&str; 10] = ["DLY", "WKY", "Q15", "MTH", "Q45", "Q60", "QTR", "YRL", "HYR", "OTH"];

/// What became of retention withheld "upfront" (B151): released (it is due now) or written off (never to be paid).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RetentionEvent {
    pub id: Uuid,
    pub date: String,
    /// In the document's currency.
    pub amount: Decimal,
    /// `release` or `write_off`.
    pub kind: String,
    /// A write-off's bad-debts account (role 6950, `ledger::role_code`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A write-off that leaves nothing of a foreign retention other invoices released a part of: the AED left in 1105.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aed: Option<Decimal>,
}

/// The editable part of an invoice (`InvoiceInput` in docs/API.md).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct InvoiceInput {
    pub kind: String,
    pub customer_id: Option<Uuid>,
    pub issue_date: String,
    pub due_date: Option<String>,
    pub supply_date: Option<String>,
    /// Actual dispatch from stock, independent of the invoice's VAT tax point. Frozen on issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stock_release_date: Option<String>,
    pub currency: String,
    pub exchange_rate: Option<Decimal>,
    pub transaction_flags: String,
    pub purchase_order: Option<String>,
    pub buyer_reference: Option<String>,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    pub payment_means: String,
    pub credit_note: Option<CreditNoteRef>,
    /// Makes an invoice a debit note: the additional tax invoice the supplier issues when the tax on an
    /// issued invoice goes up (Federal Decree-Law 8/2017 Art. 62(1)). PINT AE has no debit-note type, so
    /// it stays an invoice (380/480) that references the original (IBG-03). Only on `kind: invoice`.
    pub debit_note: Option<CreditNoteRef>,
    pub lines: Vec<Line>,
    pub notes: Option<String>,
    pub terms: Option<String>,
    /// Stock location the goods leave from (or return to); set on issue when a line has a catalogue item.
    pub location_id: Option<Uuid>,
    /// Disclosed agent billing: the contact we sell for, in its name and on its behalf (Decree-Law Art. 9(1),
    /// Executive Regulation Art. 59(11)). Sets transaction flag 6; its TRN is the Principal ID (BTAE-14).
    pub principal_id: Option<Uuid>,
    /// Profit margin scheme: the user confirms the conditions of Executive Regulation Art. 29(1)-(3) for every
    /// line (eligible goods, how they were bought, no tax invoice showing VAT). Asked on issue; the app cannot
    /// know how the goods were bought.
    pub margin_confirmed: bool,
    /// The sales order this document bills or takes an advance for (docs/SALES-ORDERS.md).
    pub sales_order_id: Option<Uuid>,
    /// A tax invoice for an advance payment (Decree-Law Art. 25(7)): its net is a customer advance (2400),
    /// not revenue, until a later invoice deducts it (`Line::deposit_id`).
    pub deposit: bool,
    /// Custom fields of sales documents (docs/CUSTOMIZATION.md); never in the PINT AE XML.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// The emirate of the establishment that makes the supply (Executive Regulation Art. 72(2)), the VAT 201 box
    /// 1a-1g of its standard-rated lines. Set on issue when empty: its stock location's emirate, else the
    /// company's. Documents issued without it count in the company's emirate.
    pub emirate: Option<String>,
    /// Deliver-to (IBG-13), see [`Delivery`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// The free-zone beneficiary (BTAE-01) when it is not the buyer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beneficiary: Option<Beneficiary>,
    /// Why the transaction is excluded from e-invoicing (`mandate::EXCLUSIONS`, MD 243/2025 Art. 4(1) as replaced by
    /// MD 269/2026): chosen on the draft, or found on issue (`mandate::on_issue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub einvoice_excluded: Option<String>,
    /// Confirmation of the conditions of MD 269/2026, including its commencement for this transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusion_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub customs_value_aed: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub customs_cleared_on: Option<String>,
    /// Metal scrap sold under the reverse charge: when the buyer's declarations for this supply were received (FTA
    /// VATP047: one for each supply; docs/TAX-FILING.md "Domestic reverse charge").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rc_declared_on: Option<String>,
    /// The export's customs declaration (BTAE-21) and its Incoterms rule (BTAE-22), printed in the e-invoice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customs_declaration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incoterms: Option<String>,
    /// The tax-free tag of a sale to a tourist under the Tax Refunds for Tourists Scheme (Cabinet Decision 41/2018).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_free_tag: Option<String>,
    /// Discounts and charges on the whole document (IBG-20/21), each in one VAT category (`calc::Adjustment`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adjustments: Vec<calc::Adjustment>,
    /// Supporting documents from Files embedded in the e-invoice (IBG-24): at most 5, 5 MB in all (`ATTACHMENTS_MAX`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Uuid>,
    /// Embed the invoice's own PDF in the e-invoice too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub embed_pdf: bool,
    /// Why an e-invoice carries another date than the day it is issued (a tax invoice issued on paper while the
    /// e-invoicing system was down, MoF e-invoicing guidelines App. 3 §15.3): without it, such a date is refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_date_reason: Option<String>,
    /// Retention held back on this invoice (or, on a sales order, on each of its invoices): [`Retention`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// A sales order: the share of each invoice's net its deposits recover (B151), instead of all that is left of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advance_recovery: Option<Decimal>,
    /// A progress certificate of its sales order ([`Certificate`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
    /// How often a continuous supply is billed (IBT-008, `BILLING_FREQUENCIES`), with the period it covers
    /// (`period_start`, `period_end`). Recurring runs of a continuous supply set it from their schedule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billing_frequency: Option<String>,
    /// The contract it bills under ([`ContractRef`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contract: Option<ContractRef>,
}

/// At most this many files, PDF included, and this many bytes of attachments in one e-invoice (IBG-24).
pub const ATTACHMENTS_MAX: (usize, usize) = (5, 5 * 1024 * 1024);
/// The file types an e-invoice may embed (PINT AE ibr-cl-24) that Files keeps.
pub const ATTACHMENT_TYPES: [&str; 5] = [
    "application/pdf",
    "image/png",
    "image/jpeg",
    "text/csv",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
];

impl Default for InvoiceInput {
    fn default() -> Self {
        Self {
            kind: "invoice".into(),
            customer_id: None,
            issue_date: String::new(),
            due_date: None,
            supply_date: None,
            stock_release_date: None,
            currency: "AED".into(),
            exchange_rate: None,
            transaction_flags: "00000000".into(),
            purchase_order: None,
            buyer_reference: None,
            period_start: None,
            period_end: None,
            payment_means: "30".into(),
            credit_note: None,
            debit_note: None,
            lines: Vec::new(),
            notes: None,
            terms: None,
            location_id: None,
            principal_id: None,
            margin_confirmed: false,
            sales_order_id: None,
            deposit: false,
            custom_fields: Default::default(),
            emirate: None,
            delivery: None,
            beneficiary: None,
            einvoice_excluded: None,
            exclusion_evidence: None,
            customs_value_aed: None,
            customs_cleared_on: None,
            rc_declared_on: None,
            customs_declaration: None,
            incoterms: None,
            tax_free_tag: None,
            adjustments: Vec::new(),
            attachments: Vec::new(),
            embed_pdf: false,
            issue_date_reason: None,
            retention: None,
            advance_recovery: None,
            certificate: None,
            billing_frequency: None,
            contract: None,
        }
    }
}

/// The payment terms of upfront retention (B151), for the e-invoice (IBT-020) and the PDF: the invoice is taxed and
/// billed in full, this part of it is paid when released.
pub fn retention_terms(input: &InvoiceInput, t: &Totals) -> Option<String> {
    let r = input.retention.as_ref().filter(|r| r.vat == "upfront")?;
    let amount = input.retention_withheld(t);
    let due: Vec<String> = r.schedule.iter().map(|d| format!("{}% on {}", d.percent.normalize(), d.date)).collect();
    let due = if due.is_empty() { String::new() } else { format!(": {}", due.join(", ")) };
    Some(format!(
        "Retention {}% ({} {}) is withheld from this amount and payable when released{due}",
        r.percent.normalize(),
        input.currency,
        crate::sales::grouped(amount)
    ))
}

/// What retention withholds of the work certified `base` (B151): its percent, rounded, at most its cap.
pub fn withheld(r: &Retention, base: Decimal) -> Decimal {
    let amount = round2(base * r.percent / Decimal::ONE_HUNDRED);
    r.cap.map_or(amount, |c| amount.min(round2(c))).max(round2(Decimal::ZERO))
}

/// Net work certified per tax category and exemption reason. Keep a representative line
/// for each treatment, excluding advances, retention deductions and releases.
fn certified<'a>(lines: &'a [Line], t: &[calc::LineTotals]) -> Vec<(&'a Line, Decimal)> {
    let mut out: Vec<(&Line, Decimal)> = Vec::new();
    for (l, lt) in lines.iter().zip(t) {
        if !l.is_supply() {
            continue;
        }
        match out.iter_mut().find(|(c, _)| c.tax_category == l.tax_category && c.exemption_code == l.exemption_code) {
            Some((_, b)) => *b += lt.net,
            None => out.push((l, lt.net)),
        }
    }
    out
}

/// Leave on-release retention off a tax invoice in proportion to each treatment's
/// certified work, rounding cumulative shares to the exact contractual amount.
pub(crate) fn retention_lines(lines: &[Line], r: &Retention) -> Vec<Line> {
    let t = calc::compute(lines, &[], Decimal::ONE);
    let parts: Vec<_> = certified(lines, &t.lines).into_iter().filter(|(_, b)| *b > Decimal::ZERO).collect();
    let base: Decimal = parts.iter().map(|(_, b)| *b).sum();
    let total = withheld(r, base);
    let mut share = calc::running_shares(total, base);
    let mut out = Vec::new();
    for (line, b) in parts {
        let amount = share(b);
        if amount > Decimal::ZERO {
            out.push(Line {
                description: format!("Less retention {}% (invoiced when released)", r.percent.normalize()),
                item_type: "S".into(),
                quantity: Decimal::NEGATIVE_ONE,
                unit_code: "C62".into(),
                unit_price: amount,
                exemption_code: line.exemption_code.clone(),
                tax_category: line.tax_category.clone(),
                retention: true,
                ..Default::default()
            });
        }
    }
    out
}

impl InvoiceInput {
    /// A replacement draft cannot take over a recorded disposal.
    pub(crate) fn reissue_blocked(&self) -> bool {
        self.lines.iter().any(|l| l.asset_id.is_some())
    }

    /// Bills goods that left on a delivery note: the invoice moved no stock, so its re-issue brings none back.
    pub(crate) fn bills_deliveries(&self) -> bool {
        self.lines.iter().any(|l| l.order_line.is_some() && l.item_type != "S")
    }

    /// A percentage on the document is of the work, retention left off it included.
    pub(crate) fn discount_before_retention(&mut self) {
        let retained = self.lines.iter().any(|l| l.retention);
        for a in &mut self.adjustments {
            a.before_retention = retained && a.percent.is_some();
        }
    }

    /// The value of each line at the exchange rate `fx`, each category's own allowances and charges shared over its
    /// supplies ([`InvoiceDoc::line_values_aed`]). `t`: its totals.
    pub(crate) fn line_values(&self, t: &Totals, fx: Decimal) -> Vec<Decimal> {
        let mut values: Vec<_> = t.lines.iter().map(|l| round2(l.net * fx)).collect();
        for b in &t.breakdown {
            let change: Decimal = self
                .adjustments
                .iter()
                .zip(&t.adjustments)
                .filter(|(a, _)| a.tax_category == b.category && !a.on_behalf)
                .map(|(a, x)| if a.charge { x.amount } else { -x.amount })
                .sum();
            if change.is_zero() {
                continue;
            }
            let eligible = self
                .lines
                .iter()
                .zip(&t.lines)
                .enumerate()
                .filter(|(_, (l, x))| l.tax_category == b.category && l.is_supply() && x.net > Decimal::ZERO);
            let total: Decimal = eligible.clone().map(|(_, (_, x))| x.net).sum();
            let net = round2((total + change) * fx);
            let mut share = calc::running_shares(net, total);
            for (i, (_, x)) in eligible {
                values[i] = share(x.net);
            }
        }
        values
    }

    /// A note takes its percentages of what its invoice took them of (`calc::Adjustment::before_retention`).
    fn percentages_as(&mut self, original: &Self) {
        if original.adjustments.iter().any(|a| a.percent.is_some() && !a.before_retention) {
            self.adjustments.iter_mut().for_each(|a| a.before_retention = false);
        }
    }

    /// What its retention withholds (B151), in its currency: upfront, `withheld` of the work it certifies; on release,
    /// what its retention lines leave off.
    pub fn retention_withheld(&self, t: &Totals) -> Decimal {
        match self.retention.as_ref().filter(|r| r.vat == "upfront") {
            Some(r) => withheld(r, certified(&self.lines, &t.lines).iter().map(|(_, b)| *b).sum()),
            None => {
                -self.lines.iter().zip(&t.lines).filter(|(l, _)| l.retention).map(|(_, lt)| lt.net).sum::<Decimal>()
            }
        }
    }

    /// The contract percentage is based on certified work, but only the net
    /// consideration after discounts and advance deductions can be held.
    pub(crate) fn check_upfront(&self, t: &Totals) -> AppResult<()> {
        if self.retention.as_ref().is_some_and(|r| r.vat == "upfront")
            && self.retention_withheld(t) > t.tax_exclusive - t.on_behalf
        {
            return Err(AppError::field("retention.percent", "out_of_range"));
        }
        Ok(())
    }

    /// Transaction flag `i` (BTAE-02, `pint_ae::FLAG_*`).
    pub fn flag(&self, i: usize) -> bool {
        self.transaction_flags.as_bytes().get(i) == Some(&b'1')
    }
    /// A profit margin scheme invoice (flag 3, every line `N`).
    pub fn margin(&self) -> bool {
        self.flag(pint_ae::FLAG_MARGIN)
    }
    /// Billed as a disclosed agent for `principal_id` (flag 6): the principal's supply, not ours.
    pub fn agent(&self) -> bool {
        self.flag(pint_ae::FLAG_AGENT)
    }
    /// Art. 9(1): only the principal reports a disclosed agent's supplies.
    fn same_principal(&self, other: &Self) -> bool {
        self.agent() == other.agent() && self.principal_id == other.principal_id
    }

    /// A deemed supply (flag 2, Decree-Law Art. 11): goods or services given away or put to private use.
    pub fn deemed(&self) -> bool {
        self.flag(pint_ae::FLAG_DEEMED)
    }
    /// A credit note: a sales one, or a self-billed one (`self_billed` with a credit-note reference, raised by us as
    /// the buyer: Executive Regulation Art. 60(4)).
    pub fn credit(&self) -> bool {
        self.kind == "credit_note" || (self.kind == "self_billed" && self.credit_note.is_some())
    }
    /// Only a rate entered for the same date of supply carries over (VAT Law Art. 69).
    /// A credit note reverses its original at the original rate.
    pub(crate) fn reset_rate(&mut self, rated_on: Option<&str>) {
        let supply = self.supply_date.as_deref().unwrap_or(&self.issue_date);
        if !self.credit() && rated_on != Some(supply) {
            self.exchange_rate = None;
        }
    }

    pub(crate) fn set_flag(&mut self, i: usize, on: bool) {
        let f = &mut self.transaction_flags;
        // Before validation the string may be anything: only a well-formed position is touched.
        if f.len() == 8 && f.is_ascii() {
            f.replace_range(i..i + 1, if on { "1" } else { "0" });
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Payment {
    pub id: Uuid,
    pub date: String,
    pub amount: Decimal,
    pub method: String,
    pub reference: Option<String>,
    /// Recorded automatically from an online payment (Stripe).
    pub online: bool,
    /// The online provider that reported it (`stripe` or `plugin:<install id>`): with `reference` the
    /// receipt's identity. None on manual payments and on online ones recorded before it was kept.
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payout: Option<Box<crate::payments::Payout>>,
    /// Credit applied between an invoice and a credit note: the other document's id. The same entry
    /// (same id) sits on both documents and no money moves. On a credit note, entries without it are
    /// refunds paid back to the customer.
    pub applied_with: Option<Uuid>,
    /// The ledger code of the account the money went to (or left): the bank account whose statement line this
    /// payment is (recorded by a bank reconciliation), a payment provider's clearing account (B062), or the account a
    /// member recorded it into (a bank account, 1000 cash, undeposited funds); else the method decides
    /// (`ledger::payment_account`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// AED per unit of the document's currency the money was worth when it was received or paid (B063): its difference
    /// from the document's rate is a realised exchange difference (IAS 21.28). On credit applied, the other document's
    /// rate. `None`: the document's rate (AED documents, payments recorded before rates were kept).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<Decimal>,
    /// The day whose rate the provider did not give when this was recorded (`fx::fill_missing` looks again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_missing: Option<String>,
    /// Money in hand (cash, a cheque in undeposited funds) a bank line deposited (B064); a cheque of the register cleared
    /// by a bank line, or by hand (`line` nil).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deposit: Option<Deposit>,
    /// The cheque of the register (B085, `cheques.rs`) this payment is, or returns when negative (a bounce, a partial
    /// payment or a return reverses it on its own day). Recorded and changed only by the register.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cheque: Option<Uuid>,
    /// On new returns only. Keep earlier settlements as posted, including their exchange rounding.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reverse_settlement: bool,
    /// Its receipt voucher number (a refund's payment voucher number), given once when first printed (B087).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voucher: Option<String>,
    /// What remained when the receipt was numbered. A later refund must not change its evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voucher_balance: Option<Decimal>,
}

/// Where money in hand was deposited: the bank line, its account's ledger code and its date.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Deposit {
    pub line: Uuid,
    pub account: String,
    pub date: String,
}

/// A document's e-invoice (docs/E-INVOICING.md "Transmission"): its status at the provider (`not_sent`,
/// `queued` for a retry, `submitted`, `accepted`, `rejected`, `failed`) and what the provider said.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EInvoiceState {
    pub status: String,
    pub asp_ref: Option<String>,
    pub message: Option<String>,
    pub updated_at: Option<String>,
    /// The provider that answered and its environment (`asp::environment`); absent on states recorded before
    /// they were kept ([`Self::env`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Peppol delivery to the buyer (corner 4): `pending`, `delivered`, `accepted`, `rejected` or `not_required`
    /// (a predefined endpoint: reported only). `None`: the provider has not said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange: Option<Track>,
    /// Reporting of its Tax Data Document to the FTA (corner 5): `pending`, `reported`, `failed` or
    /// `not_required`. `None`: the provider has not said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reporting: Option<Track>,
    /// When the provider took this transmission and when the buyer's side first had it.
    /// After delivery it can only be corrected by a credit note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<String>,
    /// The latest hand-overs to the provider, failed ones included: evidence of an outage (MoF E-invoicing
    /// Guidelines App. 3 §15.3) and the pace of the retries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
}

impl Default for EInvoiceState {
    fn default() -> Self {
        Self {
            status: "not_sent".into(),
            asp_ref: None,
            message: None,
            updated_at: None,
            provider: None,
            environment: None,
            service: None,
            exchange: None,
            reporting: None,
            sent_at: None,
            accepted_at: None,
            attempts: Vec::new(),
        }
    }
}

/// One track of a transmitted document (delivery to the buyer, reporting to the FTA): its status, the
/// provider's reference for it and when it last changed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Track {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub at: Option<String>,
    /// What the provider says now against a report the FTA has taken (`status` stays `reported`): shown to the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contradicted: Option<String>,
}

/// A hand-over: when, what came of it (the status it got, or `error` when the provider did not answer) and why.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Attempt {
    pub at: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl EInvoiceState {
    /// `live`, `test` or `sandbox` (`asp::environment`). States recorded before it was kept: the simulator's
    /// `SANDBOX-` reference, else live.
    pub fn env(&self) -> &str {
        match (&self.environment, &self.asp_ref) {
            (Some(e), _) => e,
            (None, Some(r)) if r.starts_with("SANDBOX-") => "sandbox",
            _ => "live",
        }
    }

    /// The provider took it: accepted, or submitted with its reference ("submitted" without one never reached
    /// the provider: an unreadable reply of older versions).
    pub fn handed_over(&self) -> bool {
        self.status == "accepted"
            || (self.status == "submitted" && self.asp_ref.as_deref().is_some_and(|r| !r.trim().is_empty()))
    }

    /// Transmitted as the mandate counts it: through an accredited provider's live service (MD 243/2025 Art. 6(5),
    /// (7)); a sandbox or test transmission reaches neither the buyer nor the FTA. What the FTA has was transmitted,
    /// whatever became of it since.
    pub fn sent(&self) -> bool {
        self.env() == "live" && (self.handed_over() || self.reported())
    }

    /// The FTA has its tax data (`einvoices::merge` keeps it for the document).
    pub fn reported(&self) -> bool {
        self.reporting.as_ref().is_some_and(|t| t.status == "reported")
    }

    /// `invoices.einvoice_ref_hash`: how a provider's webhook finds the document (`einvoices::hook_ref`).
    pub fn ref_hash(&self) -> Option<[u8; 32]> {
        self.asp_ref.as_deref().map(str::trim).filter(|r| !r.is_empty()).map(crate::einvoices::hook_ref)
    }

    /// When the automation run (`einvoices::automate`) acts on it next: a queued document is handed over again
    /// 5 minutes after a failed attempt, doubling up to 6 hours; one whose status, delivery or reporting is still
    /// pending at the provider is checked again, more rarely as it ages (from 10 minutes up to 12 hours), for 30
    /// days after it was taken. `None`: nothing to do.
    pub fn next_at(&self) -> Option<OffsetDateTime> {
        let time = |t: &str| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok();
        let updated = self.updated_at.as_deref().and_then(time);
        if self.status == "queued" {
            let failed = self.attempts.iter().rev().take_while(|a| a.outcome == "error").count().max(1);
            let last = self.attempts.last().and_then(|a| time(&a.at)).or(updated)?;
            let pause = Duration::minutes(5 << (failed - 1).min(7)).min(Duration::hours(6));
            return Some(last + pause);
        }
        let pending = |t: &Option<Track>| t.as_ref().is_some_and(|t| t.status == "pending");
        let open = self.status == "submitted" || pending(&self.exchange) || pending(&self.reporting);
        let has_ref = self.asp_ref.as_deref().is_some_and(|r| !r.trim().is_empty());
        if !open || !has_ref || self.env() == "sandbox" {
            return None;
        }
        let checked = updated?;
        let age = checked - self.sent_at.as_deref().and_then(time).unwrap_or(checked);
        let pause: Duration = age / 4;
        (age <= Duration::days(30)).then(|| checked + pause.clamp(Duration::minutes(10), Duration::hours(12)))
    }
}

/// The encrypted document stored in `invoices.data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct InvoiceDoc {
    #[serde(flatten)]
    pub input: InvoiceInput,
    pub uuid: Option<Uuid>,
    pub type_code: Option<String>,
    /// Buyer and seller frozen at issue time, so later edits never change an issued document.
    pub customer: Option<Customer>,
    pub seller: Option<Box<CompanyProfile>>, // boxed: documents travel through deep async call chains
    pub payments: Vec<Payment>,
    /// Payment means text (PINT AE IBT-082), frozen by the till when the tender includes points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_means_text: Option<String>,
    pub einvoice: EInvoiceState,
    /// Issued to a consumer (`pint_ae::consumer`): a simplified tax invoice, not an e-invoice.
    pub b2c: bool,
    pub online_payment: Option<crate::payments::OnlinePayment>,
    /// Refunds of its online payments through their provider (docs/API.md "Refunds to the original payment").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub online_refunds: Vec<crate::payments::OnlineRefund>,
    pub created_by: Option<Uuid>,
    pub issued_at: Option<String>,
    /// Whether it moves goods (stock and excise), decided once on issue by `goods_move`; documents
    /// issued before it was recorded keep their old meaning (`excise::moves_goods`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moves_goods: Option<bool>,
    /// The principal of a disclosed-agent invoice, frozen at issue time like the buyer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<Box<Customer>>, // boxed: documents travel through deep async call chains
    /// A self-billed invoice or credit note: the purchase (or supplier credit note) it was booked as when issued
    /// (docs/E-INVOICING.md "Self-billing").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expense_id: Option<Uuid>,
    /// The Central Bank publication its exchange rate is (docs/FX-RATES.md); `None`: typed by hand or AED.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fx_source: Option<crate::fx::Source>,
    /// A draft made from a quote, an order, retention or a schedule on a day without a Central Bank rate: it has the
    /// rate typed there, or none, and a person checks it. Never issued by itself; saving or issuing it clears this.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rate_unchecked: bool,
    /// Sold at a till without the network (docs/POS.md): batches and serials it named that are no longer in
    /// stock are left unassigned on issue instead of refusing a sale that already happened.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offline: bool,
    /// Its custom fields marked "print", frozen on issue like the buyer (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub printed: Vec<Attribute>,
    /// Credit and re-issue (`einvoices::reissue`): the invoice this draft replaces, and on that invoice, its
    /// replacement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reissued_as: Option<Uuid>,
    /// Set as the copy of a re-issued invoice is issued with the same goods (`lots::on_paper`), on the copy and on the
    /// credit note between the two: the invoice whose dispatch, at its day and cost, stands for all three. Nothing came back
    /// and nothing left again (`moves_goods`), and the copy releases no excise goods a second time (`excise::invoice_kind`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatched_by: Option<Uuid>,
    /// A sale billed after filing, or a copy replacing an invoice of a closed period, counts on its issue date
    /// but states the date of supply on its PDF and XML (Executive Regulation Art. 59(1)(f)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supply_dropped: Option<String>,
    /// A deemed supply booked as its VAT only (docs/LEDGER.md "Deemed supplies"): no revenue and nothing to collect.
    /// Set on issue (a credit or debit note as the invoice it corrects); documents issued before it was recorded keep
    /// their sale and receivable.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deemed: bool,
    /// The account a self-billed invoice's credit transfer pays (ibr-192-ae): the IBAN of the supplier's profile
    /// (matched by TRN), frozen on issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_bank: Option<crate::company::Bank>,
    /// Set on issue: its fixed-asset lines' income is booked on its date of supply, the day their disposal is
    /// (`ledger::document_postings`). Documents issued before keep it on their issue date, so closed books never move.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub asset_income_on_supply: bool,
    /// New asset-only sales keep currency rounding with disposal income.
    #[serde(default)]
    pub asset_only_net: bool,
    /// New documents allocate allowances and charges within their tax category. Earlier
    /// documents keep their posted amounts and the register's original disposal proceeds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allocate_adjustments: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intra_group: bool,
    /// Set on issue when e-invoicing applies to it: the last day to issue and transmit it (`mandate::deadline`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub einvoice_due: Option<String>,
    /// Set on issue: the days it was issued after the VAT law's period (`mandate::issued_late`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued_late_days: Option<u32>,
    /// Set on issue (and on correcting a refused e-invoice): the PINT AE release its e-invoice follows, from the
    /// company's setting (`pint_ae::VERSIONS`); none: issued before it was kept, under 1.0.5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pint_version: Option<String>,
    /// Set on issue: supplied before the company's go-live and lacking what only an e-invoice needs
    /// (`pint_ae::check_issue`): it has no XML while it does (`pint_ae::incomplete`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub before_einvoicing: bool,
    /// An excluded transaction sent all the same (MD 243/2025 Art. 4(3)): an e-invoice like any other from then on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub einvoice_voluntary: bool,
    /// Unpaid consideration written off as a bad debt, each relieving the output tax on its part (Decree-Law Art. 64;
    /// docs/TAX-FILING.md "Bad debt relief").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write_offs: Vec<WriteOff>,
    /// An export's evidence for its zero rate (Executive Regulation Art. 30), recorded after issue: no figure changes
    /// with it but an export's excise deduction (docs/TAX-FILING.md "Exports").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_evidence: Option<ExportEvidence>,
    /// Set on issue: its excise is deducted as an export once its own evidence is complete (`excise::invoice_kind`).
    /// Documents issued before follow the company's switch, so filed excise returns never change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub export_evidence_required: bool,
    /// Set on issue: its entry (receivable, output VAT, revenue) is booked on its date of supply (`filings::tax_date`),
    /// the day its VAT return counts it (Decree-Law Art. 25-26), its fixed-asset lines' income included. Documents
    /// issued before keep their entry on the issue date (`ledger::document_postings`), so closed books never move.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub booked_on_supply: bool,
    /// The original summary period on a note identifies the supplies only.
    /// Keep the schedules of notes issued before this distinction was stored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub period_is_reference: bool,
    /// Set on issue only. Earlier debit notes keep their original tax point, even if they had an unused event date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debit_tax_date: Option<String>,
    /// The date of supply of a sale billed before the company was registered, on the debit note charging its VAT
    /// (`charge`): the tax belongs in the return of that day, the revenue the credit note gave back is of the note's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retaxed_on: Option<String>,
    /// Set on issue: the tax invoices for the advances its deduction lines take back (`Line::deposit_id`), which its
    /// e-invoice references (MoF e-invoicing guidelines App. 5 §17.1, §12.2(9)).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub advances: Vec<InvoiceRef>,
    /// Set on issue: what was already paid when it was issued (a sale paid at the till), the e-invoice's Paid amount
    /// (IBT-113): its amount due is the rest (MoF mandatory fields v1.1 field 34; MoF guidelines §12.2(10)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepaid: Option<Decimal>,
    /// Set on issue: the files its e-invoice embeds (`InvoiceInput::attachments`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub embedded: Vec<Embedded>,
    /// Raised by the buyer under a self-billing agreement and booked from the e-invoice it sent ([`RaisedByBuyer`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised_by_buyer: Option<RaisedByBuyer>,
    /// Issued past its customer's credit limit or hold: in warn mode, or by an owner or admin with a reason
    /// (docs/STATEMENTS.md "Credit control").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_check: Option<crate::statements::CreditCheck>,
    /// Payment reminders stopped for this invoice (a dispute, a promise to pay).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dunning_pause: Option<crate::customers::DunningPause>,
    /// Retention withheld "upfront" released or written off (B151).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub retention_events: Vec<RetentionEvent>,
    /// Set on issue when it withholds or releases retention: the company's retention receivable (role 1105,
    /// `ledger::role_code`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_account: Option<String>,
    /// Set on issue: the deliveries its order lines bill. One recorded later with an earlier date does not change them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub billed_deliveries: Vec<BilledDelivery>,
    /// Set on issue of a credit note whose VAT is not 5% of its net to the fils: what it takes of the VAT left on the
    /// invoices it credits (`credits::settle_vat`), or what the buyer that raised it states, so notes crediting an invoice
    /// in parts add up to its VAT. Of a progress certificate, what it takes of the contract's VAT
    /// (`orders::settle_certificate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credited_vat: Option<Decimal>,
    /// Set on issue of a credit note: it settled the invoices it corrects (or found nothing to settle) in the
    /// transaction that issued it. One without it may have been cut off before (`settle_interrupted`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub settles_on_issue: bool,
}

/// The evidence of an export of goods (Executive Regulation Art. 30(1)-(5), as amended by Cabinet Decision 100/2024).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ExportEvidence {
    /// `direct`: we export (Art. 30(1)); `indirect`: the overseas customer does, as agreed by the date of supply (30(2)).
    pub kind: String,
    /// When the goods left the State, or were put into a customs suspension.
    pub exported_on: Option<String>,
    pub customs_declaration: Option<String>,
    /// Commercial evidence (an air, sea or land waybill or manifest) or a carrier's shipping certificate (Art. 30(4)).
    pub transport_document: Option<String>,
    /// Official evidence: a UAE customs exit or clearance certificate, or the destination's certified entry (30(4)(a)).
    pub official_evidence: Option<String>,
    /// Put into a customs suspension regime instead (Art. 30(1)(a)): its customs declaration proves it.
    pub suspension: bool,
    /// A longer period the FTA allowed on a written application (Art. 30(7)).
    pub extension_until: Option<String>,
    /// The documents in Files.
    pub files: Vec<Uuid>,
    pub note: Option<String>,
    /// Set by the app: the export's excise is deducted on its date (`excise::export_deducted`), the evidence having been
    /// complete while that date's excise period was open. Evidence completed later is claimed in a later return's box 7.
    pub excise_deducted: bool,
}

impl ExportEvidence {
    /// The day the goods left and one pair Art. 30(1)(b) and (2)(b) accept: a customs declaration with commercial
    /// evidence, a shipping certificate with official evidence, or a suspension's customs declaration.
    pub fn complete(&self) -> bool {
        let (customs, transport) = (self.customs_declaration.is_some(), self.transport_document.is_some());
        self.exported_on.is_some()
            && match self.suspension {
                true => customs,
                false => transport && (customs || self.official_evidence.is_some()),
            }
    }
}

/// A zero-rated export of goods (Executive Regulation Art. 30): an invoice (not a debit note) of zero-rated goods to a
/// buyer abroad, or flagged as an export. Services (Art. 31) need no evidence of this kind.
pub fn goods_export(s: &Stored) -> bool {
    let i = &s.doc.input;
    let abroad = s.doc.customer.as_ref().is_some_and(|c| c.data.address.country != "AE");
    s.issued()
        && s.kind == "invoice"
        && i.debit_note.is_none()
        && (abroad
            || i.flag(pint_ae::FLAG_EXPORT)
            || i.delivery.as_ref().and_then(|d| d.address.as_ref()).is_some_and(|a| a.country != "AE"))
        && i.lines.iter().any(|l| l.tax_category == "Z" && l.item_type != "S")
}

/// The day `s` was supplied on: its tax date, or for a copy that counts on its own date the day of the invoice it replaces.
pub(crate) fn supplied_on(s: &Stored) -> Option<Date> {
    s.doc.supply_dropped.as_deref().and_then(v::parse_date).or_else(|| crate::filings::tax_date(s))
}

/// The last day an export may leave: 90 days after its date of supply, or the extension the FTA allowed (Art. 30(1),
/// (7)). Supplied on 10 January 2027, by 10 April.
pub fn export_deadline(s: &Stored) -> Option<Date> {
    let by = supplied_on(s)? + Duration::days(90);
    let extended = s.doc.export_evidence.as_ref().and_then(|e| e.extension_until.as_deref()).and_then(v::parse_date);
    Some(extended.map_or(by, |x| x.max(by)))
}

/// The goods were shown to have left in time: complete evidence and an exit on or before `export_deadline` (Art.
/// 30(1)(a): "within 90 days"; one that left later is taxed all the same, 30(9)).
pub fn export_evidenced(s: &Stored) -> bool {
    let left = s.doc.export_evidence.as_ref().filter(|e| e.complete()).and_then(|e| e.exported_on.as_deref());
    left.and_then(v::parse_date).zip(export_deadline(s)).is_some_and(|(left, by)| left <= by)
}

/// An export whose goods were not shown to have left by its deadline (`export_deadline`) on `day`: the supply is taxed
/// at 5% as if made in the State (Art. 30(9)), unless a debit note already charges it (`charged`).
pub fn export_overdue(s: &Stored, day: Date, charged: bool) -> bool {
    goods_export(s) && !charged && !export_evidenced(s) && export_deadline(s).is_some_and(|d| d < day)
}

/// A bad debt written off (Decree-Law Art. 64(1)): in the books on `date`, which is also the claim, the VAT of the
/// amount reducing the output tax of that period's return.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct WriteOff {
    pub id: Uuid,
    pub date: String,
    /// Consideration written off, VAT included, in the document's currency (FTA VATP024: AED 105 relieves AED 5).
    pub amount: Decimal,
    pub reason: Option<String>,
    /// When the customer was told the amount written off (Art. 64(1)(d)); a letter or an email will do (VATP024).
    pub notified_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_file_id: Option<Uuid>,
    /// Remaining consideration (document currency) and VAT (AED) after credits when written off.
    /// Older claims keep the VAT fraction of the original invoice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_credits: Option<(Decimal, Decimal)>,
    /// The company's bad-debts account (role 6950, `ledger::role_code`), computed when written off.
    pub account: String,
    /// Written off outside the VAT registration: no Tax Period is left to reduce output tax in (Art. 64(1)), so the
    /// whole amount is the bad debt.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_relief: bool,
    /// The user confirmed that the previous app's return of an invoice brought over reported and paid its VAT (Art. 64(1)(a)):
    /// asked once per invoice.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub previous_return_settled: bool,
}

/// A write-off, or a later payment that recovered part of what was written off ([`InvoiceDoc::bad_debts`]).
#[derive(Clone, Debug, PartialEq)]
pub struct BadDebt {
    pub date: Date,
    pub written_off: bool,
    /// The write-off's id, or the recovering payment's.
    pub id: Uuid,
    /// What it writes off (or recovers), in the document's currency.
    pub amount: Decimal,
    /// AED leaving the receivable (or coming back), and the VAT of it relieved (or due again).
    pub aed: Decimal,
    pub vat: Decimal,
    pub account: String,
}

/// [`InvoiceDoc::bad_debts`]: the events by date, what is written off and not recovered (document currency), and
/// whether every write-off took no more than was still open on its date.
#[derive(Default)]
pub struct BadDebts {
    pub events: Vec<BadDebt>,
    pub unrecovered: Decimal,
    pub consistent: bool,
}

/// Goods change hands: an invoice (not a debit note, which only raises the consideration) or a credit
/// note for a cancelled supply or returned goods (VAT Law Art. 61(1)(a) and (d)). Price and tax
/// corrections move no goods.
pub fn goods_move(kind: &str, input: &InvoiceInput) -> bool {
    match kind {
        "invoice" => input.debit_note.is_none(),
        "credit_note" => {
            input.credit_note.as_ref().is_some_and(|c| ["DL8.61.1.A", "DL8.61.1.D"].contains(&c.reason_code.as_str()))
        }
        _ => false, // self-billed documents are purchases: no stock of ours leaves or comes back with them
    }
}

/// Copies that bill goods again which another invoice sent, each with that invoice (`InvoiceDoc::dispatched_by`): what a
/// credit note of the copy takes back left there.
pub(crate) fn dispatches(docs: &[Stored]) -> HashMap<Uuid, Uuid> {
    let paper = |s: &&Stored| s.kind == "invoice" && s.doc.moves_goods == Some(false);
    docs.iter().filter(paper).filter_map(|s| Some((s.id, s.doc.dispatched_by?))).collect()
}

impl InvoiceDoc {
    fn prepare_postings(&mut self) {
        self.freeze_posting_dates();
        self.asset_only_net = true;
        self.allocate_adjustments = !self.input.adjustments.is_empty();
    }

    fn freeze_posting_dates(&mut self) {
        self.booked_on_supply = self.retaxed_on.is_none();
        let event = self.input.debit_note.as_ref().and_then(|n| n.event_date.clone());
        self.debit_tax_date = event.or_else(|| self.retaxed_on.clone());
        // A copy counts on its own date where it left the date of supply off, as the credit note does: the invoice it
        // replaces keeps the revenue of the period both state.
        let own_day = self.supply_dropped.is_some() && self.input.supply_date.is_none();
        self.period_is_reference = own_day
            || self.input.flag(pint_ae::FLAG_SUMMARY) && (self.input.credit() || self.input.debit_note.is_some());
    }

    /// A legacy restore can leave both documents detached. The UUID in
    /// their issued buyer snapshots still identifies the original customer.
    pub(crate) fn same_customer(&self, other: &Self) -> bool {
        match (self.input.customer_id, other.input.customer_id) {
            (Some(a), Some(b)) => !a.is_nil() && a == b,
            (None, None) => self
                .customer
                .as_ref()
                .zip(other.customer.as_ref())
                .is_some_and(|(a, b)| !a.id.is_nil() && a.id == b.id && a.data.trn == b.data.trn),
            _ => false,
        }
    }

    pub fn fx(&self) -> Decimal {
        if self.input.currency == "AED" { Decimal::ONE } else { self.input.exchange_rate.unwrap_or(Decimal::ONE) }
    }
    /// Retention withheld upfront and neither released nor written off by the end of `as_of` (B151), in its currency:
    /// not due yet.
    pub fn retention_held(&self, t: &Totals, as_of: Date) -> Decimal {
        if !self.input.retention.as_ref().is_some_and(|r| r.vat == "upfront") {
            return Decimal::ZERO;
        }
        let gone = self.retention_events.iter().filter(|e| v::parse_date(&e.date).is_some_and(|d| d <= as_of));
        self.input.retention_withheld(t) - gone.map(|e| e.amount).sum::<Decimal>()
    }

    /// Retention withheld upfront that no release made due by the end of `as_of` (B151), in its currency: never asked
    /// for, whether still held or written off (Dr bad debts / Cr 1105), so outside 1100, `due` and statements.
    pub fn retention_unreleased(&self, t: &Totals, as_of: Date) -> Decimal {
        if !self.input.retention.as_ref().is_some_and(|r| r.vat == "upfront") {
            return Decimal::ZERO;
        }
        let released = self.retention_events.iter().filter(|e| e.kind == "release");
        let released = released.filter(|e| v::parse_date(&e.date).is_some_and(|d| d <= as_of)).map(|e| e.amount);
        self.input.retention_withheld(t) - released.sum::<Decimal>()
    }

    /// The day `open`, what it still asks for at the end of `as_of`, fell due. Payments settle the invoice itself first
    /// and then its releases of retention in date order, so once only released retention is open it is due from the
    /// oldest release not settled yet (docs/SALES-ORDERS.md "Retention"), else on the invoice's due date.
    pub fn due_on(&self, open: Decimal, as_of: Date) -> Option<Date> {
        let due = self.input.due_date.as_deref().and_then(v::parse_date)?;
        let releases = self.retention_events.iter().filter(|e| e.kind == "release");
        let releases = releases.filter_map(|e| Some((v::parse_date(&e.date).filter(|d| *d <= as_of)?, e.amount)));
        Some(fell_due(due, releases.collect(), open))
    }

    /// Money returned from this invoice. Credit note refunds settle the credit note separately.
    pub fn overpayment_refunds(&self) -> impl Iterator<Item = &crate::payments::OnlineRefund> {
        self.online_refunds.iter().filter(|r| r.credit_note_id.is_none() && r.status == "refunded")
    }

    /// Its amounts as they stand today: a release of retention dated later is not due yet.
    pub fn totals(&self) -> Totals {
        self.totals_on(today())
    }

    /// What it asks for on the day money dated `day` arrives, never less than today: a release of retention dated later
    /// may be paid on its day.
    pub fn due_by(&self, day: Date) -> Decimal {
        self.totals_on(day.max(today())).due
    }

    /// Each later release of its retention: its day → what it asks for then.
    fn due_later(&self) -> BTreeMap<String, Decimal> {
        let releases = self.retention_events.iter().filter(|e| e.kind == "release");
        let days = releases.filter_map(|e| v::parse_date(&e.date)).filter(|d| *d > today());
        days.map(|d| (d.to_string(), self.totals_on(d).due)).collect()
    }

    /// Its lines, adjustments and payments with the VAT it was issued with (`credited_vat`).
    fn computed(&self) -> Totals {
        let mut t = calc::compute_doc(&self.input.lines, &self.input.adjustments, &self.payments, self.fx());
        if let Some(vat) = self.credited_vat {
            t.vat_rounding = vat - t.tax_total;
            for b in t.breakdown.iter_mut().filter(|b| b.category == "S") {
                b.tax = vat;
            }
            (t.tax_total, t.tax_inclusive) = (vat, t.tax_exclusive + vat);
            t.tax_total_aed = round2(t.tax_total * self.fx());
            t.tax_inclusive_aed = round2(t.tax_inclusive * self.fx());
        }
        t
    }

    /// [`InvoiceDoc::totals`] with the retention released by the end of `day` due.
    pub fn totals_on(&self, day: Date) -> Totals {
        let mut t = self.computed();
        // A cheque return can reopen the debt after an excess receipt was paid back. Recompute
        // from the net receipts because compute_doc already clamped the original due to zero.
        t.paid -= self.overpayment_refunds().map(|r| r.amount).sum::<Decimal>();
        t.due = (t.tax_inclusive - t.paid).max(round2(Decimal::ZERO));
        // Retention withheld upfront is not due until released (B151), and never once written off.
        let unreleased = self.retention_unreleased(&t, day);
        if !unreleased.is_zero() {
            // Money dated after `day` settles the releases dated after it first, not what is asked for by then.
            let later = |date: &str| v::parse_date(date).is_some_and(|d| d > day);
            let coming: Decimal = self.payments.iter().filter(|p| later(&p.date)).map(|p| p.amount).sum();
            let releases = self.retention_events.iter().filter(|e| e.kind == "release" && later(&e.date));
            let coming = coming.min(releases.map(|e| e.amount).sum()).max(Decimal::ZERO);
            t.due = (t.due - unreleased + coming).max(Decimal::ZERO) + round2(Decimal::ZERO);
            t.retention_held = self.retention_held(&t, day);
        }
        // Nobody pays for a deemed supply: no reminder, statement balance or payment link asks for it.
        if self.deemed {
            t.due = round2(Decimal::ZERO);
        }
        // Nor for what is written off as a bad debt, unless the customer pays it after all.
        if !self.write_offs.is_empty() {
            t.due = (t.due - self.bad_debts().unrecovered).max(round2(Decimal::ZERO));
        }
        t
    }
    /// Why it is excluded from e-invoicing, unless it was sent voluntarily.
    pub fn excluded(&self) -> Option<&str> {
        self.input.einvoice_excluded.as_deref().filter(|_| !self.einvoice_voluntary)
    }

    /// Consideration by line for the books and the capital asset exclusion (VAT ER Art. 55(7)).
    /// Split each category's own adjustments by relative selling price (IFRS 15.81), rounding
    /// running shares. PINT line amounts stay before document allowances and charges.
    pub(crate) fn line_values_aed(&self, t: &Totals) -> Vec<Decimal> {
        if !self.allocate_adjustments {
            return t.lines.iter().map(|l| l.net_aed).collect();
        }
        self.line_values_by_category(t)
    }

    /// The same whatever the document's books do (`allocate_adjustments`): the lines' weights in a return.
    pub(crate) fn line_values_by_category(&self, t: &Totals) -> Vec<Decimal> {
        self.input.line_values(t, self.fx())
    }

    pub(crate) fn asset_net_aed(&self, t: &Totals) -> Decimal {
        if self.asset_only_net && self.input.lines.iter().all(|l| l.asset_id.is_some()) {
            let held = if self.allocate_adjustments { t.on_behalf_aed } else { Decimal::ZERO };
            return t.tax_inclusive_aed - t.tax_total_aed - held;
        }
        self.input.lines.iter().zip(self.line_values_aed(t)).filter_map(|(l, value)| l.asset_id.map(|_| value)).sum()
    }

    /// What a final invoice takes out of deferred revenue, at the advances' original rates.
    pub(crate) fn advance_deducted(&self, t: &Totals) -> Decimal {
        -self
            .input
            .lines
            .iter()
            .zip(&t.lines)
            .filter(|(l, _)| l.deposit_id.is_some())
            .map(|(l, lt)| crate::ledger::advance_aed(l, lt))
            .sum::<Decimal>()
    }

    /// Accrual sales. An advance waits until the supply (IFRS 15.106) and disposal proceeds
    /// go to other income. The document's own taxable value and output VAT stay unchanged.
    pub fn revenue_aed(&self) -> Decimal {
        if self.input.agent() || self.deemed || self.input.deposit {
            return round2(Decimal::ZERO);
        }
        let t = self.totals();
        self.booked_values(&t).0 + self.advance_deducted(&t) - self.asset_net_aed(&t)
    }

    /// The write-offs and the payments that recover them, by date (a write-off before a payment of its day). A payment
    /// settles what is still open first; only the rest recovers what was written off. Retention withheld upfront is
    /// open only from its release (B151), so what is paid while it is held recovers. The VAT relieved is the
    /// document's VAT in proportion (Art. 64(3); VATP024: a 52.50 write-off of a 105.00 invoice relieves 2.50), rounded
    /// on the running total so the parts add up to the whole.
    pub fn bad_debts(&self) -> BadDebts {
        let mut out = BadDebts { consistent: true, ..Default::default() };
        if self.write_offs.is_empty() {
            return out;
        }
        let (fx, t) = (self.fx(), self.computed());
        let vat = if self.input.agent() { Decimal::ZERO } else { t.tax_total_aed + t.margin_vat_aed };
        let gross = t.tax_inclusive_aed;
        let share = |remaining: Option<(Decimal, Decimal)>, amount: Decimal, aed: Decimal| {
            let (amount, gross, tax) = remaining.map_or((aed, gross, vat), |(g, v)| (amount.min(g), g, v));
            if gross.is_zero() { Decimal::ZERO } else { round2(amount * tax / gross) }
        };
        let mut basis = None;
        let day = |d: &str| v::parse_date(d).unwrap_or(Date::MIN);
        // A release first on its day, then a write-off, then a payment.
        let releases = self.retention_events.iter().enumerate().filter(|(_, e)| e.kind == "release");
        let mut moves: Vec<(Date, u8, usize)> = releases.map(|(i, e)| (day(&e.date), 0, i)).collect();
        moves.extend(self.write_offs.iter().enumerate().map(|(i, w)| (day(&w.date), 1, i)));
        moves.extend(self.payments.iter().enumerate().map(|(i, p)| (day(&p.date), 2, i)));
        moves.sort();
        let withheld = self.retention_unreleased(&t, Date::MIN); // upfront, before any release
        let (mut open, mut relieved, mut relieved_aed) = (t.tax_inclusive - withheld, Decimal::ZERO, Decimal::ZERO);
        // Written off without VAT relief (`WriteOff::no_relief`): recovered after what was relieved, whose VAT is due
        // again first.
        let (mut plain, mut plain_aed) = (Decimal::ZERO, Decimal::ZERO);
        let mut account = String::new();
        for (date, kind, i) in moves {
            let before = share(basis, relieved, relieved_aed);
            if kind == 0 {
                open += self.retention_events[i].amount;
                continue;
            }
            if kind == 1 {
                let w = &self.write_offs[i];
                if w.no_relief {
                    out.consistent &= w.amount <= open;
                    let aed = round2(w.amount * fx);
                    (open, account) = (open - w.amount, w.account.clone());
                    (plain, plain_aed) = (plain + w.amount, plain_aed + aed);
                    let (id, amount, vat) = (w.id, w.amount, round2(Decimal::ZERO));
                    let account = account.clone();
                    out.events.push(BadDebt { date, written_off: true, id, amount, aed, vat, account });
                    continue;
                }
                if relieved.is_zero() {
                    basis = w.after_credits;
                }
                out.consistent &= w.amount <= open;
                (open, relieved, account) = (open - w.amount, relieved + w.amount, w.account.clone());
                relieved_aed += round2(w.amount * fx);
                let vat = share(basis, relieved, relieved_aed) - before;
                out.events.push(BadDebt {
                    date,
                    written_off: true,
                    id: w.id,
                    amount: w.amount,
                    aed: round2(w.amount * fx),
                    vat,
                    account: account.clone(),
                });
                continue;
            }
            let p = &self.payments[i];
            let settled = p.amount.min(open.max(Decimal::ZERO));
            open -= settled;
            let back = (p.amount - settled).min(relieved + plain);
            if back <= Decimal::ZERO {
                continue;
            }
            let (first, rest) = (back.min(relieved), back - back.min(relieved));
            (relieved, plain) = (relieved - first, plain - rest);
            // Recovered in full: what is left of the relief, so nothing stays behind in receivables or 2100.
            let first_aed = if relieved.is_zero() { relieved_aed } else { round2(first * fx) };
            let rest_aed = if plain.is_zero() { plain_aed } else { round2(rest * fx) };
            (relieved_aed, plain_aed) = (relieved_aed - first_aed, plain_aed - rest_aed);
            let aed = first_aed + rest_aed;
            let vat = before - share(basis, relieved, relieved_aed);
            out.events.push(BadDebt {
                date,
                written_off: false,
                id: p.id,
                amount: back,
                aed,
                vat,
                account: account.clone(),
            });
        }
        out.unrecovered = relieved + plain;
        out
    }
    /// Our revenue and output VAT in AED (unsigned) as the ledger books them, for reports that read documents:
    /// none on a disclosed agent's invoice (the principal's supply, Decree-Law Art. 9(1)); on a margin-scheme
    /// sale the VAT is on its margins and the rest of the price is revenue (Executive Regulation Art. 29); a deemed
    /// supply books its VAT only.
    pub fn booked_aed(&self) -> (Decimal, Decimal) {
        self.booked_values(&self.totals())
    }

    fn booked_values(&self, t: &Totals) -> (Decimal, Decimal) {
        if self.input.agent() {
            return (round2(Decimal::ZERO), round2(Decimal::ZERO));
        }
        let vat = t.tax_total_aed + t.margin_vat_aed;
        // A deemed supply is no sale of ours: only its VAT is booked.
        if self.deemed {
            return (round2(Decimal::ZERO), vat);
        }
        // Charges collected for others wait in 2050, not in sales (`ledger::document_postings`). Retention left off an
        // on-release tax invoice is revenue all the same, and its release is no revenue again (B151).
        let lines = || self.input.lines.iter().zip(&t.lines);
        let left_off: Decimal = -lines().filter(|(l, _)| l.retention).map(|(_, lt)| lt.net_aed).sum::<Decimal>();
        let released: Decimal = lines().filter(|(l, _)| l.retention_of.is_some()).map(|(_, lt)| lt.net_aed).sum();
        (t.tax_inclusive_aed - vat - t.on_behalf_aed + left_off - released, vat)
    }
}

/// A decrypted invoice row.
pub struct Stored {
    pub id: Uuid,
    pub kind: String,
    pub status: String,
    pub number: Option<String>,
    pub doc: InvoiceDoc,
    /// Brought over from another app at this cut-over date (docs/MIGRATION.md): its amounts are in
    /// the opening journal, so the books and VAT returns skip it; it is never submitted as an e-invoice.
    pub imported: Option<time::Date>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Stored {
    pub fn issued(&self) -> bool {
        self.status == "issued"
    }

    /// The UAE day it was issued on, whatever day it is dated.
    pub(crate) fn issued_day(&self) -> Option<Date> {
        v::version(&self.doc.issued_at).ok()?.map(|t| t.to_offset(time::macros::offset!(+4)).date())
    }

    /// A supply first invoiced after its return was filed. A replacement has an invoice in that return already.
    pub(crate) fn late_supply_date(&self) -> Option<Date> {
        let day = self.doc.supply_dropped.as_deref()?;
        v::parse_date(day).filter(|_| self.doc.replaces.is_none() && self.doc.input.supply_date.is_none())
    }

    pub fn payment_status(&self, t: &Totals) -> &'static str {
        if self.issued() && t.due.is_zero() && self.doc.bad_debts().unrecovered > Decimal::ZERO {
            "written_off"
        } else if self.issued() && t.due.is_zero() {
            "paid"
        } else if t.paid.is_zero() {
            "unpaid"
        } else {
            "partial"
        }
    }

    pub fn overdue(&self, t: &Totals, today: Date) -> bool {
        self.issued()
            && self.kind == "invoice"
            && !t.due.is_zero()
            && self.doc.due_on(t.due, today).is_some_and(|d| d < today)
    }

    pub fn to_json(&self, live_customer: Option<&Customer>) -> Value {
        let totals = self.doc.totals();
        let mut out = serde_json::to_value(&self.doc).expect("invoice serialises");
        let obj = out.as_object_mut().expect("invoice is an object");
        obj.remove("seller");
        obj.remove("settles_on_issue");
        obj.insert("id".into(), json!(self.id));
        obj.insert("status".into(), json!(self.status));
        obj.insert("number".into(), json!(self.number));
        obj.insert("payment_status".into(), json!(self.payment_status(&totals)));
        if self.doc.input.reissue_blocked() {
            obj.insert("reissue_blocked".into(), json!(true));
        }
        obj.insert("imported_cutover".into(), json!(self.imported.map(|d| d.to_string())));
        if self.doc.customer.is_none() {
            obj.insert("customer".into(), json!(live_customer));
        }
        let b2c = if self.issued() {
            self.doc.b2c
        } else {
            // What issuing it to this customer would make (the issued value is frozen in the document).
            let b2c = live_customer.is_some_and(|c| pint_ae::consumer(&self.doc.input, &c.data));
            obj.insert("b2c".into(), json!(b2c));
            b2c
        };
        // Where its e-invoice goes (IBT-049, `scheme:value`): on a predefined endpoint nobody receives it over Peppol.
        let buyer = self.doc.customer.as_ref().or(live_customer).filter(|_| !b2c && self.kind != "self_billed");
        if let Some((scheme, value)) = buyer.and_then(|c| pint_ae::buyer_endpoint(&self.doc, &c.data)) {
            obj.insert("buyer_endpoint".into(), json!(format!("{scheme}:{value}")));
        }
        obj.insert("totals".into(), crate::words::with_words(json!(totals), &self.doc.input.currency));
        // Where its e-invoice went (`live`, `test`, `sandbox`) and when the automation run acts on it next.
        if let Some(e) = obj.get_mut("einvoice").and_then(Value::as_object_mut) {
            e.insert("env".into(), json!(self.doc.einvoice.env()));
            e.insert("next_at".into(), json!(self.doc.einvoice.next_at().map(rfc3339)));
        }
        // Paid beyond the total and not refunded: a credit on the customer (docs/API.md "Online payments").
        obj.insert("overpaid".into(), json!(crate::payments::overpaid(self)));
        // Bad-debt relief (docs/TAX-FILING.md): the day it may start, and the write-offs and recoveries with their VAT.
        if self.issued() && self.kind == "invoice" {
            obj.insert("relief_from".into(), json!(crate::vat_records::relief_from(self).map(|d| d.to_string())));
        }
        if !self.doc.write_offs.is_empty() {
            let events: Vec<Value> = self
                .doc
                .bad_debts()
                .events
                .iter()
                .map(|e| json!({ "id": e.id, "date": e.date.to_string(), "written_off": e.written_off, "aed": e.aed, "vat": e.vat }))
                .collect();
            obj.insert("bad_debts".into(), json!(events));
        }
        if goods_export(self) {
            obj.insert("export_deadline".into(), json!(export_deadline(self).map(|d| d.to_string())));
        }
        let later = self.doc.due_later();
        if self.issued() && !later.is_empty() {
            obj.insert("due_later".into(), json!(later));
        }
        // Retention withheld (B151), and upfront what is still held; on release, `GET /reports/retention` has the rest.
        let withheld = self.doc.input.retention_withheld(&totals);
        if !withheld.is_zero() {
            obj.insert(
                "retention_totals".into(),
                json!({ "withheld": withheld, "held": self.doc.retention_held(&totals, Date::MAX) }),
            );
        }
        obj.insert("created_at".into(), json!(rfc3339(self.created_at)));
        obj.insert("updated_at".into(), json!(rfc3339(self.updated_at)));
        out
    }

    /// Its totals with what is paid and due as at the end of `today`, for lists and reports.
    pub(crate) fn totals_by(&self, today: Date) -> Totals {
        let mut t = self.doc.totals();
        let ahead = self.doc.payments.iter().filter(|p| v::parse_date(&p.date).is_some_and(|d| d > today));
        let ahead: Decimal = ahead.map(|p| p.amount).sum();
        if self.issued() && !ahead.is_zero() {
            // As the aged reports count it: a payment dated ahead has not come yet.
            let open = statements::invoice_open(self, today);
            let open = if self.kind == "credit_note" { -open } else { open };
            t.due = open.max(Decimal::ZERO) + round2(Decimal::ZERO);
            t.paid -= ahead;
        }
        t
    }

    pub fn summary(&self, customer_name: &str, today: Date) -> Value {
        let t = self.totals_by(today);
        // When what it still asks for fell due, as in statements; the document keeps its own due date.
        let due = self.doc.due_on(t.due, today).map(|d| d.to_string());
        json!({
            "id": self.id, "kind": self.kind, "status": self.status, "payment_status": self.payment_status(&t),
            "number": self.number, "issue_date": self.doc.input.issue_date, "due_date": due,
            "currency": self.doc.input.currency, "customer_id": self.doc.input.customer_id, "customer_name": customer_name, "total": t.tax_inclusive, "due": t.due,
            "total_aed": t.tax_inclusive_aed, "einvoice_status": self.doc.einvoice.status, "overdue": self.overdue(&t, today),
            "einvoice_env": self.doc.einvoice.env(), "b2c": self.doc.b2c, "principal_id": self.doc.input.principal_id,
            "einvoice_due": self.doc.einvoice_due, "einvoice_excluded": self.doc.excluded(),
            "einvoice_late": due_unsent(&self.doc).is_some_and(|d| d < today),
            "imported_cutover": self.imported.map(|d| d.to_string()), "debit_note": self.doc.input.debit_note.is_some(),
            "credit_note": self.doc.input.credit(), "raised_by_buyer": self.doc.raised_by_buyer.is_some(),
        })
    }

    /// On a customer-issued sale the legal number excludes our internal TRN prefix.
    pub(crate) fn original_number(&self) -> Option<String> {
        self.doc.raised_by_buyer.as_ref().map(|r| r.number.clone()).or_else(|| self.number.clone())
    }

    pub fn customer_name<'a>(&'a self, customers: &'a HashMap<Uuid, Customer>) -> &'a str {
        self.doc
            .customer
            .as_ref()
            .or_else(|| self.doc.input.customer_id.and_then(|id| customers.get(&id)))
            .map(|c| c.data.name.as_str())
            .unwrap_or("")
    }
}

pub(crate) fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Stored> {
    let id: Uuid = r.get("id");
    Ok(Stored {
        id,
        kind: r.get("kind"),
        status: r.get("status"),
        number: r.get("number"),
        doc: open_doc(&ctx.dek, "invoices", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        imported: r.get("imported_cutover"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

/// A sales document (invoice or credit note). Self-billed invoices are purchases: every module that works on
/// sales (payments, credit notes, reminders, the portal, reports) never sees them; only the invoice
/// endpoints load them, through [`load_any`].
pub async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    fetch(st, ctx, id, false).await
}

/// A sales document or a self-billed invoice; `write`: the caller changes it.
pub async fn load_any(st: &AppState, ctx: &CompanyCtx, id: Uuid, write: bool) -> AppResult<Stored> {
    let s = fetch(st, ctx, id, true).await?;
    need_purchases(ctx, &s.kind, write)?;
    Ok(s)
}

/// A self-billed invoice is our purchase (docs/E-INVOICING.md "Self-billing"): beyond the sales area of its
/// routes, it needs the purchases area too (`access.rs`).
pub fn need_purchases(ctx: &CompanyCtx, kind: &str, write: bool) -> AppResult<()> {
    if kind == "self_billed" { ctx.need(crate::access::Area::Purchases, write) } else { Ok(()) }
}

/// A line selling or returning a fixed asset changes the register (`ledger::sell_assets`): beyond the sales area of the
/// invoice routes it needs full Accounting access, as a value set on a record needs that record's area
/// (docs/SECURITY-MODEL.md "Access per area").
pub fn need_assets(ctx: &CompanyCtx, input: &InvoiceInput) -> AppResult<()> {
    if input.lines.iter().any(|l| l.asset_id.is_some()) {
        ctx.need(crate::access::Area::Accounting, true)
    } else {
        Ok(())
    }
}

/// `need_purchases` for an invoice by id, trashed or not (trash restore, amendment history).
pub async fn need_purchases_of(st: &AppState, ctx: &CompanyCtx, id: Uuid, write: bool) -> AppResult<()> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM invoices WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    need_purchases(ctx, kind.as_deref().unwrap_or_default(), write)
}

async fn fetch(st: &AppState, ctx: &CompanyCtx, id: Uuid, self_billed: bool) -> AppResult<Stored> {
    let r = sqlx::query(
        "SELECT id, kind, status, number, data, imported_cutover, created_at, updated_at FROM invoices WHERE id = $1 AND company_id = $2 \
         AND deleted_at IS NULL AND ($3 OR kind <> 'self_billed')",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(self_billed)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// A sales document read inside `tx` under its row lock: a write in the same transaction (the cheque register's
/// several steps on one invoice) sees the one before.
pub(crate) async fn load_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    let r = sqlx::query(
        "SELECT id, kind, status, number, data, imported_cutover, created_at, updated_at FROM invoices WHERE id = $1 \
         AND company_id = $2 AND deleted_at IS NULL AND kind <> 'self_billed' FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

// shortcut: list, dashboard and reports decrypt every document in memory; fine for SME volumes,
// add encrypted per-period aggregates when a tenant reaches hundreds of thousands of invoices.
/// Every sales document (invoices and credit notes, not self-billed invoices: see [`load`]).
pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    load_kinds(&st.db, ctx, false).await
}

/// The self-billed invoices and credit notes (purchases: callers check the purchases area).
pub async fn load_self_billed(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    load_kinds(&st.db, ctx, true).await
}

/// The purchases issued self-billed invoices booked (`InvoiceDoc::expense_id`): their tax invoice is ours.
pub async fn self_billed_expenses(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Uuid>> {
    Ok(load_self_billed(st, ctx).await?.into_iter().filter(|s| s.issued()).filter_map(|s| s.doc.expense_id).collect())
}

/// Sales documents, or (`self_billed`) only the self-billed invoices.
pub(crate) async fn load_kinds<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    ctx: &CompanyCtx,
    self_billed: bool,
) -> AppResult<Vec<Stored>> {
    let rows = sqlx::query(
        "SELECT id, kind, status, number, data, imported_cutover, created_at, updated_at FROM invoices WHERE company_id = $1 \
         AND deleted_at IS NULL AND (kind = 'self_billed') = $2 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .bind(self_billed)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

pub async fn customer_map(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, Customer>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM customers WHERE company_id = $1 AND deleted_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut map = HashMap::new();
    for r in rows {
        let id: Uuid = r.get("id");
        map.insert(
            id,
            Customer {
                id,
                data: open_doc(&ctx.dek, "customers", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: rfc3339(r.get("created_at")),
                updated_at: rfc3339(r.get("updated_at")),
            },
        );
    }
    Ok(map)
}

/// Records the e-invoicing provider's answer. It is already true at the provider, so a write elsewhere in
/// the meantime must not drop it: reload and write only this state again.
pub(crate) async fn store_einvoice(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &mut Stored,
    state: EInvoiceState,
) -> AppResult<()> {
    let from = s.doc.einvoice.clone();
    for _ in 0..3 {
        s.doc.einvoice = state.clone();
        match save(st, ctx, s).await {
            Err(AppError::Api { code: "invoice_changed", .. }) => {
                *s = load_any(st, ctx, s.id, true).await?;
                // Another submit or refresh recorded a newer answer meanwhile (even with the same status,
                // its reference may be newer): keep it.
                if s.doc.einvoice != from {
                    return Err(AppError::conflict(
                        "invoice_changed",
                        "The e-invoice status changed meanwhile; reload it",
                    ));
                }
            }
            done => return done,
        }
    }
    s.doc.einvoice = state;
    save(st, ctx, s).await
}

pub async fn save(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    save_all(st, ctx, &mut [s]).await
}

/// The row changed after it was loaded: a write based on it would undo that change.
pub(crate) fn changed() -> AppError {
    AppError::conflict("invoice_changed", "The invoice changed meanwhile; reload and try again")
}

/// Saves several documents in one transaction (both sides of an applied credit), each only if it is
/// unchanged since it was loaded (same `updated_at`); otherwise nothing is saved (409 `invoice_changed`).
/// The new `updated_at` is set on each document, so it can be saved again.
pub async fn save_all(st: &AppState, ctx: &CompanyCtx, docs: &mut [&mut Stored]) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, docs).await?;
    tx.commit().await?;
    touch_portals(st, ctx, docs).await;
    Ok(())
}

/// `save_all` with its audit entry in the same transaction.
pub(crate) async fn save_with(
    st: &AppState,
    ctx: &CompanyCtx,
    docs: &mut [&mut Stored],
    action: &str,
    details: Value,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, docs).await?;
    ctx.audit_tx(&mut tx, action, details).await?;
    tx.commit().await?;
    touch_portals(st, ctx, docs).await;
    Ok(())
}

/// `save_all` inside the caller's transaction (the cheque register writes a cheque and the documents it settles
/// together); after committing, the caller refreshes the customers' portals (`touch_portals`).
pub(crate) async fn save_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, docs: &mut [&mut Stored]) -> AppResult<()> {
    if docs.len() > 1 {
        crate::orders::lock_invoices(tx, ctx, &docs.iter().map(|s| s.id).collect::<Vec<_>>()).await?;
    }
    let mut stamps = Vec::with_capacity(docs.len());
    for s in docs.iter() {
        // A payment after a write-off recovers the bad debt, and which one does follows from the others: a filed VAT
        // return keeps its relief (Decree-Law Art. 64), as closed books do.
        if !s.doc.write_offs.is_empty() {
            let was = load_in(&mut *tx, ctx, s.id).await?.doc.bad_debts().events;
            let is = s.doc.bad_debts().events;
            let moved = was.iter().filter(|e| !is.contains(e)).chain(is.iter().filter(|e| !was.contains(e)));
            crate::filings::ensure_unlocked_in(&mut *tx, ctx.id, moved.map(|e| e.date)).await?;
        }
        crate::revisions::track(&mut *tx, ctx, "invoices", s.id, &s.doc).await?;
        // An issued document is posted: each version of it goes into the posting chain (B159).
        let sealed = match s.issued() {
            true => crate::chain::seal(&mut *tx, ctx, "invoices", s.id, &s.doc).await?,
            false => seal_doc(&ctx.dek, "invoices", s.id, &s.doc),
        };
        // greatest(…): the revision always moves, even if the clock repeats a value. The e-invoice status and its
        // next step, in plaintext for the automation run (migration 0105), always follow the sealed document.
        let stamp: Option<OffsetDateTime> = sqlx::query_scalar(
            "UPDATE invoices SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond'), \
             einvoice_status = $5, einvoice_next_at = $6, einvoice_due = $7, einvoice_ref_hash = $8 \
             WHERE id = $1 AND company_id = $2 AND updated_at = $4 RETURNING updated_at",
        )
        .bind(s.id)
        .bind(ctx.id)
        .bind(sealed)
        .bind(s.updated_at)
        .bind(s.issued().then_some(&s.doc.einvoice.status))
        .bind(s.issued().then(|| s.doc.einvoice.next_at()).flatten())
        .bind(due_unsent(&s.doc).filter(|_| s.issued()))
        .bind(s.doc.einvoice.ref_hash().filter(|_| s.issued()).map(|h| h.to_vec()))
        .fetch_optional(&mut *tx)
        .await?;
        stamps.push(stamp.ok_or_else(changed)?);
    }
    for (s, t) in docs.iter_mut().zip(stamps) {
        s.updated_at = t;
    }
    Ok(())
}

pub(crate) async fn touch_portals(st: &AppState, ctx: &CompanyCtx, docs: &[&mut Stored]) {
    // The customer portal shows issued documents: payments, applied credit and payment links change it.
    let mut customers: Vec<Uuid> = docs.iter().filter(|s| s.issued()).filter_map(|s| s.doc.input.customer_id).collect();
    customers.sort();
    customers.dedup();
    for c in customers {
        crate::portal::touch(st, ctx, Some(c)).await;
    }
    for s in docs.iter().filter(|s| s.issued()) {
        crate::sales::refresh_share(st, ctx, crate::sales::DocKind::Invoice, s.id).await;
    }
}

/// The deadline of an e-invoice a live provider does not have yet (`invoices.einvoice_due`, which the bell counts).
fn due_unsent(doc: &InvoiceDoc) -> Option<Date> {
    doc.einvoice_due.as_deref().and_then(v::parse_date).filter(|_| !doc.einvoice.sent() && doc.excluded().is_none())
}

pub fn today() -> Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date() // Gulf Standard Time
}

// ---------------------------------------------------------------------------
// Validation of the editable part (structure only; PINT AE completeness is checked on issue)
// ---------------------------------------------------------------------------

fn opt_date(e: &mut Errors, field: &str, value: &Option<String>) -> Option<Date> {
    let d = value.as_deref().map(v::parse_date);
    if d == Some(None) {
        e.add(field, "invalid_date");
    }
    d.flatten()
}

/// The payment fields a deemed supply and the UAE payment means list allow; issuing applies it again to drafts saved
/// before them. Nothing is paid for a deemed supply: no due date or terms, means 1 "instrument not defined" (the
/// official sample; ibr-127-ae and ibr-191-ae exempt it). Payment to bank account (42) is a credit transfer, a bank
/// card (48) a credit card.
pub fn payment_fields(input: &mut InvoiceInput) {
    if input.deemed() {
        (input.payment_means, input.due_date, input.terms) = ("1".into(), None, None);
    }
    match input.payment_means.as_str() {
        "42" => input.payment_means = "30".into(),
        "48" => input.payment_means = "54".into(),
        _ => {}
    }
}

pub fn normalize(input: &mut InvoiceInput) {
    normalize_document(input, false);
}

/// A legacy document merge also normalizes the portable fields. Only issued
/// documents can keep the frozen amounts checked by `credits::restored_values`.
pub(crate) fn normalize_document(input: &mut InvoiceInput, issued: bool) {
    input.currency = input.currency.to_ascii_uppercase();
    if input.kind != "invoice" {
        input.debit_note = None;
    }
    if input.kind != "invoice" || input.debit_note.is_some() {
        input.stock_release_date = None;
    }
    if input.kind == "self_billed" {
        // A purchase: no stock leaves (catalogue items are for sales). A credit-note reference makes it a
        // self-billed credit note.
        input.location_id = None;
        input.sales_order_id = None;
        input.deposit = false;
        input.delivery = None;
        for l in &mut input.lines {
            l.item_id = None;
        }
    }
    payment_fields(input);
    if !input.flag(pint_ae::FLAG_FREE_ZONE) {
        input.beneficiary = None;
    }
    if let Some(d) = &mut input.delivery {
        d.normalize();
    }
    // An advance moves no goods and deducts nothing; a debit note bills no ordered quantity and deducts no
    // advance (it only raises the tax of its invoice).
    let (deposit, debit) = (input.deposit, input.debit_note.is_some());
    let clear = deposit || debit || input.kind == "self_billed";
    for l in input.lines.iter_mut().filter(|_| clear) {
        l.order_line = None;
        l.deposit_id = None;
        if deposit {
            l.item_id = None;
        }
    }
    // Choosing a principal is choosing disclosed agent billing (flag 6 follows it).
    if input.principal_id.is_some() {
        input.set_flag(pint_ae::FLAG_AGENT, true);
    }
    let margin = input.margin();
    if !margin {
        input.margin_confirmed = false;
    }
    if input.debit_note.is_some() || input.credit() {
        // The additional tax is due in the period the increase is identified (Art. 62(1)), and a credit note's tax
        // reduces output tax in the period of the adjustment it records (Art. 63; FTA guide VATG001 section 12.4):
        // neither reuses the original date of supply.
        input.supply_date = None;
    }
    input.emirate = input.emirate.take().map(|e| e.trim().to_ascii_uppercase()).filter(|e| !e.is_empty());
    input.einvoice_excluded =
        input.einvoice_excluded.take().map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty());
    if !input.credit() {
        if let Some(c) = &mut input.credit_note {
            c.event_date = None;
        }
    }
    let trimmed = |x: &mut Option<String>| *x = x.take().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    for x in [
        &mut input.exclusion_evidence,
        &mut input.customs_cleared_on,
        &mut input.rc_declared_on,
        &mut input.customs_declaration,
        &mut input.incoterms,
        &mut input.tax_free_tag,
        &mut input.issue_date_reason,
    ] {
        trimmed(x);
    }
    input.incoterms = input.incoterms.take().map(|i| i.to_ascii_uppercase());
    // A tax-free tag is a sale's; only metal scrap is declared supply by supply.
    if input.kind != "invoice" || input.debit_note.is_some() {
        input.tax_free_tag = None;
    }
    if !input.lines.iter().any(|l| l.tax_category == "AE" && l.rc_goods_type.as_deref() == Some(RC_SCRAP)) {
        input.rc_declared_on = None;
    }
    if input.currency == "AED" {
        input.exchange_rate = None;
    }
    for a in &mut input.adjustments {
        a.tax_category = a.tax_category.trim().to_ascii_uppercase();
        trimmed(&mut a.reason);
        a.reason_code = a.reason_code.take().map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty());
        if a.tax_category != "E" {
            a.exemption_code = None;
        }
        a.on_behalf &= a.charge;
    }
    let mut seen = std::collections::HashSet::new();
    input.attachments.retain(|id| seen.insert(*id));
    if input.kind == "self_billed" {
        // The supplier's documents: none of ours to embed.
        (input.attachments, input.embed_pdf) = (Vec::new(), false);
    }
    let credit = input.credit();
    for note in [&mut input.credit_note, &mut input.debit_note].into_iter().flatten() {
        if !issued {
            note.values.clear();
        }
        if !credit || note.original_invoice_id.is_some() {
            note.previous_aed = None;
        }
    }
    if let Some(c) = &mut input.credit_note {
        if !credit || input.kind == "self_billed" {
            c.references.clear(); // only a sales credit note credits several invoices
        }
        let original = c.original_invoice_id;
        c.references.retain(|r| r.invoice_id.is_none() || r.invoice_id != original);
    }
    // Fils of its own only on a progress certificate's lines and on the notes crediting it.
    let billing = input.certificate.is_some() && input.lines.iter().any(|l| l.order_line.is_some());
    let certified = billing || input.kind == "credit_note";
    for l in &mut input.lines {
        l.tax_category = l.tax_category.to_ascii_uppercase();
        // A margin-scheme invoice has every line in `N` (ibr-116-ae); only those lines carry a purchase price.
        if margin {
            l.tax_category = calc::MARGIN.into();
        } else if l.tax_category != calc::MARGIN {
            l.purchase_price = None;
        }
        l.item_type = l.item_type.to_ascii_uppercase();
        l.unit_code = l.unit_code.to_ascii_uppercase();
        l.hs_code = l.hs_code.take().map(|h| h.replace(['.', ' '], ""));
        trimmed(&mut l.gtin);
        trimmed(&mut l.service_code);
        if l.unit_code.is_empty() {
            l.unit_code = "C62".into();
        }
        if l.tax_category != "E" {
            l.exemption_code = None;
        }
        if l.tax_category != "AE" {
            l.rc_goods_type = None;
        }
        l.would_be_taxable &= l.tax_category == "O" && input.kind != "self_billed";
        l.summary &= l.item_id.is_none();
        l.origin_country = l.origin_country.take().map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty());
        // A credit note takes nothing back from the stock book: the purchase stays the sale's.
        if l.tax_category != calc::MARGIN || input.kind != "invoice" || input.debit_note.is_some() {
            l.margin_sources.clear();
        }
        if !issued {
            l.margin_cost = None;
            l.margin_credit.clear();
        }
        l.margin_sources.sort();
        l.margin_sources.dedup();
        crate::items::LotLine::normalize(&mut l.lots);
        l.components.clear(); // the server's, frozen on issue
        l.kit_deliveries.clear();
        (l.retention_rate, l.retention_aed) = (None, None); // the app's, set on issue
        if !issued && !certified {
            l.rounding = None;
        }
    }
    // Retention (B151): an invoice's (or an order's), never an advance's, a debit note's, a margin-scheme, agent or
    // deemed sale's, or a release's; on-release retention becomes the invoice's retention lines. A credit note keeps the
    // retention lines it copied, so it reverses the VAT and the 1105 of what it credits.
    let release = input.lines.iter().any(|l| l.retention_of.is_some());
    if input.kind != "invoice" || input.deposit || debit || margin || input.agent() || input.deemed() || release {
        input.retention = None;
        input.advance_recovery = None;
    }
    input.billing_frequency =
        input.billing_frequency.take().map(|f| f.trim().to_ascii_uppercase()).filter(|f| !f.is_empty());
    if let Some(c) = &mut input.contract {
        c.reference = c.reference.trim().to_string();
    }
    if input.contract.as_ref().is_some_and(|c| c.reference.is_empty()) {
        input.contract = None;
    }
    if let Some(r) = &mut input.retention {
        r.vat = r.vat.trim().to_ascii_lowercase();
        r.schedule.sort_by(|a, b| a.date.cmp(&b.date));
    }
    if !input.lines.iter().any(|l| l.order_line.is_some()) {
        input.certificate = None;
    }
    if input.kind == "invoice" {
        input.lines.retain(|l| !l.retention);
        if let Some(r) = input.retention.clone().filter(|r| r.vat == "on_release") {
            let extra = retention_lines(&input.lines, &r);
            input.lines.extend(extra);
        }
    }
    if !issued {
        input.discount_before_retention();
    }
}

/// A GTIN as scheme 0160 carries it: 8 to 14 digits.
fn is_gtin(g: &str) -> bool {
    (8..=14).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit())
}

pub fn validate(input: &InvoiceInput) -> AppResult<()> {
    let mut e = Errors::default();
    if !["invoice", "credit_note", "self_billed"].contains(&input.kind.as_str()) {
        e.add("kind", "invalid");
    }
    if input.agent() && input.principal_id.is_none() {
        e.add("principal_id", "required"); // BTAE-14, ibr-137-ae
    }
    if input.kind == "self_billed" && (input.margin() || input.agent()) {
        e.add("transaction_flags", "not_for_self_billing"); // we buy: neither margin-scheme sales nor agent billing
    }
    if input.customer_id.is_none() {
        e.add("customer_id", "required");
    }
    // As `orders::request_deposit`: margin-scheme, agent and reverse-charge sales are not deposit-shaped.
    // A deemed supply, as well: nothing is paid for it.
    if input.deposit
        && (input.margin()
            || input.agent()
            || input.deemed()
            || input.lines.iter().any(|l| !["S", "Z", "E", "O"].contains(&l.tax_category.as_str())))
    {
        e.add("deposit", "invalid");
    }
    let issue = v::parse_date(&input.issue_date);
    if issue.is_none() {
        e.add("issue_date", if input.issue_date.is_empty() { "required" } else { "invalid_date" });
    }
    if let (Some(due), Some(issue)) = (opt_date(&mut e, "due_date", &input.due_date), issue) {
        if due < issue {
            e.add("due_date", "out_of_range");
        }
    }
    opt_date(&mut e, "stock_release_date", &input.stock_release_date);
    if let (Some(supply), Some(issue)) = (opt_date(&mut e, "supply_date", &input.supply_date), issue) {
        if supply > issue {
            e.add("supply_date", "out_of_range");
        }
    }
    if !v::is_currency(&input.currency) {
        e.add("currency", "invalid");
    }
    if input.emirate.as_deref().is_some_and(|em| !v::EMIRATES.contains(&em)) {
        e.add("emirate", "invalid");
    }
    if input
        .einvoice_excluded
        .as_deref()
        .is_some_and(|x| !crate::mandate::EXCLUSIONS.contains(&x) && !crate::mandate::EVIDENCED.contains(&x))
    {
        e.add("einvoice_excluded", "invalid");
    }
    e.opt_text("exclusion_evidence", &input.exclusion_evidence, 500);
    opt_date(&mut e, "customs_cleared_on", &input.customs_cleared_on);
    if let Some(value) = input.customs_value_aed {
        e.decimal("customs_value_aed", value, Decimal::ZERO, Decimal::from(1000), 2);
    }
    match input.exchange_rate {
        None if input.currency != "AED" => e.add("exchange_rate", "required"),
        Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
        None => {}
    }
    if input.transaction_flags.len() != 8 || !input.transaction_flags.bytes().all(|b| b == b'0' || b == b'1') {
        e.add("transaction_flags", "invalid");
    }
    if !PAYMENT_MEANS.contains(&input.payment_means.as_str()) {
        e.add("payment_means", "invalid");
    }
    let start = opt_date(&mut e, "period_start", &input.period_start);
    let end = opt_date(&mut e, "period_end", &input.period_end);
    if input.transaction_flags.as_bytes().get(3) == Some(&b'1') {
        // A summary may be issued in the next month, but VAT still belongs to the supplies
        // (Decree-Law Art. 25, Executive Regulation Art. 59(6), 59(13)(b)). Notes adjust separately.
        if !input.credit() && input.debit_note.is_none() {
            match input.supply_date.as_deref().and_then(v::parse_date) {
                None if input.supply_date.is_none() => e.add("supply_date", "required"),
                // A continuous supply is taxed on its invoice's day, also after the days it bills (Decree-Law Art. 26(1)).
                Some(day)
                    if start.is_some_and(|s| day < s)
                        || (!input.flag(pint_ae::FLAG_CONTINUOUS) && end.is_some_and(|en| day > en)) =>
                {
                    e.add("supply_date", "out_of_range");
                }
                _ => {}
            }
        }
        // Summary invoices must state the period they cover (ibr-138-ae).
        if start.is_none() {
            e.add("period_start", "required");
        }
        if end.is_none() {
            e.add("period_end", "required");
        }
    }
    if let (Some(s), Some(en)) = (start, end) {
        if en < s {
            e.add("period_end", "out_of_range");
        }
        // A summary tax invoice covers the supplies of one calendar month, and is due 14 days after it (Executive
        // Regulation Art. 59(6), 59(13)(b)): 1 January to 5 February is two invoices.
        if input.transaction_flags.as_bytes().get(3) == Some(&b'1') && (s.year(), s.month()) != (en.year(), en.month())
        {
            e.add("period_end", "not_same_month");
        }
    }
    // IBT-008 sits in the invoice period, which needs a date (ibr-co-19); "other" needs a note saying how (ibr-160-ae).
    if let Some(f) = &input.billing_frequency {
        if !BILLING_FREQUENCIES.contains(&f.as_str()) {
            e.add("billing_frequency", "invalid");
        } else if start.is_none() || end.is_none() {
            e.add(if start.is_none() { "period_start" } else { "period_end" }, "required");
        }
        if f == "OTH" && input.notes.as_deref().is_none_or(|n| n.trim().is_empty()) {
            e.add("notes", "required");
        }
    }
    if let Some(c) = &input.contract {
        e.text("contract.reference", &c.reference, 1, 100);
        if let Some(v) = c.value {
            e.decimal("contract.value", v, Decimal::ZERO, Decimal::from(1_000_000_000_000u64), 2);
        }
    }
    for (field, value, max) in [
        ("purchase_order", &input.purchase_order, 100),
        ("buyer_reference", &input.buyer_reference, 100),
        ("notes", &input.notes, 2000),
        ("terms", &input.terms, 1000),
    ] {
        e.opt_text(field, value, max);
    }
    if input.credit() {
        match &input.credit_note {
            None => e.add("credit_note.reason_code", "required"),
            Some(cn) => {
                if !CREDIT_REASONS.contains(&cn.reason_code.as_str()) {
                    e.add("credit_note.reason_code", "invalid");
                }
                // Every reason except a volume discount must reference the original invoice (ibr-055-ae).
                if cn.reason_code != "VD" {
                    if cn.original_number.is_none() {
                        e.add("credit_note.original_number", "required");
                    }
                    if cn.original_issue_date.is_none() {
                        e.add("credit_note.original_issue_date", "required");
                    }
                }
                let original = opt_date(&mut e, "credit_note.original_issue_date", &cn.original_issue_date);
                // Output tax is adjusted after the supply (Decree-Law Art. 61(1)): a note is not dated before its invoice.
                if issue.zip(original).is_some_and(|(issue, original)| issue < original) {
                    e.add("issue_date", "before_original");
                }
                // A number typed for an invoice issued elsewhere; one booked here gives its own, whole (a buyer's
                // number can be longer: `received_sale`).
                if cn.original_invoice_id.is_none() {
                    e.opt_text("credit_note.original_number", &cn.original_number, 100);
                }
                if let Some(value) = cn.previous_aed {
                    e.decimal(
                        "credit_note.previous_aed",
                        value,
                        Decimal::ZERO,
                        Decimal::from(1_000_000_000_000_000_000u64),
                        2,
                    );
                }
                e.opt_text("credit_note.reason", &cn.reason, 500);
                // The event comes before the note that records it.
                if let (Some(event), Some(issue)) = (opt_date(&mut e, "credit_note.event_date", &cn.event_date), issue)
                {
                    if event > issue {
                        e.add("credit_note.event_date", "out_of_range");
                    }
                }
            }
        }
    }
    if let Some(dn) = &input.debit_note {
        if !DEBIT_REASONS.contains(&dn.reason_code.as_str()) {
            e.add("debit_note.reason_code", "invalid");
        }
        if dn.original_number.is_none() {
            e.add("debit_note.original_number", "required");
        }
        match &dn.original_issue_date {
            None => e.add("debit_note.original_issue_date", "required"),
            d => {
                let original = opt_date(&mut e, "debit_note.original_issue_date", d);
                if issue.zip(original).is_some_and(|(issue, original)| issue < original) {
                    e.add("issue_date", "before_original");
                }
            }
        }
        if let Some(day) = opt_date(&mut e, "debit_note.event_date", &dn.event_date)
            && (issue.is_some_and(|d| d < day)
                || dn.original_issue_date.as_deref().and_then(v::parse_date).is_some_and(|d| day < d))
        {
            e.add("debit_note.event_date", "out_of_range");
        }
        e.opt_text("debit_note.original_number", &dn.original_number, 100);
        e.opt_text("debit_note.reason", &dn.reason, 500);
    }
    if let Some(d) = &input.delivery {
        d.validate(&mut e, "delivery.");
    }
    if let Some(b) = &input.beneficiary {
        e.opt_text("beneficiary.name", &b.name, 200);
        e.text("beneficiary.id", &b.id, 1, 50);
    }
    opt_date(&mut e, "rc_declared_on", &input.rc_declared_on);
    e.opt_text("customs_declaration", &input.customs_declaration, 50);
    e.opt_text("issue_date_reason", &input.issue_date_reason, 500);
    e.opt_text("tax_free_tag", &input.tax_free_tag, 50);
    if input.incoterms.as_deref().is_some_and(|i| !INCOTERMS.contains(&i)) {
        e.add("incoterms", "invalid"); // ibr-196-ae: delivery terms always carry their code
    }
    if input.lines.is_empty() {
        e.add("lines", "required");
    }
    if input.lines.len() > 500 {
        e.add("lines", "too_long");
    }
    let max = Decimal::from(1_000_000_000);
    for (i, l) in input.lines.iter().enumerate() {
        let f = |name: &str| format!("lines.{i}.{name}");
        crate::items::LotLine::check(&l.lots, &mut e, &f("lots."));
        if crate::items::LotLine::total(&l.lots) > l.quantity.abs() {
            e.add(f("lots"), "mismatch");
        }
        e.text(&f("description"), &l.description, 1, 1000);
        e.opt_text(&f("name"), &l.name, 200);
        if !["G", "S", "B"].contains(&l.item_type.as_str()) {
            e.add(f("item_type"), "invalid");
        }
        // Goods need a customs tariff (HS) code on an e-invoice: `pint_ae::check` asks for it on issue,
        // since a consumer's simplified tax invoice is not one. Here only its form.
        if l.hs_code.as_ref().is_some_and(|h| !(4..=12).contains(&h.len()) || !h.bytes().all(|b| b.is_ascii_digit())) {
            e.add(f("hs_code"), "invalid");
        }
        e.opt_text(&f("service_code"), &l.service_code, 50);
        // A deduction of an advance and retention left off are the negative lines (EN 16931 BR-27 keeps prices positive).
        let quantity = if l.deposit_id.is_some() || l.retention { -l.quantity } else { l.quantity };
        if quantity <= Decimal::ZERO {
            e.add(f("quantity"), "out_of_range");
        } else {
            e.decimal(&f("quantity"), quantity, Decimal::ZERO, max, 4);
        }
        // An agent's, a margin-scheme or a deemed supply books no revenue or VAT of its own to deduct an advance from.
        if l.deposit_id.is_some()
            && (l.item_id.is_some() || l.order_line.is_some() || input.agent() || input.margin() || input.deemed())
        {
            e.add(f("deposit_id"), "invalid");
        }
        // A fixed asset is sold on an ordinary invoice (or credited, or charged more on a debit note), once per
        // document, as a supply of its own: standard-rated, zero-rated or exempt (a residential building, bare land); out
        // of scope from a seller outside its VAT registration (`sale_registration`) or inside a VAT group.
        if let Some(a) = l.asset_id {
            if l.item_id.is_some()
                || l.deposit_id.is_some()
                || l.order_line.is_some()
                || input.agent()
                || input.margin()
                || input.deposit
                || input.deemed()
                || input.kind == "self_billed"
                || input.lines[..i].iter().any(|x| x.asset_id == Some(a))
            {
                e.add(f("asset_id"), "invalid");
            }
            if !["S", "Z", "E", "O"].contains(&l.tax_category.as_str()) {
                e.add(f("tax_category"), "invalid");
            }
        }
        // A discount on a negative line would be a negative allowance in the e-invoice.
        if (l.deposit_id.is_some() || l.retention) && l.discount_percent.is_some_and(|d| !d.is_zero()) {
            e.add(f("discount_percent"), "invalid");
        }
        // Retention lines and releases bill no goods, order line, advance or asset (B151).
        if (l.retention || l.retention_of.is_some())
            && (l.item_id.is_some()
                || l.order_line.is_some()
                || l.deposit_id.is_some()
                || l.asset_id.is_some()
                || (l.retention && l.retention_of.is_some())
                || input.deposit
                || input.kind == "self_billed")
        {
            e.add(f(if l.retention { "retention" } else { "retention_of" }), "invalid");
        }
        e.decimal(&f("unit_price"), l.unit_price, Decimal::ZERO, max, 4);
        if l.rounding.is_some_and(|r| r.scale() > 2 || r.abs() > credits::ROUNDING) {
            e.add(f("rounding"), "out_of_range");
        }
        if let Some(d) = l.discount_percent {
            e.decimal(&f("discount_percent"), d, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        }
        if !v::is_unit(&l.unit_code) {
            e.add(f("unit_code"), "invalid"); // ibr-cl-23
        }
        // `N` only on a margin-scheme invoice, where normalize puts every line in it.
        if !calc::CATEGORIES.contains(&l.tax_category.as_str()) && !(input.margin() && l.tax_category == calc::MARGIN) {
            e.add(f("tax_category"), "invalid");
        }
        if let Some(p) = l.purchase_price {
            e.decimal(&f("purchase_price"), p, Decimal::ZERO, max, 4);
        }
        if l.origin_country.as_deref().is_some_and(|c| !v::is_country(c)) {
            e.add(f("origin_country"), "invalid");
        }
        if l.margin_sources.len() > 20 {
            e.add(f("margin_sources"), "too_long");
        }
        // The reverse charge on a self-billed invoice would make us account for the supplier's tax on our own
        // document: not supported.
        if input.kind == "self_billed" && l.tax_category == "AE" {
            e.add(f("tax_category"), "not_for_self_billing");
        }
        if l.tax_category == "E" && !l.exemption_code.as_deref().is_some_and(|c| EXEMPTION_CODES.contains(&c)) {
            e.add(f("exemption_code"), "required");
        }
        if l.tax_category == "AE" {
            // Domestic reverse charge needs the goods type and a GTIN (ibr-166/174-ae).
            if !l.rc_goods_type.as_deref().is_some_and(|c| RC_GOODS.contains(&c)) {
                e.add(f("rc_goods_type"), "required");
            }
            if l.gtin.is_none() {
                e.add(f("gtin"), "required");
            }
        }
        // A GTIN goes out under scheme 0160 on any line (`StandardItemIdentification`): 8 to 14 digits wherever given.
        if l.gtin.as_deref().is_some_and(|g| !is_gtin(g)) {
            e.add(f("gtin"), "invalid");
        }
    }
    if let Some(r) = &input.retention {
        if !RETENTION_VAT.contains(&r.vat.as_str()) {
            e.add("retention.vat", "invalid");
        }
        e.decimal("retention.percent", r.percent, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2);
        if let Some(c) = r.cap {
            e.decimal("retention.cap", c, Decimal::new(1, 2), max, 2);
        }
        if r.schedule.len() > 10 {
            e.add("retention.schedule", "too_long");
        }
        for (i, d) in r.schedule.iter().enumerate() {
            if v::parse_date(&d.date).is_none() {
                e.add(format!("retention.schedule.{i}.date"), "invalid_date");
            }
            e.decimal(
                &format!("retention.schedule.{i}.percent"),
                d.percent,
                Decimal::new(1, 2),
                Decimal::ONE_HUNDRED,
                2,
            );
        }
        // Saturating: a percent beyond the limit is refused above and must not overflow first.
        if r.schedule.iter().fold(Decimal::ZERO, |a, d| a.saturating_add(d.percent)) > Decimal::ONE_HUNDRED {
            e.add("retention.schedule", "out_of_range");
        }
    }
    if let Some(a) = input.advance_recovery {
        e.decimal("advance_recovery", a, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2);
    }
    validate_adjustments(input, &mut e);
    if input.attachments.len() + usize::from(input.embed_pdf) > ATTACHMENTS_MAX.0 {
        e.add("attachments", "too_long");
    }
    if let Some(c) = input.credit_note.as_ref().filter(|_| input.credit()) {
        if c.references.len() > 50 {
            e.add("credit_note.references", "too_long");
        }
        for (i, r) in c.references.iter().enumerate() {
            if r.invoice_id.is_none() {
                e.add(format!("credit_note.references.{i}.invoice_id"), "required");
            }
            if c.original_invoice_id.is_none() || c.reason_code == "VD" {
                e.add(format!("credit_note.references.{i}.invoice_id"), "invalid"); // after the original, never alone
            }
            if c.references[..i].iter().any(|x| x.invoice_id == r.invoice_id) {
                e.add(format!("credit_note.references.{i}.invoice_id"), "duplicate");
            }
            // Taken from the invoices on issue; a draft keeps what it was given, within bounds.
            e.text(&format!("credit_note.references.{i}.number"), &r.number, 0, 100);
            e.text(&format!("credit_note.references.{i}.issue_date"), &r.issue_date, 0, 10);
        }
    }
    e.finish()?;
    if input.retention.as_ref().is_some_and(|r| r.vat == "upfront") {
        input.check_upfront(&calc::compute_doc(&input.lines, &input.adjustments, &[], Decimal::ONE))?;
    }
    Ok(())
}

/// Document-level allowances and charges (`calc::Adjustment`): an amount or a percentage, a reason or its code from
/// UNCL 5189 or 7161 (ibr-033/038, ibr-cl-19/20), a category of the catalogue (not `N`, ibr-114/115-ae) with its
/// exemption code when exempt (ibr-168/169-ae), and never a category below zero (taxable amounts are never
/// negative). Not on a margin-scheme invoice (its VAT is per line, on margins), nor on an advance or a document
/// deducting one (their categories carry the advance in 2400).
fn validate_adjustments(input: &InvoiceInput, e: &mut Errors) {
    if input.adjustments.is_empty() {
        return;
    }
    if input.adjustments.len() > 20 {
        e.add("adjustments", "too_long");
    }
    if input.margin() || input.deposit || input.lines.iter().any(|l| l.deposit_id.is_some()) {
        e.add("adjustments", "invalid");
    }
    let max = Decimal::from(1_000_000_000);
    for (i, a) in input.adjustments.iter().enumerate() {
        let f = |name: &str| format!("adjustments.{i}.{name}");
        match (a.amount, a.percent) {
            (Some(x), None) => e.decimal(&f("amount"), x, Decimal::new(1, 2), max, 2),
            (None, Some(p)) => e.decimal(&f("percent"), p, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2),
            _ => e.add(f("amount"), "required"),
        }
        e.opt_text(&f("reason"), &a.reason, 200);
        let list = if a.charge { crate::codelists::CHARGE_REASONS } else { crate::codelists::ALLOWANCE_REASONS };
        match a.reason_code.as_deref() {
            Some(c) if !v::listed(list, c) => e.add(f("reason_code"), "invalid"),
            None if a.reason.is_none() => e.add(f("reason"), "required"),
            _ => {}
        }
        if !calc::CATEGORIES.contains(&a.tax_category.as_str()) {
            e.add(f("tax_category"), "invalid");
        }
        if a.tax_category == "E" && !a.exemption_code.as_deref().is_some_and(|c| EXEMPTION_CODES.contains(&c)) {
            e.add(f("exemption_code"), "required");
        }
        if input.kind == "self_billed" && a.tax_category == "AE" {
            e.add(f("tax_category"), "not_for_self_billing");
        }
    }
    // Totals only from amounts already within their limits: an out-of-range one would overflow the computation.
    if !e.0.is_empty() {
        return;
    }
    let t = calc::compute_doc(&input.lines, &input.adjustments, &[], Decimal::ONE);
    for b in t.breakdown.iter().filter(|b| b.taxable < Decimal::ZERO) {
        if let Some(i) = input.adjustments.iter().position(|a| !a.charge && a.tax_category == b.category) {
            e.add(format!("adjustments.{i}.amount"), "out_of_range");
        }
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/invoices", get(list).post(create))
        .route("/api/companies/{cid}/invoices/deposit-accounts", get(deposit_accounts_route))
        .route("/api/companies/{cid}/invoices/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/invoices/{id}/issue", post(issue))
        .route("/api/companies/{cid}/invoices/{id}/late-supply", post(late_supply))
        .route("/api/companies/{cid}/invoices/{id}/credit-note", post(credit_note))
        .route("/api/companies/{cid}/invoices/{id}/debit-note", post(debit_note))
        .route("/api/companies/{cid}/invoices/{id}/charge-vat", post(charge::charge_vat))
        .route("/api/companies/{cid}/invoices/{id}/payments", post(add_payment))
        .route("/api/companies/{cid}/invoices/{id}/payments/{pid}", delete(remove_payment))
        .route("/api/companies/{cid}/invoices/{id}/apply-credit", post(apply))
        .route("/api/companies/{cid}/invoices/{id}/xml", get(xml))
        .route("/api/companies/{cid}/invoices/{id}/submit", post(submit))
        .route("/api/companies/{cid}/invoices/{id}/refresh", post(refresh))
        .route("/api/companies/{cid}/dashboard", get(dashboard))
        .route("/api/companies/{cid}/reports/vat", get(vat_report))
}

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<String>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    let self_billed = q.kind.as_deref() == Some("self_billed");
    need_purchases(&ctx, q.kind.as_deref().unwrap_or_default(), false)?;
    let all = load_kinds(&st.db, &ctx, self_billed).await?;
    let (customers, today) = (customer_map(&st, &ctx).await?, today());
    Ok(Json(
        all.iter()
            .filter(|s| q.kind.as_deref().is_none_or(|k| k == s.kind))
            .map(|s| {
                // The list's optional columns and filters (docs/CUSTOMIZATION.md); summaries elsewhere leave them out.
                let mut v = s.summary(s.customer_name(&customers), today);
                v["custom_fields"] = json!(s.doc.input.custom_fields);
                v
            })
            .collect(),
    ))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut s = load_any(&st, &ctx, id, false).await?;
    // Pick up card payments made through the invoice's payment link (at most once a minute).
    if let Err(e) = crate::payments::sync_one(&st, &ctx, &mut s, false).await {
        tracing::warn!("payment link sync failed for invoice {id}: {e:?}");
    }
    // Refunds through a payment's provider: asked about again while pending, recorded once confirmed.
    let mut refunds = None;
    let synced = if s.kind == "credit_note" {
        crate::payments::credit_note_refunds(&st, &ctx, &s).await.map(|(list, changed)| {
            refunds = Some(list);
            changed
        })
    } else if s.doc.online_refunds.iter().any(crate::payments::asked_again) {
        crate::payments::sync_refunds(&st, &ctx, id).await.map(|(_, changed)| changed)
    } else {
        Ok(false)
    };
    match synced {
        Ok(true) => s = load_any(&st, &ctx, id, false).await?,
        Ok(false) => {}
        Err(e) => tracing::warn!("refund check failed for invoice {id}: {e:?}"),
    }
    let live = match (&s.doc.customer, s.doc.input.customer_id) {
        (None, Some(cid)) => customers::load(&st.db, &ctx, cid).await.ok(),
        _ => None,
    };
    let mut out = issued_json(&st, &ctx, &s, live.as_ref()).await?;
    if let Some(c) = s.doc.input.customer_id
        && crate::sanctions::known_hold(&st, &ctx, c).await?
    {
        out["sanctions_hold"] = json!(true);
    }
    if s.doc.input.retention.is_some() && s.issued() {
        out = crate::retention::with_state(out, &s, &load_all(&st, &ctx).await?);
    }
    // A draft names its principal as it is now (the issued document keeps its own copy).
    if let (None, Some(p)) = (&s.doc.principal, s.doc.input.principal_id) {
        out["principal"] = json!(customers::load(&st.db, &ctx, p).await.ok());
    }
    if let Some(r) = refunds {
        out["online_refunds"] = json!(r);
    }
    // A draft sent for approval: waiting, or rejected with the reason (docs/PURCHASING.md "Approvals").
    if !s.issued() {
        out["approval"] = crate::approvals::state_of(&st, &ctx, "invoice", id).await?;
    }
    Ok(Json(out))
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut input): Input<InvoiceInput>,
) -> AppResult<Response> {
    sales_fields(&st, &ctx, None, &mut input).await?;
    let (s, customer) = insert_draft(&st, &ctx, input, true, None).await?;
    Ok((StatusCode::CREATED, Json(s.to_json(Some(&customer)))).into_response())
}

/// Custom fields of a sales document as people enter them (docs/CUSTOMIZATION.md); a self-billed invoice is
/// the supplier's document and carries none.
pub async fn sales_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
    input: &mut InvoiceInput,
) -> AppResult<Vec<String>> {
    if input.kind == "self_billed" {
        input.custom_fields.clear();
        return Ok(Vec::new());
    }
    crate::custom_fields::check(st, ctx, "invoice", id, &mut input.custom_fields).await
}

/// Each line's income account and tracking dimensions (B115, B116): an account left out is its item's sales account,
/// dimensions left out the item's, else the customer's, else the stock location's (`dimensions::fill`); an account is an
/// income account of the chart, and lines that book no revenue name none. `member`: a member saves the draft, so the
/// dimensions required on sales are needed too (the till, recurring runs and other documents the app makes take the
/// defaults only). Run on every save of a draft and again on issue, so the issued document keeps what it posts.
pub async fn line_accounts(
    st: &AppState,
    ctx: &CompanyCtx,
    input: &mut InvoiceInput,
    customer: &Customer,
    member: bool,
) -> AppResult<()> {
    // A self-billed invoice is the supplier's document, booked as our purchase.
    if input.kind == "self_billed" || input.lines.is_empty() {
        return Ok(());
    }
    let all = crate::dimensions::load(st, ctx).await?;
    // A credit or debit note of our invoice: a line it copies from that invoice (same item and description: `note_input`,
    // the till's returns) posts where the invoice did, with no defaults of today (no account: sales; no values:
    // unassigned) and no value required, its values allowed though archived since (a credit note is owed whatever became
    // of the branch). A new line on the note (a plan change's proration) is like any other.
    let original = [&input.credit_note, &input.debit_note].into_iter().flatten().find_map(|r| r.original_invoice_id);
    let invoice_lines = match original {
        Some(id) => load(st, ctx, id).await.map(|o| o.doc.input.lines).unwrap_or_default(),
        None => Vec::new(),
    };
    let copied = |l: &Line| invoice_lines.iter().any(|o| o.item_id == l.item_id && o.description == l.description);
    let mut unarchived = all.clone();
    for d in &mut unarchived {
        d.archived = false;
        d.values.iter_mut().for_each(|v| v.archived = false);
    }
    let mut ids: Vec<Uuid> = input.lines.iter().filter_map(|l| l.item_id).collect();
    ids.sort();
    ids.dedup();
    let mut items: HashMap<Uuid, crate::items::ItemData> = HashMap::new();
    for id in ids {
        // An item deleted since keeps nothing to default from.
        if let Ok(i) = crate::items::load_item(st, ctx, id).await {
            items.insert(id, i.data);
        }
    }
    let location = if all.is_empty() {
        crate::dimensions::Dims::new()
    } else {
        let id = crate::inventory::location_for(st, ctx, input.location_id).await?;
        let list = crate::inventory::load_locations(st, ctx).await?;
        list.into_iter().find(|l| l.id == id).map(|l| l.data.dims).unwrap_or_default()
    };
    let chart = crate::ledger::Chart::load(st, ctx).await?;
    let mut e = Errors::default();
    for (i, l) in input.lines.iter_mut().enumerate() {
        let item = l.item_id.and_then(|id| items.get(&id));
        let revenue = l.is_supply() && l.asset_id.is_none();
        let mirror = copied(l);
        if !revenue {
            l.account = None;
        } else if l.account.is_none() && !mirror {
            l.account = item.and_then(|x| x.sales_account.clone());
        }
        if let Some(a) = &l.account {
            if !chart.0.get(a).is_some_and(|x| x.kind == crate::ledger::AccountType::Income) {
                e.add(format!("lines.{i}.account"), "invalid");
            }
        }
        if revenue && !mirror {
            let none = crate::dimensions::Dims::new();
            let defaults = [item.map_or(&none, |x| &x.dims), &customer.data.dims, &location];
            crate::dimensions::fill(&all, &mut l.dims, &defaults);
        }
        if !l.dims.is_empty() || member {
            let required = (member && revenue && !mirror).then_some("sales");
            let known = if mirror { &unarchived } else { &all };
            crate::dimensions::check(known, &l.dims, &format!("lines.{i}.dims"), required, &mut e);
        }
    }
    e.finish()
}

/// `insert_draft` inside the caller's transaction, returning the new id (a recurring run commits its
/// claim and the draft together). The caller writes the audit entry.
pub async fn insert_draft_in(ctx: &CompanyCtx, db: &mut sqlx::PgConnection, input: InvoiceInput) -> AppResult<Uuid> {
    insert_with_source(ctx, db, input, (None, false)).await
}

/// The rate of a document made from another one: the Central Bank's for its own day (`InvoiceInput::reset_rate`). Without
/// one the rate typed there stays, to be checked (`true`, `InvoiceDoc::rate_unchecked`).
pub(crate) async fn generated_rate(
    st: &AppState,
    ctx: &CompanyCtx,
    input: &mut InvoiceInput,
    rated_on: Option<&str>,
) -> AppResult<(Option<crate::fx::Source>, bool)> {
    let typed = input.exchange_rate;
    input.reset_rate(rated_on);
    let source = vat_rate(st, ctx, input).await?;
    let unchecked = input.currency != "AED" && input.exchange_rate.is_none();
    if unchecked {
        input.exchange_rate = typed;
    }
    Ok((source, unchecked))
}

/// A new supply generated from a quote, order, retention or schedule (VAT Law Art. 69).
pub(crate) async fn insert_generated(
    st: &AppState,
    ctx: &CompanyCtx,
    db: &mut sqlx::PgConnection,
    mut input: InvoiceInput,
    rated_on: Option<&str>,
) -> AppResult<Uuid> {
    let rate = generated_rate(st, ctx, &mut input, rated_on).await?;
    insert_with_source(ctx, db, input, rate).await
}

async fn insert_with_source(
    ctx: &CompanyCtx,
    db: &mut sqlx::PgConnection,
    mut input: InvoiceInput,
    (fx_source, rate_unchecked): (Option<crate::fx::Source>, bool),
) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    normalize(&mut input);
    // A draft without any rate asks for it: everything else is checked.
    let missing = rate_unchecked && input.exchange_rate.is_none();
    if missing {
        input.exchange_rate = Some(Decimal::ONE);
    }
    validate(&input)?;
    if missing {
        input.exchange_rate = None;
    }
    need_purchases(ctx, &input.kind, true)?;
    need_assets(ctx, &input)?;
    // On the caller's connection: asking the pool for a second one while holding the run's row lock can
    // starve the pool when many companies automate at once.
    let deleted: Option<bool> =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM customers WHERE id = $1 AND company_id = $2")
            .bind(input.customer_id)
            .bind(ctx.id)
            .fetch_optional(&mut *db)
            .await?;
    if deleted != Some(false) {
        let code = if deleted.is_some() { "in_trash" } else { "invalid" };
        return Err(AppError::field("customer_id", code));
    }
    let id = Uuid::now_v7();
    let created_by = Some(ctx.auth.user_id);
    let doc = InvoiceDoc { input, created_by, fx_source, rate_unchecked, ..Default::default() };
    sqlx::query("INSERT INTO invoices (id, company_id, kind, status, data) VALUES ($1, $2, $3, 'draft', $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(&doc.input.kind)
        .bind(seal_doc(&ctx.dek, "invoices", id, &doc))
        .execute(&mut *db)
        .await?;
    crate::review::consider_in(db, ctx, "invoice", id, None).await?;
    Ok(id)
}

/// The preceding document in the XML and printed note must be the one settled
/// (Executive Regulation Art. 60(1)(g)). A draft can still be moved between buyers,
/// but a mismatched reference cannot be issued or supply another buyer's details.
pub(crate) async fn linked_original(
    st: &AppState,
    ctx: &CompanyCtx,
    input: &mut InvoiceInput,
    issuing: bool,
) -> AppResult<Option<Stored>> {
    let credit = input.credit();
    let note = if credit { &input.credit_note } else { &input.debit_note };
    let Some(id) = note.as_ref().and_then(|n| n.original_invoice_id) else { return Ok(None) };
    let self_billed = input.kind == "self_billed";
    let kind = if self_billed { "self_billed" } else { "invoice" };
    match fetch(st, ctx, id, self_billed).await {
        Ok(o)
            if o.issued()
                && o.kind == kind
                && !o.doc.input.credit()
                && o.doc.input.customer_id == input.customer_id
                && o.doc.input.same_principal(input) =>
        {
            let note = if credit { &mut input.credit_note } else { &mut input.debit_note };
            let note = note.as_mut().expect("note checked");
            note.original_number = o.original_number();
            note.original_issue_date = Some(o.doc.input.issue_date.clone());
            // An invoice in the books gives its value itself (`previous_aed` is for one issued elsewhere).
            note.previous_aed = None;
            if credit {
                input.percentages_as(&o.doc.input);
            }
            Ok(Some(o))
        }
        Ok(_) | Err(AppError::Api { code: "not_found", .. }) => {
            if !issuing {
                return Ok(None);
            }
            let field = if credit { "credit_note.original_invoice_id" } else { "debit_note.original_invoice_id" };
            Err(AppError::field(field, "invalid"))
        }
        Err(e) => Err(e),
    }
}

/// A document in another currency without a rate takes the Central Bank's for its date of supply; returns
/// where its rate came from (docs/FX-RATES.md). A credit note keeps its invoice's rate, given by the caller.
pub(crate) async fn vat_rate(
    st: &AppState,
    ctx: &CompanyCtx,
    input: &mut InvoiceInput,
) -> AppResult<Option<crate::fx::Source>> {
    if input.credit() {
        return Ok(None);
    }
    let date = input
        .debit_note
        .as_ref()
        .and_then(|n| n.event_date.clone())
        .or_else(|| input.supply_date.clone())
        .unwrap_or_else(|| input.issue_date.clone());
    crate::fx::vat_rate(st, ctx, &input.currency, &date, &mut input.exchange_rate).await
}

/// Validates and stores a new draft (used by the API and the AI agent). `member`: a member entered its lines, so the
/// dimensions required on sales are needed (`line_accounts`); a draft the app makes for them takes the defaults.
pub async fn insert_draft(
    st: &AppState,
    ctx: &CompanyCtx,
    input: InvoiceInput,
    member: bool,
    creation: Option<&str>,
) -> AppResult<(Stored, Customer)> {
    let (draft, customer, tx) = insert_draft_tx(st, ctx, input, member, creation).await?;
    tx.commit().await?;
    draft_inserted(st, ctx, &draft).await;
    Ok((draft, customer))
}

/// Leave the transaction open so a bank line and its draft can be saved together.
pub(crate) async fn insert_draft_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    mut input: InvoiceInput,
    member: bool,
    creation: Option<&str>,
) -> AppResult<(Stored, Customer, crate::db::Tx)> {
    ctx.require(Role::Accountant)?;
    normalize(&mut input);
    need_purchases(ctx, &input.kind, true)?;
    need_assets(ctx, &input)?;
    linked_original(st, ctx, &mut input, false).await?;
    let fx_source = vat_rate(st, ctx, &mut input).await?;
    validate(&input)?;
    let customer = customers::of_document(&st.db, ctx, input.customer_id.unwrap()).await?;
    line_accounts(st, ctx, &mut input, &customer, member).await?;
    let id = Uuid::now_v7();
    let doc = InvoiceDoc { input, created_by: Some(ctx.auth.user_id), fx_source, ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    let r = sqlx::query(
        "INSERT INTO invoices (id, company_id, kind, status, data, plugin_creation) VALUES ($1, $2, $3, 'draft', $4, $5) RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&doc.input.kind)
    .bind(seal_doc(&ctx.dek, "invoices", id, &doc))
    .bind(creation)
    .fetch_one(&mut *tx)
    .await?;
    crate::review::consider_in(&mut tx, ctx, "invoice", id, None).await?;
    let s = Stored {
        id,
        kind: doc.input.kind.clone(),
        status: "draft".into(),
        number: None,
        doc,
        imported: None,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    };
    Ok((s, customer, tx))
}

pub(crate) async fn draft_inserted(st: &AppState, ctx: &CompanyCtx, draft: &Stored) {
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": draft.id, "kind": draft.kind })).await;
    if draft.kind != "self_billed" {
        crate::rules::emit(st, ctx.id, "invoice", draft.id, "created", &[], &[]).await;
    }
}

/// A draft's new fields and the `updated_at` the editor read them at (optional).
#[derive(Deserialize)]
pub struct DraftEdit {
    #[serde(flatten)]
    pub input: InvoiceInput,
    #[serde(default)]
    pub updated_at: Option<String>,
}

pub async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(edit): Input<DraftEdit>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let (mut input, version) = (edit.input, v::version(&edit.updated_at)?);
    normalize(&mut input);
    need_purchases(&ctx, &input.kind, true)?;
    linked_original(&st, &ctx, &mut input, false).await?;
    let fx_source = vat_rate(&st, &ctx, &mut input).await?;
    validate(&input)?;
    let mut s = load_any(&st, &ctx, id, true).await?;
    if s.issued() {
        return Err(AppError::conflict("conflict", "Issued documents cannot be edited; issue a credit note instead"));
    }
    need_assets(&ctx, &input)?;
    let changed = sales_fields(&st, &ctx, Some(id), &mut input).await?;
    // A self-billed invoice and a self-billed credit note share their kind: neither turns into the other.
    if input.kind != s.kind || input.credit() != s.doc.input.credit() {
        return Err(AppError::field("kind", "invalid"));
    }
    let customer = customers::of_document(&st.db, &ctx, input.customer_id.unwrap()).await?;
    line_accounts(&st, &ctx, &mut input, &customer, true).await?;
    let moved = s.doc.input.customer_id != input.customer_id;
    s.doc.input = input;
    s.doc.fx_source = fx_source;
    s.doc.rate_unchecked = false;
    // Saved against the version the editor read: another member's save since is not overwritten (409).
    s.updated_at = version.unwrap_or(s.updated_at);
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, &ctx, &mut [&mut s]).await?;
    if moved {
        crate::contracts::unlink_others(&mut tx, &ctx, id, s.doc.input.customer_id).await?;
    }
    tx.commit().await?;
    touch_portals(&st, &ctx, &[&mut s]).await;
    ctx.audit(&st.db, "invoice.draft_updated", json!({ "invoice_id": id })).await;
    if s.kind != "self_billed" {
        crate::rules::emit(&st, ctx.id, "invoice", id, "updated", &changed, &[]).await;
    }
    Ok(Json(s.to_json(Some(&customer))))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    let read = v::version(&shown.updated_at)?;
    if read.is_some() && read != Some(load_any(&st, &ctx, id, true).await?.updated_at) {
        return Err(changed());
    }
    remove_shown(&st, &ctx, id, shown.updated_at).await
}

/// Moves a draft to the trash; `shown`: the version a person confirmed, `409` if it is another one by now.
pub(crate) async fn remove_shown(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    shown: Option<String>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let draft = load_any(st, ctx, id, true).await?;
    if draft.issued() {
        return Err(AppError::conflict("conflict", "Only drafts can be deleted"));
    }
    charge::ensure_not_charge(st, ctx, &draft).await?;
    crate::trash::move_shown(st, ctx, "invoice", id, shown).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What issuing may carry (the body is optional).
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct IssueIn {
    /// Revision displayed when asking the user to confirm.
    pub updated_at: Option<String>,
    /// An owner's or admin's reason to issue past the customer's credit limit or hold.
    pub credit_override_reason: Option<String>,
}

/// Issues a draft, or submits it for approval when the company's rules say so (`202`, the draft with its `approval`;
/// no number is used until it is approved: docs/PURCHASING.md "Approvals").
pub async fn issue(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    crate::validate::InputOr(req): crate::validate::InputOr<IssueIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let invoice = Box::pin(issue_or_submit(&st, &ctx, id, req)).await?;
    let mut out = issued_json(&st, &ctx, &invoice, None).await?;
    if !invoice.issued() {
        out["approval"] = crate::approvals::state_of(&st, &ctx, "invoice", id).await?;
        return Ok((StatusCode::ACCEPTED, Json(out)));
    }
    Ok((StatusCode::OK, Json(out)))
}

/// The approval threshold and the final write both use the same draft.
pub(crate) async fn issue_or_submit(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: IssueIn) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let mut draft = load_any(st, ctx, id, true).await?;
    if v::version(&req.updated_at)?.is_some_and(|version| version != draft.updated_at) {
        return Err(changed());
    }
    // The rules look at the amount issuing comes to, whatever the draft was saved with.
    let mut seen = None;
    if !draft.issued() && draft.kind != "self_billed" {
        reprice(st, ctx, &mut draft, false).await?;
        credits::preview(st, ctx, &mut draft).await?;
        crate::orders::preview(st, ctx, &mut draft).await?;
        seen = Some(draft.doc.totals().tax_inclusive_aed);
    }
    let reason = req.credit_override_reason.as_deref();
    if crate::approvals::gate_invoice(st, ctx, &draft, reason).await? {
        return Ok(draft);
    }
    Box::pin(issue_loaded(st, ctx, draft, None, reason, None, seen, None)).await
}

/// A draft's figures as issuing makes them, and the issued invoice it corrects: nothing frozen in it counts, a percentage
/// is of the work before retention (or of what the original took it of), and the result is checked as on entry.
async fn reprice(st: &AppState, ctx: &CompanyCtx, s: &mut Stored, issuing: bool) -> AppResult<Option<Stored>> {
    s.doc.credited_vat = None;
    if s.doc.input.currency != "AED" && s.doc.input.exchange_rate.is_none() {
        return Err(AppError::field("exchange_rate", "required")); // a draft made on a day without a rate
    }
    credits::unsettle(&mut s.doc.input);
    s.doc.input.discount_before_retention();
    if s.doc.input.credit() {
        credits::resolve_number(st, ctx, &mut s.doc.input).await?;
    }
    let original = linked_original(st, ctx, &mut s.doc.input, issuing).await?;
    if s.doc.input.adjustments.iter().any(|a| a.before_retention) {
        validate(&s.doc.input)?;
    }
    Ok(original)
}

/// Freezes a draft into a legal document: PINT AE checks, gapless number, UUID, snapshots.
/// Used by the API and by automation (recurring invoices).
pub async fn issue_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    issue_in_series(st, ctx, id, None).await
}

/// Excise Decree-Law Art. 10: stock and Excise follow physical release, which can precede
/// both delivery to the buyer and invoicing. Credit notes take goods back on their own date.
/// Issued invoices without a recorded release keep the old issue-day stock entry.
pub(crate) fn stock_day(s: &Stored) -> &str {
    let i = &s.doc.input;
    if s.kind == "invoice" && i.debit_note.is_none() {
        if let Some(day) = &i.stock_release_date {
            return day;
        }
        if !s.issued() {
            return i
                .delivery
                .as_ref()
                .and_then(|d| d.date.as_deref())
                .or(i.supply_date.as_deref())
                .unwrap_or(&i.issue_date);
        }
    }
    &i.issue_date
}

/// Preview the posting dates when checking drafts at close. Nothing is saved.
pub(crate) fn draft_dates(mut s: Stored) -> Vec<Date> {
    if s.kind == "credit_note" {
        s.doc.input.supply_date = None;
    }
    s.doc.deemed = s.doc.input.deemed();
    s.doc.prepare_postings();
    posting_dates(&s)
}

/// All dates a document reaches, shared by issuing and restoring issued invoices.
pub(crate) fn posting_dates(s: &Stored) -> Vec<Date> {
    [crate::ledger::Basis::Accrual, crate::ledger::Basis::Cash]
        .into_iter()
        .flat_map(|b| crate::ledger::invoice_postings(s, b))
        .map(|p| p.date)
        .chain(crate::filings::tax_date(s))
        // An issued document carries a frozen dispatch. On issue, resolve_invoice
        // checks the actual movement once it knows which items are stock-tracked.
        .chain(s.doc.input.stock_release_date.as_deref().filter(|_| s.issued()).and_then(v::parse_date))
        .collect()
}

/// [`issue_one`] with a number the caller assigned from a series of its own (a point-of-sale register's,
/// docs/POS.md) instead of the profile's invoice series; the unique index still refuses a number used twice.
/// Credit notes always use the credit note series.
pub async fn issue_in_series(st: &AppState, ctx: &CompanyCtx, id: Uuid, number: Option<&str>) -> AppResult<Stored> {
    issue_with(st, ctx, id, number, None, None).await
}

/// [`issue_in_series`], past the customer's credit limit or hold with an owner's or admin's `credit_override_reason`;
/// `approved`: the draft's `updated_at` an approval was given for, the only version it issues (an edit committed after
/// the approver's check is refused, never issued: the issue below writes only the draft as loaded).
pub async fn issue_with(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    number: Option<&str>,
    credit_override_reason: Option<&str>,
    approved: Option<&str>,
) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let draft = load_any(st, ctx, id, true).await?;
    if approved.is_some_and(|v| v != rfc3339(draft.updated_at)) {
        return Err(changed());
    }
    Box::pin(issue_loaded(st, ctx, draft, number, credit_override_reason, None, None, None)).await
}

/// Refuses a draft that lacks what issuing asks for, before it waits for an approval: who can correct it is told, not the
/// approver. The customer's credit is the approver's to look at; nothing is written.
pub(crate) async fn check_ready(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let draft = load_any(st, ctx, id, true).await?;
    let (_, tx, _) = ready(st, ctx, draft, None, None, None, None, true).await?;
    tx.rollback().await?;
    Ok(())
}

/// Whether `s` is a sale billed after the VAT return of its date of supply was filed; it is then left as `late_supply` saves
/// it: stating that day, which no longer decides its period (`InvoiceDoc::supply_dropped`), as a copy of an invoice of an
/// earlier return does. Not one whose own days are closed too.
async fn billed_late(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<bool> {
    let i = &s.doc.input;
    let Some(day) = i.supply_date.as_deref().and_then(v::parse_date) else { return Ok(false) };
    if s.kind != "invoice"
        || i.debit_note.is_some()
        || i.deemed()
        || day.to_string() >= i.issue_date
        || !crate::filings::is_filed(&st.db, ctx.id, Some(day)).await?
    {
        return Ok(false);
    }
    ensure_same_filer(st, ctx, day, &i.issue_date).await?;
    s.doc.supply_dropped = s.doc.input.supply_date.take();
    s.doc.input.set_flag(pint_ae::FLAG_SUMMARY, false); // a summary invoice states its date of supply
    s.doc.prepare_postings();
    Ok(crate::filings::ensure_unlocked_all(&st.db, ctx.id, posting_dates(s)).await.is_ok())
}

/// A group's return and a member's own return cannot correct one another (Decree-Law Art. 14(4)).
async fn ensure_same_filer(st: &AppState, ctx: &CompanyCtx, supply: Date, issue: &str) -> AppResult<()> {
    let issue = v::parse_date(issue).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    let membership = crate::vat_group::Membership::load(st, ctx).await?;
    if !membership.same_filer(supply, issue) {
        return Err(AppError::conflict(
            "other_filer",
            "Another taxable person filed the VAT return of the date of supply. Make a voluntary disclosure of that return.",
        ));
    }
    Ok(())
}

/// `POST …/late-supply`: the draft states its date of supply, of a filed VAT return, and counts in the return of its own
/// date (Cabinet Decision 74/2023 Art. 10(1): an error of AED 10,000 or less is corrected in the return of the period
/// it is found in; the return's check `late_supplies` adds up a filed return's).
async fn late_supply(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    crate::validate::InputOr(req): crate::validate::InputOr<IssueIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut draft = load_any(&st, &ctx, id, true).await?;
    v::check_seen(v::version(&req.updated_at)?, draft.updated_at)?;
    if draft.issued() {
        return Err(AppError::conflict("conflict", "Already issued"));
    }
    if !billed_late(&st, &ctx, &mut draft).await? {
        return Err(AppError::field("supply_date", "invalid"));
    }
    let details = json!({ "invoice_id": id, "supply_date": draft.doc.supply_dropped });
    save_with(&st, &ctx, &mut [&mut draft], "invoice.late_supply", details).await?;
    Ok(Json(draft.to_json(None)))
}

/// Everything issuing checks and freezes in a draft, up to its number, in the transaction that is to issue it; with the
/// purchase a self-billed note corrects. `only_check`: nothing is issued ([`check_ready`]).
#[allow(clippy::too_many_arguments)]
async fn ready(
    st: &AppState,
    ctx: &CompanyCtx,
    mut s: Stored,
    credit_override_reason: Option<&str>,
    approval: Option<&crate::approvals::Request>,
    seen: Option<Decimal>,
    within: Option<crate::db::Tx>,
    only_check: bool,
) -> AppResult<(Stored, crate::db::Tx, Option<crate::expenses::StoredExpense>)> {
    let id = s.id;
    if s.issued() {
        return Err(AppError::conflict("conflict", "Already issued"));
    }
    if approval.as_ref().is_some_and(|a| a.record_id != id || a.doc.version != rfc3339(s.updated_at)) {
        return Err(changed());
    }
    if s.doc.input.flag(pint_ae::FLAG_SUMMARY) || s.doc.input.debit_note.is_some() {
        validate(&s.doc.input)?; // also drafts saved before the date checks
    }
    s.doc.rate_unchecked = false;
    need_assets(ctx, &s.doc.input)?;
    let mut seller = ctx.profile(&st.db).await?;
    let mut customer = customers::of_document(
        &st.db,
        ctx,
        s.doc.input.customer_id.ok_or_else(|| AppError::field("customer_id", "required"))?,
    )
    .await?;
    // A sale at the till comes with its payments: the till asked the hold before it took them (`pos::sell`), and what a
    // card terminal took or gave back meanwhile is documented.
    if s.doc.payments.is_empty() {
        crate::sanctions::hold_customer(st, ctx, customer.id).await?;
    }
    let principal = load_principal(st, ctx, s.doc.input.principal_id).await?;
    payment_fields(&mut s.doc.input); // a draft saved before the deemed-supply rules or the UAE payment means list
    // The accounts and dimensions it posts to, as they stand now: the document keeps them (B115, B116).
    line_accounts(st, ctx, &mut s.doc.input, &customer, false).await?;
    if !s.doc.input.credit() && s.doc.input.due_date.is_none() && !s.doc.input.deemed() {
        let issue =
            v::parse_date(&s.doc.input.issue_date).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
        // The customer's payment terms, else the company's.
        let due = customer
            .data
            .payment_terms
            .map_or(issue + Duration::days(seller.payment_terms_days.into()), |t| t.due(issue));
        s.doc.input.due_date = Some(due.to_string());
    }
    // A credit note settles its invoice on issue: at another exchange rate that would leave AED behind in
    // receivables, so it must use the invoice's rate (refused before anything is issued).
    // It is also an e-invoice exactly when that invoice was, whatever the customer is now (documents brought
    // over at cut-over never recorded it).
    // A debit note, the same way, is an e-invoice exactly when its invoice was.
    // Only a credit note corrects an invoice: the credit-note reference on an ordinary invoice is ignored.
    // A self-billed credit note corrects a self-billed invoice of the same supplier, and books against its purchase.
    let credit = s.doc.input.credit();
    let self_billed = s.kind == "self_billed";
    let linked = reprice(st, ctx, &mut s, true).await?;
    let original = linked.as_ref().map(|o| o.id);
    let mut inherited_b2c = None;
    let mut inherited_deemed = None;
    let mut inherited_exclusion = None;
    let mut corrected = None;
    let mut bill = None;
    if let Some(o) = linked {
        // Checked first: a draft moved to another buyer must not keep the status of someone else's invoice, and a
        // restored invoice detached from its buyer is matched by its frozen buyer (`same_customer`).
        if !o.doc.same_customer(&s.doc) {
            let field = if credit { "credit_note.original_invoice_id" } else { "debit_note.original_invoice_id" };
            return Err(AppError::field(field, "invalid"));
        }
        if let Some(day) = s.doc.input.debit_note.as_ref().and_then(|n| n.event_date.as_deref())
            && day < o.doc.input.issue_date.as_str()
        {
            return Err(AppError::field("debit_note.event_date", "out_of_range"));
        }
        // A sale our customer self-bills: while its agreement covers them, the customer issues the notes correcting it
        // too (Executive Regulation Art. 59(9), 60(4)-(5): one we issued would be no tax invoice or tax credit note).
        if o.doc.raised_by_buyer.is_some()
            && customer.data.self_billed_by.as_ref().is_some_and(|a| a.covers(&s.doc.input.issue_date, credit))
        {
            return Err(AppError::conflict(
                "self_billed_by_buyer",
                "Under your self-billing agreement this customer issues the notes for this sale: book the one it sends",
            ));
        }
        if let Some(e) = o.doc.expense_id.filter(|_| self_billed) {
            bill = crate::expenses::load_one(st, ctx, e).await.ok(); // gone to the trash: nothing to apply to
        }
        inherited_b2c = (o.issued() && o.imported.is_none()).then_some(o.doc.b2c);
        inherited_deemed = Some(o.doc.deemed);
        if credit {
            ensure_creditable(&o, &s.doc.input)?;
        }
        // A note is excluded from e-invoicing as its invoice was, and an e-invoice when that one was sent voluntarily.
        inherited_exclusion = match o.doc.excluded() {
            Some(reason) => Some(Some(reason.to_string())),
            None => o.doc.einvoice_voluntary.then_some(None),
        };
        // A credit note of a tax invoice for an advance gives the advance back (2400), whatever its draft said,
        // and like the advance moves no goods and deducts nothing (as `normalize` clears a deposit's lines).
        if credit {
            s.doc.input.deposit = o.doc.input.deposit;
            for l in s.doc.input.lines.iter_mut().filter(|_| o.doc.input.deposit) {
                (l.order_line, l.deposit_id, l.item_id) = (None, None, None);
            }
            // Checked again as what it now is: a deduction line saved on the draft is no longer one.
            validate(&s.doc.input)?;
        }
        corrected = Some(o);
    }
    // A credit note drafted with a date of supply counts in the period it is issued all the same (as `normalize`).
    if credit {
        s.doc.input.supply_date = None;
    }
    // Booked as its VAT only (a deemed supply), set before the dates it posts on are checked. A note books as the
    // invoice it corrects was booked: one issued before this rule keeps its sale and receivable, so does its note.
    s.doc.deemed = inherited_deemed.unwrap_or_else(|| s.doc.input.deemed());
    s.doc.prepare_postings();
    s.doc.export_evidence_required = true;
    // Documents cannot be issued into a VAT period that is already filed: neither their tax point nor any date
    // their revenue is recognised on (a service period reaching back into it).
    let mut dates = posting_dates(&s);
    if let Some(day) = s.doc.retaxed_on.as_deref().and_then(v::parse_date).filter(|_| s.doc.input.debit_note.is_some())
    {
        // Its tax is in the return of that day; it posts on its own.
        crate::filings::ensure_vat_unfiled(&st.db, ctx.id, day).await?;
        dates = v::parse_date(&s.doc.input.issue_date).into_iter().collect();
    }
    if let Err(refused) = crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates).await {
        return Err(if billed_late(st, ctx, &mut s).await? {
            AppError::conflict(
                "supply_filed",
                "The VAT return of the date of supply is filed. Its VAT can be declared in the open return, the invoice \
                 stating that day (POST /invoices/{id}/late-supply), when that return's errors come to AED 10,000 of tax \
                 or less; above that the law asks for a voluntary disclosure of it",
            )
        } else {
            refused
        });
    }
    // The issue date or the registration can change while the marked invoice is a draft.
    if s.doc.input.supply_date.is_some() {
        s.doc.supply_dropped = None;
    }
    if let Some(day) = s.late_supply_date() {
        ensure_same_filer(st, ctx, day, &s.doc.input.issue_date).await?;
    }
    // A registered VAT group (docs/TAX-FILING.md "VAT groups"): a member's documents carry the group TRN, and a supply
    // to another member is disregarded (Decree-Law Art. 14(4)): out of scope. A note follows the invoice it corrects.
    let g = crate::vat_group::load(st, ctx).await?;
    if let Some(g) = &g {
        let on = supplied_on(&s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
        if g.member(ctx.id).is_some_and(|m| m.covers(on)) {
            seller.trn = Some(g.trn.clone());
        }
    }
    // A copy of an invoice to the same buyer, of the same day, is what that sale was: the buyer's card may name the group
    // it joined since.
    let replaced = match s.doc.replaces.filter(|_| corrected.is_none()) {
        Some(id) => load(st, ctx, id).await.ok().filter(|o| {
            o.doc.input.customer_id == s.doc.input.customer_id
                && crate::vat_group::sale_day(o) == crate::vat_group::sale_day(&s)
        }),
        None => None,
    };
    let as_sold = corrected.as_ref().or(replaced.as_ref());
    s.doc.intra_group = group_sale(g.as_ref(), &seller, ctx.id, &s, as_sold, &mut customer)?;
    if s.doc.intra_group {
        if self_billed || s.doc.input.agent() || s.doc.input.margin() || s.doc.deemed {
            return Err(AppError::field("customer_id", "invalid"));
        }
        // Freeze category percentages before the VAT group collapses their bases into O.
        let amounts = s.doc.totals().adjustments;
        for l in &mut s.doc.input.lines {
            l.tax_category = "O".into();
            l.would_be_taxable = false;
            l.exemption_code = None;
        }
        for (a, t) in s.doc.input.adjustments.iter_mut().zip(amounts) {
            (a.amount, a.percent) = (Some(t.amount), None);
            a.tax_category = "O".into();
            a.exemption_code = None;
        }
    }
    if !self_billed {
        if !s.doc.intra_group {
            sale_registration(st, ctx, &s.doc.input).await?;
        }
        // A supply of the registration is taxed whenever it is invoiced, also once the profile says it ended; a note as
        // the invoice it corrects was.
        let on = crate::filings::tax_date(&s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
        let original = corrected.as_ref().and_then(|o| o.doc.seller.as_ref()).is_some_and(|p| p.vat_registered);
        seller.vat_registered |= original || crate::filings::purchase_registration(st, ctx).await?(on);
    }
    s.doc.type_code = Some(pint_ae::type_code(&s.doc.input).into());
    s.doc.b2c = inherited_b2c.unwrap_or_else(|| pint_ae::consumer(&s.doc.input, &customer.data));
    let payee = pay_into_virtual_account(st, ctx, &s, &mut seller).await?;
    s.doc.seller = Some(Box::new(seller));
    // Pin the company row before reading the phase. A concurrent change to retail-only
    // must either be seen here or see this business sale when checking eligibility.
    let mut tx = match within {
        Some(tx) => tx,
        None => ctx.begin(&st.db).await?,
    };
    // Excluded from e-invoicing or not, its deadlines (docs/E-INVOICING.md "Deadlines").
    crate::mandate::on_issue(st, ctx, &mut s, &customer.data, inherited_exclusion.clone()).await?;
    // An e-invoice's issue date (IBT-002) is the day it is issued: an earlier date of supply goes in `supply_date`
    // (IBT-007, MoF e-invoicing guidelines §12.2(23)), so the e-invoice says when it was issued and how late (MD 243/2025
    // Art. 6(4)-(5)). From the company's mandatory go-live, when deadlines are penalised (Cabinet Decision 173/2026); a
    // voluntary adopter is not held to it before then. Another date needs its reason (an invoice issued on paper during
    // an outage); a sale made at a till without the network was issued when it was made (`issued_at`, below).
    if s.doc.einvoice_due.is_some()
        && !s.doc.offline
        && s.doc.input.issue_date_reason.is_none()
        && s.doc.input.issue_date != today().to_string()
    {
        let mandatory = crate::mandate::scope(st, ctx).await?.1.mandatory_from;
        if v::parse_date(&s.doc.input.issue_date).zip(mandatory).is_some_and(|(d, m)| d >= m) {
            return Err(AppError::field("issue_date", "must_be_today"));
        }
    }
    // A note is reported where its sale was (Executive Regulation Art. 72). An invoice brought over from another app
    // may not say where that was: the note's own emirate stands.
    if !self_billed
        && let Some(original) = corrected.as_ref().filter(|o| o.imported.is_none() || o.doc.input.emirate.is_some())
    {
        let company = s.doc.seller.as_ref().and_then(|p| p.address.emirate.as_deref());
        if s.doc.input.emirate.is_none() {
            s.doc.input.emirate = Some(crate::filings::reporting_emirate(original, company, false).to_owned());
        }
        if credit_location(&s, company) != credit_location(original, company) {
            let field = if credit { "credit_note.original_invoice_id" } else { "debit_note.original_invoice_id" };
            return Err(AppError::field(field, "credit_location"));
        }
    }
    if credit && !self_billed {
        // The customer issues the credit notes of the sales it raised while its agreement covers them (as above).
        let buyer_issues =
            customer.data.self_billed_by.as_ref().is_some_and(|a| a.covers(&s.doc.input.issue_date, true));
        let (b2c, deemed) = (inherited_b2c, inherited_deemed);
        let refs = credit_references(st, ctx, &s, b2c, deemed, &inherited_exclusion, buyer_issues).await?;
        if let Some(c) = s.doc.input.credit_note.as_mut() {
            c.references = refs;
        }
    }
    s.doc.customer = Some(customer);
    s.doc.principal = principal;
    // A supply by or to someone established in a designated zone is a free-zone transaction of the e-invoice (BTAE-02
    // flag 1, with its beneficiary BTAE-01: MoF e-invoicing guidelines §10.4 scenario 1).
    let zoned = |p: Option<&Option<String>>| p.is_some_and(Option::is_some);
    if !self_billed
        && !s.doc.b2c
        && (zoned(s.doc.seller.as_ref().map(|p| &p.designated_zone))
            || zoned(s.doc.customer.as_ref().map(|c| &c.data.designated_zone)))
    {
        s.doc.input.set_flag(pint_ae::FLAG_FREE_ZONE, true);
    }
    if s.kind != "self_billed" {
        crate::custom_fields::freeze(st, ctx, &mut s.doc).await?;
    }
    // The contract it bills under, typed on it or linked to it in the CRM (B106: IBT-012, BTAE-05).
    if s.kind == "invoice" && s.doc.input.contract.is_none() {
        let (customer, currency) = (s.doc.input.customer_id, &s.doc.input.currency);
        s.doc.input.contract = crate::contracts::for_invoice(st, ctx, s.id, customer, currency).await?;
    }
    s.doc.supplier_bank = supplier_bank(st, ctx, &s).await?;
    crate::vat_records::tax_free_check(st, ctx, &s).await?;
    rc_refused(st, ctx, &s).await?;
    s.doc.moves_goods = Some(goods_move(&s.kind, &s.doc.input));
    // One transaction: the stamp check holds until the invoice is issued, and the counter update and the
    // status change commit together, so numbering has no gaps.
    crate::virtual_accounts::hold_payee(&mut tx, ctx, payee).await?;
    crate::projects::check_sources(&mut tx, ctx, id).await?;
    // Price and reserve each linked purchase under its row lock until issue commits (Executive Regulation Art. 29(5)).
    crate::vat_records::margin_prices(&mut tx, ctx, &mut s).await?;
    // No supply before 1 January 2018 bears UAE VAT (Federal Decree-Law 8/2017 Art. 85): most likely a mistyped year.
    let t = s.doc.totals();
    if !(t.tax_total + t.margin_vat).is_zero()
        && crate::filings::tax_date(&s).is_some_and(|d| d < time::macros::date!(2018 - 01 - 01))
    {
        let field = if s.doc.input.supply_date.is_some() { "supply_date" } else { "issue_date" };
        return Err(AppError::field(field, "before_vat"));
    }
    // What only an e-invoice needs is asked from the company's own go-live on; a note of one handed over is one too.
    let handed_over = corrected.as_ref().is_some_and(|o| o.doc.einvoice.handed_over());
    let live = match crate::filings::tax_date(&s).filter(|_| !handed_over) {
        Some(on) => on >= crate::filings::einvoicing_golive(st, ctx, on, on).await?,
        None => true,
    };
    if live {
        crate::items::take_hs_codes(st, ctx, &mut s.doc.input.lines).await?;
    }
    pint_ae::check_issue(&s.doc, live)?;
    s.doc.before_einvoicing = !live && pint_ae::check(&s.doc).is_err();
    // A sale on credit (not a note that lowers what is owed, an advance asked for first or a deemed supply) within the
    // customer's credit limit (docs/STATEMENTS.md "Credit control"): its row is locked until this commits. What it
    // leaves owing counts: a sale paid as it is issued (at the till) takes no credit, even from a customer on hold.
    let t = s.doc.totals();
    let unpaid = round2(t.due * s.doc.fx());
    if s.kind == "invoice" && !credit && !s.doc.deemed && !s.doc.input.deposit && unpaid > Decimal::ZERO && !only_check
    {
        let customer = s.doc.input.customer_id.unwrap_or_default();
        let order = s.doc.input.sales_order_id.map(|o| (o, t.tax_inclusive_aed));
        s.doc.credit_check =
            crate::statements::credit_check(st, ctx, &mut tx, customer, unpaid, order, credit_override_reason).await?;
    }
    // A fixed asset it sells leaves the register with it (or comes back with a credit note).
    if s.doc.input.lines.iter().any(|l| l.asset_id.is_some()) {
        crate::ledger::sell_assets(st, ctx, &mut tx, &s, original).await?;
    }
    // Ordered quantities and advances it bills: within what is delivered and not yet deducted (orders lock).
    crate::orders::check_invoice(st, ctx, &mut tx, &mut s).await?;
    // Retention it releases: within what is held (those invoices locked); where its retention waits (B151).
    credits::check(&mut tx, ctx, &mut s).await?;
    crate::retention::check_invoice(st, ctx, &mut tx, &mut s).await?;
    // A note issued meanwhile can leave this one a fils more VAT: never more than the approval rules looked at.
    let amount = s.doc.totals().tax_inclusive_aed;
    if let Some(a) = &approval {
        if amount > a.doc.amount_aed {
            return Err(AppError::conflict(
                "amount_changed",
                format!("It now comes to AED {amount}, more than was submitted: submit it for approval again"),
            ));
        }
    } else if seen.is_some_and(|x| amount > x)
        && crate::approvals::needed(st, ctx, if credit { "credit_note" } else { "invoice" }, amount).await?
    {
        return Err(changed());
    }
    // The tax invoices of the advances it deducts, which its e-invoice references (MoF guidelines App. 5 §17.1).
    s.doc.advances.clear();
    if s.kind == "invoice" {
        let mut deposits: Vec<Uuid> = s.doc.input.lines.iter().filter_map(|l| l.deposit_id).collect();
        deposits.dedup();
        for d in deposits {
            if s.doc.advances.iter().any(|a| a.invoice_id == Some(d)) {
                continue;
            }
            let dep = fetch(st, ctx, d, false).await?;
            let number = dep.number.clone().unwrap_or_default();
            s.doc.advances.push(InvoiceRef { invoice_id: Some(d), number, issue_date: dep.doc.input.issue_date });
        }
    }
    // What was paid when it was issued (a sale paid at the till): its e-invoice's Paid amount (IBT-113). Credit applied
    // from a credit note is no payment, and a payment after issue never changes the issued document.
    let paid: Decimal = s
        .doc
        .payments
        .iter()
        .filter(|p| p.applied_with.is_none() && p.date.as_str() <= s.doc.input.issue_date.as_str())
        .map(|p| p.amount)
        .sum();
    let total = s.doc.totals().tax_inclusive;
    s.doc.settles_on_issue = credit && !self_billed;
    s.doc.prepaid = (s.kind == "invoice" && paid > Decimal::ZERO).then(|| round2(paid.min(total)));
    // The files its e-invoice embeds, frozen as they are now (IBG-24).
    s.doc.embedded = embed(st, ctx, &s.doc.input).await?;
    // Stock leaves the chosen location, else the issuer's default one (a POS register passes its own).
    if s.doc.input.lines.iter().any(|l| l.item_id.is_some()) {
        s.doc.input.location_id = Some(crate::inventory::location_for(st, ctx, s.doc.input.location_id).await?);
        // The same goods billed again on a copy: they came back, if at all, with the credit note, so they are there from
        // its day on.
        let paper = crate::lots::on_paper(st, ctx, &mut tx, &mut s).await?;
        if let Some((note, sent)) = &paper {
            s.doc.dispatched_by = Some(*sent);
            s.doc.input.stock_release_date =
                Some(s.doc.input.issue_date.clone().max(note.doc.input.issue_date.clone()));
        }
        // Excise goods: not into a filed excise period, and not on the market without their tax stamps.
        let ids: Vec<Uuid> = s.doc.input.lines.iter().filter_map(|l| l.item_id).collect();
        if let Some(d) = v::parse_date(stock_day(&s)) {
            crate::excise::ensure_open(st, ctx, d, &ids).await?;
        }
        // Which batches and serials leave (or come back), and what a kit issues: frozen on the document.
        crate::lots::resolve_invoice(st, ctx, &mut tx, &mut s).await?;
        match paper {
            // Neither the note nor the copy moves them, while the note's day is open.
            Some((mut note, sent)) if crate::items::may_change(st, ctx, stock_day(&note), &ids).await? => {
                (note.doc.moves_goods, note.doc.dispatched_by) = (Some(false), Some(sent));
                save_in(&mut tx, ctx, &mut [&mut note]).await?;
                s.doc.moves_goods = Some(false);
                s.doc.input.stock_release_date = None;
            }
            _ => crate::excise::check_stamps(st, ctx, &mut tx, s.id, crate::excise::Pending::Invoice(&s)).await?,
        }
    } else {
        s.doc.input.stock_release_date = None;
    }
    // The establishment making the supply (Executive Regulation Art. 72(2)), frozen: its location's, else ours.
    if s.doc.input.emirate.is_none() && !self_billed {
        let located = match s.doc.input.location_id {
            Some(id) => crate::inventory::load_locations(st, ctx).await?.into_iter().find(|l| l.id == id),
            None => None,
        };
        let ours = s.doc.seller.as_ref().and_then(|p| p.address.emirate.clone());
        s.doc.input.emirate = located.and_then(|l| l.data.emirate).or(ours);
    }
    Ok((s, tx, bill))
}

/// Issue the version the caller checked. The conditional update rejects an intervening edit. `seen`: the AED total the
/// approval rules let through (an `approval` keeps its own). `within`: the transaction that wrote the draft and what
/// changes with it, committed here ([`credit_whole`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn issue_loaded(
    st: &AppState,
    ctx: &CompanyCtx,
    s: Stored,
    number: Option<&str>,
    credit_override_reason: Option<&str>,
    approval: Option<&mut crate::approvals::Request>,
    seen: Option<Decimal>,
    within: Option<crate::db::Tx>,
) -> AppResult<Stored> {
    let id = s.id;
    let (mut s, mut tx, bill) =
        Box::pin(ready(st, ctx, s, credit_override_reason, approval.as_deref(), seen, within, false)).await?;
    let (credit, self_billed) = (s.doc.input.credit(), s.kind == "self_billed");
    let seller = s.doc.seller.as_ref().unwrap();
    let given = number.filter(|_| s.kind == "invoice").map(str::to_string);
    let (next_number, prefix) = match (s.kind.as_str(), credit) {
        ("invoice", _) => (
            "UPDATE companies SET invoice_seq = invoice_seq + 1 WHERE id = $1 RETURNING invoice_seq",
            seller.invoice_prefix.clone(),
        ),
        ("self_billed", false) => (
            "UPDATE companies SET self_billing_seq = self_billing_seq + 1 WHERE id = $1 RETURNING self_billing_seq",
            SELF_BILLING_PREFIX.to_string(),
        ),
        ("self_billed", true) => (
            "UPDATE companies SET self_billing_credit_seq = self_billing_credit_seq + 1 WHERE id = $1 \
             RETURNING self_billing_credit_seq",
            SELF_BILLING_CREDIT_PREFIX.to_string(),
        ),
        _ => (
            "UPDATE companies SET credit_note_seq = credit_note_seq + 1 WHERE id = $1 RETURNING credit_note_seq",
            seller.credit_note_prefix.clone(),
        ),
    };
    s.doc.uuid = Some(Uuid::new_v4());
    // A sale made at a till without the network keeps the moment it was made (`pos::sell`), its IssueTime.
    if !s.doc.offline || s.doc.issued_at.is_none() {
        s.doc.issued_at = Some(rfc3339(OffsetDateTime::now_utc()));
    }
    let number = match given {
        Some(n) => n,
        None => {
            if !self_billed && self_billing_series(&prefix) {
                return Err(AppError::conflict(
                    "conflict",
                    "This prefix is reserved for self-billing. Change it in company settings",
                ));
            }
            let seq: i64 = sqlx::query_scalar(next_number).bind(ctx.id).fetch_one(&mut *tx).await?;
            let mut candidate = format!("{prefix}{seq:05}");
            // An older import or backup may have left these fixed series behind an occupied number.
            // Repair it under the counter lock before booking the purchase or allocating a chain entry.
            if self_billed
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM invoices WHERE company_id = $1 AND number = $2)",
                )
                .bind(ctx.id)
                .bind(&candidate)
                .fetch_one(&mut *tx)
                .await?
            {
                let taken: Vec<String> =
                    sqlx::query_scalar("SELECT number FROM invoices WHERE company_id = $1 AND number LIKE $2")
                        .bind(ctx.id)
                        .bind(format!("{prefix}%"))
                        .fetch_all(&mut *tx)
                        .await?;
                crate::io::advance_sequences(&mut tx, ctx.id, seller, taken.iter().map(String::as_str)).await?;
                let seq: i64 = sqlx::query_scalar(next_number).bind(ctx.id).fetch_one(&mut *tx).await?;
                candidate = format!("{prefix}{seq:05}");
            }
            candidate
        }
    };
    let booked = match s.kind.as_str() {
        "self_billed" => Some(book_self_billed(st, ctx, &mut tx, &number, &s.doc, bill.as_ref()).await?),
        _ => None,
    };
    s.doc.expense_id = booked.as_ref().map(|e| e.id);
    let sealed = crate::chain::seal(&mut tx, ctx, "invoices", id, &s.doc).await?;
    // Only the draft as loaded is issued: an edit (or issue) committed meanwhile is never overwritten, and a
    // draft moved to the trash meanwhile (which keeps `updated_at`) is not issued out of sight of every list.
    let updated: Result<Option<OffsetDateTime>, _> = sqlx::query_scalar(
        "UPDATE invoices SET status = 'issued', number = $3, data = $4, einvoice_status = $6, einvoice_due = $7, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = 'draft' AND updated_at = $5 AND deleted_at IS NULL \
         RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(sealed)
    .bind(s.updated_at)
    .bind(&s.doc.einvoice.status)
    .bind(due_unsent(&s.doc))
    .fetch_optional(&mut *tx)
    .await;
    match updated {
        Ok(Some(t)) => s.updated_at = t,
        Ok(None) => return Err(changed()),
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            return Err(AppError::conflict("conflict", format!("Number {number} is already used; change the prefix")));
        }
        Err(e) => return Err(e.into()),
    }
    let issued = json!({ "invoice_id": id, "number": number, "expense_id": s.doc.expense_id });
    ctx.audit_tx(&mut tx, "invoice.issued", issued).await?;
    if let Some(request) = approval {
        request.finish(&mut tx, ctx, true).await?;
    }
    s.status = "issued".into();
    s.number = Some(number);
    if booked.is_none() {
        queue_issued(st, &mut tx, ctx, &s).await?;
    }
    // A credit note first settles what the customer still owes on the invoice it corrects, in the transaction that
    // issues it; whatever is left stays as credit to apply elsewhere or refund. (A self-billed one settled with its
    // purchase above.) A credit note for several invoices settles them in order, the original first, while credit is
    // left.
    let stale =
        if credit && !self_billed { Box::pin(settle_references(st, &mut tx, ctx, &mut s)).await? } else { Vec::new() };
    if credit && !self_billed {
        crate::projects::release_credited(&mut tx, ctx, Some(&credits::references(&s))).await?;
    }
    tx.commit().await?;
    crate::statements::audit_check(st, ctx, s.doc.credit_check.as_ref(), s.doc.input.customer_id, id).await;
    // For a self-billed purchase integrations hear of the expense it booked.
    if let Some(e) = &booked {
        crate::expenses::inserted(st, ctx, e).await;
    }
    for link in stale {
        crate::payments::switch_off(st, ctx, Some(link)).await;
    }
    crate::portal::touch(st, ctx, s.doc.input.customer_id).await;
    if credit {
        for of in credits::references(&s) {
            crate::sales::refresh_share(st, ctx, crate::sales::DocKind::Invoice, of).await;
        }
    }
    // Handed to the e-invoicing provider at once when the company chose so (docs/E-INVOICING.md "Transmission").
    Box::pin(crate::einvoices::on_issue(st, ctx, &mut s)).await;
    Ok(s)
}

/// Settles the invoices credit note `s` corrects with it, in the transaction that issues it (its row is written in
/// `tx`), which locked the invoices (`credits::check`). One it cannot settle (paid already, a closed period) is left; the
/// note stays as credit. Returns the Stripe links retired, to switch off once committed.
async fn settle_references(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &mut Stored,
) -> AppResult<Vec<String>> {
    let mut stale = Vec::new();
    for target in credits::references(s) {
        let auto = ApplyIn { invoice_id: Some(target), ..Default::default() };
        // Refused before it writes anything, so the transaction goes on; a database error ends it.
        match settle_credit(st, &mut *tx, ctx, s, auto, true).await {
            Ok((_, link)) => stale.extend(link),
            Err(e @ (AppError::Internal(_) | AppError::Api { code: "busy", .. })) => return Err(e),
            Err(e) => tracing::info!("credit note {} issued without settling invoice {target}: {e:?}", s.id),
        }
    }
    Ok(stale)
}

/// Credit notes of versions that settled the invoice after issuing, cut off in between: they settle it now, once
/// (`InvoiceDoc::settles_on_issue`). One whose credit was ever applied, or refunded, was not cut off: what became of
/// it is the member's decision. Never into a closed or filed period (`settle_credit`).
pub(crate) async fn settle_interrupted(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let docs = load_all(st, ctx).await?;
    let owed: HashMap<Uuid, Decimal> =
        docs.iter().filter(|s| s.issued() && s.kind == "invoice").map(|s| (s.id, s.doc.totals().due)).collect();
    let open = |id: &Uuid| owed.get(id).is_some_and(|due| *due > Decimal::ZERO);
    let mut done = 0;
    for s in docs {
        if !s.issued()
            || s.kind != "credit_note"
            || s.doc.settles_on_issue
            || s.imported.is_some()
            || !s.doc.payments.is_empty()
            || !credits::references(&s).iter().any(open)
        {
            continue;
        }
        // Issued here (a restored or imported note comes without its history, which could say why it is open).
        let issued: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND action = 'invoice.issued' \
             AND details->>'invoice_id' = $2)",
        )
        .bind(ctx.id)
        .bind(s.id.to_string())
        .fetch_one(&st.db)
        .await?;
        let before = crate::revisions::versions::<InvoiceDoc>(st, ctx, "invoices", s.id).await?;
        if !issued || before.iter().any(|(_, d)| !d.payments.is_empty()) {
            continue;
        }
        let settled: AppResult<bool> = async {
            let mut tx = ctx.begin(&st.db).await?;
            crate::orders::lock_invoices(
                &mut tx,
                ctx,
                &credits::references(&s).into_iter().chain([s.id]).collect::<Vec<_>>(),
            )
            .await?;
            let mut s = load_in(&mut tx, ctx, s.id).await?;
            if !s.doc.payments.is_empty() {
                return Ok(false);
            }
            let stale = Box::pin(settle_references(st, &mut tx, ctx, &mut s)).await?;
            tx.commit().await?;
            for link in stale {
                crate::payments::switch_off(st, ctx, Some(link)).await;
            }
            touch_portals(st, ctx, &[&mut s]).await;
            Ok(!s.doc.payments.is_empty())
        }
        .await;
        match settled {
            Ok(settled) => done += usize::from(settled),
            Err(e) => tracing::warn!("credit note {} not settled: {e:?}", s.id),
        }
    }
    Ok(done)
}

/// The account a self-billed invoice paid by credit transfer names (ibr-192-ae): the IBAN of the supplier's profile
/// (by TRN, else the only one of its name), on issue and again when a refused e-invoice is corrected; `None` for anything else.
pub(crate) async fn supplier_bank(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
) -> AppResult<Option<crate::company::Bank>> {
    if s.kind != "self_billed" || s.doc.input.credit() || s.doc.input.payment_means != "30" {
        return Ok(None);
    }
    let profiles = crate::suppliers::load_all(st, ctx).await?;
    let supplier = s.doc.customer.as_ref().map(|c| &c.data);
    Ok(supplier
        .and_then(|c| crate::suppliers::payee(&profiles, c.trn.as_deref(), &c.name))
        .filter(|p| p.data.iban.is_some())
        .map(|p| crate::company::Bank { iban: p.data.iban.clone(), swift: p.data.bic.clone(), ..Default::default() }))
}

/// The seller's details a document carries, taken from the company profile: a VAT group member's with the group's
/// TRN on the document's date of supply, as issuing sets them (Decree-Law Art. 14; `issue_with`).
pub(crate) async fn seller(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<crate::company::CompanyProfile> {
    let on = supplied_on(s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    seller_on(st, ctx, on).await
}

/// The company profile with the TRN its documents of `on` carry: its VAT group's while a member (`seller`).
pub(crate) async fn seller_on(st: &AppState, ctx: &CompanyCtx, on: Date) -> AppResult<crate::company::CompanyProfile> {
    let mut seller = ctx.profile(&st.db).await?;
    if let Some(g) = crate::vat_group::load(st, ctx).await?
        && g.member(ctx.id).is_some_and(|m| m.covers(on))
    {
        seller.trn = Some(g.trn);
    }
    Ok(seller)
}

/// The customer pays into its own virtual account when it has one (docs/VIRTUAL-ACCOUNTS.md): its IBAN is the bank
/// details of an invoice (not a credit note's or a self-billed invoice's) and the e-invoice's payee account (IBT-084),
/// on issue and when a refused e-invoice is corrected.
pub(crate) async fn pay_into_virtual_account(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    seller: &mut crate::company::CompanyProfile,
) -> AppResult<Option<Uuid>> {
    if s.doc.input.credit() || s.kind == "self_billed" {
        return Ok(None);
    }
    let (customer, own) = (s.doc.input.customer_id.unwrap_or_default(), seller.bank.as_ref());
    let Some((id, b)) = crate::virtual_accounts::payee(st, ctx, customer, &s.doc.input.currency, own).await? else {
        return Ok(None);
    };
    seller.bank = Some(b);
    Ok(Some(id))
}

/// The other invoices a credit note also credits (`CreditNoteRef::references`), checked as its original is: issued
/// invoices of the same buyer and currency at the same rate, booked and e-invoiced as the original was (a consumer's,
/// a deemed supply, an excluded transaction), none an advance or written off, nor a sale the customer raised while it
/// issues the credit notes (`buyer_issues`). Their numbers and dates are taken from the invoices. A note returning a
/// fixed asset or an advance corrects its one invoice only.
async fn credit_references(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    b2c: Option<bool>,
    deemed: Option<bool>,
    exclusion: &Option<Option<String>>,
    buyer_issues: bool,
) -> AppResult<Vec<InvoiceRef>> {
    let refs = s.doc.input.credit_note.as_ref().map(|c| c.references.clone()).unwrap_or_default();
    if !refs.is_empty() && s.doc.input.lines.iter().any(|l| l.asset_id.is_some() || l.deposit_id.is_some()) {
        return Err(AppError::field("credit_note.references", "invalid"));
    }
    let mut out = Vec::with_capacity(refs.len());
    for (i, r) in refs.iter().enumerate() {
        let invalid = || AppError::field(format!("credit_note.references.{i}.invoice_id"), "invalid");
        let o = match fetch(st, ctx, r.invoice_id.ok_or_else(invalid)?, false).await {
            Err(AppError::Api { code: "not_found", .. }) => return Err(invalid()),
            other => other?,
        };
        let excluded = match o.doc.excluded() {
            Some(reason) => Some(Some(reason.to_string())),
            None => o.doc.einvoice_voluntary.then_some(None),
        };
        if !o.issued()
            || o.kind != "invoice"
            || o.doc.input.debit_note.is_some()
            || o.doc.input.deposit
            || !o.doc.same_customer(&s.doc)
            || !o.doc.input.same_principal(&s.doc.input)
            || o.doc.input.currency != s.doc.input.currency
            || o.doc.fx() != s.doc.fx()
            || Some(o.doc.b2c) != b2c
            || Some(o.doc.deemed) != deemed
            || o.doc.intra_group != s.doc.intra_group
            || excluded != *exclusion
            || o.doc.bad_debts().unrecovered > Decimal::ZERO
            || o.imported.is_some()
            || (buyer_issues && o.doc.raised_by_buyer.is_some())
        {
            return Err(invalid());
        }
        ensure_creditable(&o, &s.doc.input)?;
        let company = s.doc.seller.as_ref().and_then(|p| p.address.emirate.as_deref());
        if credit_location(s, company) != credit_location(&o, company) {
            return Err(AppError::field(format!("credit_note.references.{i}.invoice_id"), "credit_location"));
        }
        let number = o.original_number().unwrap_or_default();
        out.push(InvoiceRef { invoice_id: Some(o.id), number, issue_date: o.doc.input.issue_date.clone() });
    }
    Ok(out)
}

/// The files an e-invoice embeds (`InvoiceInput::attachments`), as they are on issue: each one this member sees in
/// Files, of a type PINT AE takes (ibr-cl-24), all together within `ATTACHMENTS_MAX`.
async fn embed(st: &AppState, ctx: &CompanyCtx, input: &InvoiceInput) -> AppResult<Vec<Embedded>> {
    let mut out = Vec::with_capacity(input.attachments.len());
    let mut total = 0usize;
    for (i, id) in input.attachments.iter().enumerate() {
        let field = format!("attachments.{i}");
        if !crate::files::visible(st, ctx, *id, false).await? {
            return Err(AppError::field(field, "invalid"));
        }
        let (version_id, mime, data, bytes) = crate::files::version_bytes(st, ctx, *id, None).await?;
        if !ATTACHMENT_TYPES.contains(&mime.as_str()) {
            return Err(AppError::field(field, "file_type"));
        }
        total += bytes.len();
        out.push(Embedded {
            file_id: *id,
            version_id,
            filename: data.filename,
            mime,
            size: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            sha256: crate::crypto::hex(&crate::crypto::sha256(&bytes)),
        });
    }
    if total > ATTACHMENTS_MAX.1 {
        return Err(AppError::field("attachments", "too_large"));
    }
    Ok(out)
}

pub(crate) fn group_sale(
    g: Option<&crate::vat_group::Group>,
    seller: &crate::company::CompanyProfile,
    id: Uuid,
    s: &Stored,
    original: Option<&Stored>,
    customer: &mut Customer,
) -> AppResult<bool> {
    customer.data.discard_predefined();
    let on = crate::vat_group::sale_day(s);
    let internal = crate::vat_group::internal_new(g, seller, id, on, original, customer.data.trn.as_deref());
    // The dated registration takes precedence over the customer's standing checkbox.
    if g.is_none() && original.is_none() && customer.data.same_vat_group && !internal {
        return Err(AppError::field("customer_id", "group_trn_mismatch"));
    }
    customer.data.same_vat_group = internal;
    Ok(internal)
}

/// Refuses tax on a sale supplied outside the company's VAT registration, a day of the first period not begun yet or
/// after the last day: only a Registrant issues a tax invoice (Decree-Law Art. 65(1)) and no return could declare it.
/// Exempt and out-of-scope lines stand, but a fixed asset sold within the registration is in scope. A note follows the
/// supply it corrects, whenever it is issued (Art. 61-62), and an invoice that only gives back the tax of an advance taxed
/// on its own day charges none.
pub(crate) async fn sale_registration(st: &AppState, ctx: &CompanyCtx, input: &InvoiceInput) -> AppResult<()> {
    if input.kind == "self_billed" || input.credit() || input.debit_note.is_some() {
        return Ok(());
    }
    let taxed = |c: &str| c != "E" && c != "O";
    let Some(on) = v::parse_date(input.supply_date.as_deref().unwrap_or(&input.issue_date)) else { return Ok(()) };
    let unscoped = |l: &Line| l.asset_id.is_some() && l.tax_category == "O";
    if !input.lines.iter().any(|l| taxed(&l.tax_category) || unscoped(l))
        && !input.adjustments.iter().any(|a| taxed(&a.tax_category))
    {
        return Ok(());
    }
    let mut e = Errors::default();
    if crate::filings::purchase_registration(st, ctx).await?(on) {
        for (i, _) in input.lines.iter().enumerate().filter(|(_, l)| unscoped(l)) {
            e.add(format!("lines.{i}.tax_category"), "invalid");
        }
        return e.finish();
    }
    let t = calc::compute_doc(&input.lines, &input.adjustments, &[], input.exchange_rate.unwrap_or(Decimal::ONE));
    let settled = input.lines.iter().any(|l| l.deposit_id.is_some()) && t.tax_total.is_zero() && t.margin_vat.is_zero();
    let refused = |c: &str| taxed(c) && !(settled && c == "S");
    for (i, _) in input.lines.iter().enumerate().filter(|(_, l)| refused(&l.tax_category)) {
        e.add(format!("lines.{i}.tax_category"), "requires_vat_registration");
    }
    for (i, _) in input.adjustments.iter().enumerate().filter(|(_, a)| refused(&a.tax_category)) {
        e.add(format!("adjustments.{i}.tax_category"), "requires_vat_registration");
    }
    e.finish()
}

/// An issued sales document whose VAT no return of ours reports: its tax date is outside the VAT registration
/// (`filings::purchase_registration`). A credit note issued after the last day needs a voluntary disclosure of the
/// supply's return, VAT charged then is payable all the same (Decree-Law Art. 65(4)).
pub(crate) fn vat_outside_registration(s: &Stored, registered: impl Fn(Date) -> bool) -> bool {
    let vat = || {
        let t = s.doc.totals();
        t.tax_total_aed + t.margin_vat_aed
    };
    s.issued()
        && s.kind != "self_billed"
        && crate::filings::in_returns(s)
        && crate::filings::tax_date(s).is_some_and(|d| !registered(d))
        && !vat().is_zero()
}

/// `to_json` with what the end of the VAT registration changes for it: the notice of `vat_outside_registration`, that
/// retention is billed without the VAT due on it (`retention::release`), and that a write-off today relieves no VAT
/// (`WriteOff::no_relief`).
pub(crate) async fn issued_json(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    customer: Option<&Customer>,
) -> AppResult<Value> {
    let mut out = s.to_json(customer);
    let release = s.doc.input.lines.iter().any(|l| l.retention_of.is_some() && l.tax_category == "O");
    if release
        && let Some(on) = crate::filings::tax_date(s)
        && !crate::filings::purchase_registration(st, ctx).await?(on)
    {
        out["retention_outside_registration"] = json!(true);
    }
    if s.issued() {
        let registered = crate::filings::purchase_registration(st, ctx).await?;
        if vat_outside_registration(s, &registered) {
            out["vat_outside_registration"] = json!(true);
        }
        if s.kind == "invoice" && !registered(today()) {
            out["relief_ended"] = json!(true);
        }
    }
    Ok(out)
}

/// Without the buyer's declarations and a verified registration a reverse-charge supply is standard rated (Decree-Law
/// Art. 48(4); VATP047): refused on issue (or booked from the buyer's self-billed invoice), unless the company chose
/// to be warned in its VAT return instead.
pub(crate) async fn rc_refused(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<()> {
    let unmet = rc_unmet(&s.doc, supplied_on(s), None);
    // Before its Cabinet decision applied no evidence makes a supply reverse charged, so no company chooses to be warned.
    let early = unmet.iter().any(|(_, code)| *code == "rc_not_in_force");
    if !unmet.is_empty() && (early || crate::filings::rc_policy(&st.db, ctx.id).await? == "refuse") {
        let mut e = Errors::default();
        for (field, code) in unmet {
            e.add(field, code);
        }
        e.finish()?;
    }
    Ok(())
}

/// What a reverse-charge supply supplied on `date` still lacks to be one (docs/TAX-FILING.md "Domestic reverse
/// charge"), as field errors: a date of supply from which its goods are reverse charged (`rc_since`; a debit note's supply
/// is its invoice's, made by the day that was issued), the buyer's written declarations received before the date of supply (metal scrap:
/// those of this supply, VATP047) and its registration verified by then with the FTA's tool (Cabinet Decisions
/// 127/2024 and 153/2025 Art. 2(3)). A note changes no supply: nothing.
pub fn rc_unmet(doc: &InvoiceDoc, date: Option<Date>, current: Option<&Customer>) -> Vec<(String, &'static str)> {
    let reverse = || doc.input.lines.iter().enumerate().filter(|(_, l)| l.tax_category == "AE");
    let (Some(date), false) = (date, doc.input.credit() || reverse().next().is_none()) else { return Vec::new() };
    // Later entries can supply missing evidence only for the same registered buyer.
    let buyer = doc.customer.as_ref();
    let current =
        current.filter(|c| buyer.is_some_and(|b| b.id == c.id && b.data.trn.is_some() && b.data.trn == c.data.trn));
    let evidence = || buyer.into_iter().chain(current).map(|c| &c.data);
    let before = |d: Option<&str>| d.and_then(v::parse_date).is_some_and(|d| d < date);
    let invoiced = doc.input.debit_note.as_ref().and_then(|n| v::parse_date(n.original_issue_date.as_deref()?));
    let supplied = invoiced.map_or(date, |d| d.min(date));
    let mut out: Vec<(String, &'static str)> = reverse()
        .filter_map(|(i, l)| {
            let goods = l.rc_goods_type.as_deref().unwrap_or_default();
            let declared = match goods {
                RC_SCRAP => before(doc.input.rc_declared_on.as_deref()),
                goods => evidence().any(|b| b.rc_declarations.iter().any(|d| d.covers(goods, date))),
            };
            let code = match (supplied < rc_since(goods), declared) {
                (true, _) => "rc_not_in_force",
                (false, false) => "rc_conditions_unmet",
                (false, true) => return None,
            };
            Some((format!("lines.{i}.tax_category"), code))
        })
        .collect();
    if !evidence().any(|b| before(b.trn_verified_on.as_deref())) {
        out.push(("customer.trn_verified_on".into(), "required"));
    }
    out
}

// ER Art. 72. Both the establishment and the destination split must fit one reporting row.
pub(crate) fn credit_location<'a>(s: &'a Stored, company: Option<&'a str>) -> (&'a str, bool, Option<&'a str>) {
    let online = s.doc.input.flag(pint_ae::FLAG_ECOMMERCE);
    (
        crate::filings::reporting_emirate(s, company, false),
        online,
        if online { crate::filings::delivery(s) } else { None },
    )
}

// Output VAT already relieved under Art. 64 cannot be relieved again by either issuer.
fn ensure_creditable(original: &Stored, credit: &InvoiceInput) -> AppResult<()> {
    if credit.issue_date < original.doc.input.issue_date {
        return Err(AppError::field("issue_date", "before_original"));
    }
    if original.doc.bad_debts().unrecovered > Decimal::ZERO {
        return Err(AppError::conflict(
            "written_off",
            "Part of this invoice is written off as a bad debt: cancel the write-off before crediting it",
        ));
    }
    // A credit adjusts the original AED consideration and VAT (Decree-Law Art. 69,
    // Executive Regulation Art. 60(1)(e)), including when issued by the buyer.
    if original.doc.input.currency == credit.currency
        && original.doc.fx() != credit.exchange_rate.unwrap_or(Decimal::ONE)
    {
        return Err(AppError::conflict(
            "exchange_rate_mismatch",
            format!("Use the exchange rate of the invoice it corrects ({})", original.doc.fx()),
        ));
    }
    Ok(())
}

/// The document a received self-billed e-invoice books for us (`received_sale`): the buyer's lines (their quantity and
/// price when these give the line's amount, else one unit at it), discounts and charges, dates and currency; a credit
/// note names the sale it corrects (`original`) and the buyer's reason. Checked by the draft rules.
pub fn received_input(
    p: &crate::inbound::Parsed,
    customer: Uuid,
    original: Option<&Stored>,
    exchange_rate: Option<Decimal>,
) -> AppResult<InvoiceInput> {
    let credit = p.kind == "credit_note";
    // Our sale's amount due is its total: a payable the buyer rounded (IBT-114) or reduced by what it says it paid
    // already (IBT-113) would leave the difference open on the customer's account.
    if !round2(p.rounding).is_zero() || !round2(p.prepaid).is_zero() {
        return Err(AppError::conflict(
            "unsupported",
            "The buyer rounded the amount payable or deducted an amount paid: record this sale by hand",
        ));
    }
    let mut lines = Vec::with_capacity(p.lines.len());
    for (i, l) in p.lines.iter().enumerate() {
        if l.net < Decimal::ZERO {
            return Err(AppError::conflict("unsupported", "A line has a negative amount: record this sale by hand"));
        }
        let exact = l.unit_price.filter(|pr| l.quantity > Decimal::ZERO && round2(l.quantity * pr) == round2(l.net));
        let (quantity, unit_price) = match exact {
            Some(price) => (l.quantity, price),
            None => (Decimal::ONE, round2(l.net)),
        };
        let item_type = l.item_type.clone().filter(|t| ["G", "S", "B"].contains(&t.as_str()));
        lines.push(Line {
            description: Some(l.description.trim())
                .filter(|d| !d.is_empty())
                .map_or(format!("Line {}", i + 1), |d| d.chars().take(1000).collect()),
            item_type: item_type.unwrap_or_else(|| "S".into()),
            quantity,
            unit_code: l.unit_code.clone().unwrap_or_default(),
            unit_price,
            tax_category: l.tax_category.clone().unwrap_or_else(|| "S".into()),
            exemption_code: l.exemption_code.clone(),
            // A domestic reverse charge names its goods and their GTIN (ibr-166/174-ae).
            rc_goods_type: l.rc_goods_type.clone(),
            // Another standard identifier (an SKU without a scheme) is no GTIN; a reverse-charge line needs a GTIN.
            gtin: l.gtin.clone().filter(|g| is_gtin(g) || l.tax_category.as_deref() == Some("AE")),
            ..Default::default()
        });
    }
    let adjustments = p
        .allowance_charges
        .iter()
        .map(|a| calc::Adjustment {
            charge: a.charge,
            reason_code: a.reason_code.clone(),
            reason: a
                .reason
                .clone()
                .map(|r| r.chars().take(200).collect())
                .or_else(|| a.reason_code.is_none().then(|| "Adjustment".into())),
            amount: Some(a.amount),
            tax_category: a.tax_category.clone().unwrap_or_else(|| "S".into()),
            exemption_code: a.exemption_code.clone(),
            ..Default::default()
        })
        .collect();
    let reason = p.credit_reason.clone().filter(|r| CREDIT_REASONS.contains(&r.as_str()));
    // The buyer's other dates as it wrote them, when they are dates (ISO dates compare as text).
    let date = |d: &Option<String>| d.clone().filter(|d| v::parse_date(d).is_some());
    let mut input = InvoiceInput {
        kind: if credit { "credit_note" } else { "invoice" }.into(),
        customer_id: Some(customer),
        issue_date: p.issue_date.clone(),
        due_date: date(&p.due_date).filter(|d| !credit && *d >= p.issue_date),
        supply_date: p.supply_date().map(str::to_string),
        currency: p.currency.clone(),
        exchange_rate: p.exchange_rate.or(exchange_rate).filter(|_| p.currency != "AED"),
        credit_note: credit.then(|| CreditNoteRef {
            original_invoice_id: original.map(|o| o.id),
            original_number: p.preceding.clone(),
            // IBG-03's date is optional in UBL: the sale's, when it was booked here.
            original_issue_date: date(&p.preceding_date).or_else(|| original.map(|o| o.doc.input.issue_date.clone())),
            reason_code: reason.unwrap_or_else(|| "DL8.61.1.C".into()),
            ..Default::default()
        }),
        lines,
        adjustments,
        notes: Some(format!(
            "Raised by the buyer under self-billing: its number {}",
            p.number.chars().take(100).collect::<String>()
        )),
        ..Default::default()
    };
    normalize(&mut input);
    if let Some(o) = original.filter(|_| credit) {
        ensure_creditable(o, &input)?;
    }
    validate(&input)?;
    Ok(input)
}

/// A sale a customer raised for us under self-billing (`inbound::convert_sale`), from the e-invoice it sent (389, or 261
/// for its credit note), not stored yet: the buyer's lines, discounts and charges as our document's, checked by our
/// rules, totalling to what the buyer stated to the cent (else it is recorded by hand), dated as the buyer dated it,
/// numbered in the buyer's own series (buyers' numbers overlap), a reverse charge with its conditions met as on
/// issue (`rc_refused`), and no period it posts to closed. A credit note names the sale it corrects when that one was
/// booked here.
pub async fn received_sale(
    st: &AppState,
    ctx: &CompanyCtx,
    inbound_id: Uuid,
    p: &crate::inbound::Parsed,
    mut customer: Customer,
    exchange_rate: Option<Decimal>,
) -> AppResult<Stored> {
    let credit = p.kind == "credit_note";
    let sales = if credit && p.preceding.is_some() { load_all(st, ctx).await? } else { Vec::new() };
    let find_sale = |n: &str| {
        sales.iter().find(|x| {
            x.issued()
                && x.kind == "invoice"
                && x.doc.input.customer_id == Some(customer.id)
                && x.doc.raised_by_buyer.as_ref().is_some_and(|r| r.number == n)
        })
    };
    let original = if credit { p.preceding.as_deref().and_then(find_sale) } else { None };
    // Every invoice it names is the one with that number and that date, the first like the others.
    let dated = |sale: &Stored, day: &str| day.trim().is_empty() || day.trim() == sale.doc.input.issue_date;
    if original.is_some_and(|o| !dated(o, p.preceding_date.as_deref().unwrap_or_default())) {
        return Err(AppError::field("credit_note.original_issue_date", "invalid"));
    }
    let mut input = received_input(p, customer.id, original, exchange_rate)?;
    // A VAT group member's sale carries the group's TRN on its date of supply, as issuing sets it (`seller`).
    let on = v::parse_date(input.supply_date.as_deref().unwrap_or(&input.issue_date))
        .ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    let seller = seller_on(st, ctx, on).await?;
    // The buyer with the TRN its document names (a card found by TIN may have none, or the member's own): what a sister
    // member is known by, here and in the VAT return (`vat_group::Group::internal_sale`).
    if let Some(trn) = p.buyer.trn.as_ref().filter(|t| v::is_trn(t)) {
        customer.data.trn = Some(trn.clone());
    }
    // A supply to another member of its VAT group is disregarded (Decree-Law Art. 14(4)): out of scope, as issuing
    // books it (a note as the invoice it corrects); one the buyer taxed is for it to correct.
    let g = crate::vat_group::load(st, ctx).await?;
    let trn = customer.data.trn.as_deref();
    let day = crate::vat_group::decided_on(&input);
    let intra_group = crate::vat_group::internal_new(g.as_ref(), &seller, ctx.id, day, original, trn);
    if credit && !p.additional_references.is_empty() {
        let invalid = || AppError::field("credit_note.references", "invalid");
        let first = original.ok_or_else(invalid)?;
        if p.additional_references.len() > 50 || first.doc.input.currency != input.currency {
            return Err(invalid());
        }
        let mut refs = Vec::new();
        for r in &p.additional_references {
            let sale = find_sale(&r.number).ok_or_else(invalid)?;
            if sale.id == first.id
                || sale.doc.input.currency != input.currency
                || !dated(sale, &r.issue_date)
                || crate::vat_group::internal_new(g.as_ref(), &seller, ctx.id, day, Some(sale), trn) != intra_group
            {
                return Err(invalid());
            }
            let company = seller.address.emirate.as_deref();
            if credit_location(first, company) != credit_location(sale, company) {
                return Err(AppError::field("credit_note.references", "credit_location"));
            }
            ensure_creditable(sale, &input)?;
            refs.push(InvoiceRef {
                invoice_id: Some(sale.id),
                number: r.number.clone(),
                issue_date: sale.doc.input.issue_date.clone(),
            });
        }
        input.credit_note.as_mut().ok_or_else(invalid)?.references = refs;
        validate(&input)?;
    }
    let mut categories =
        input.lines.iter().map(|l| &l.tax_category).chain(input.adjustments.iter().map(|a| &a.tax_category));
    if intra_group && categories.any(|c| c != "O") {
        return Err(AppError::conflict(
            "vat_group_internal",
            "A supply between members of a VAT group is not subject to VAT: the buyer raises it in category O, or record it by hand",
        ));
    }
    // The establishment that made the supply, frozen as on issue (Executive Regulation Art. 72(2): its box 1 row).
    input.emirate = seller.address.emirate.clone();
    if let Some(sale) = original {
        let (emirate, online, _) = credit_location(sale, seller.address.emirate.as_deref());
        input.emirate = Some(emirate.to_owned());
        input.set_flag(pint_ae::FLAG_ECOMMERCE, online);
        if online {
            input.delivery.clone_from(&sale.doc.input.delivery);
        }
    }
    // Keep the familiar TRN suffix for a standalone customer. A group member has its own TIN.
    let type_code = p.type_code.clone();
    let issuer = match (&customer.data.trn, &customer.data.tin) {
        (Some(t), Some(i)) if !t.starts_with(i) => i.clone(),
        (Some(t), _) => t.clone(),
        (_, i) => i.clone().unwrap_or_default(),
    };
    let mut doc = InvoiceDoc {
        input,
        uuid: p.uuid.as_deref().and_then(|u| u.parse().ok()),
        type_code,
        customer: Some(customer),
        seller: Some(Box::new(seller)),
        created_by: Some(ctx.auth.user_id),
        issued_at: Some(rfc3339(OffsetDateTime::now_utc())),
        export_evidence_required: true,
        moves_goods: Some(false),
        raised_by_buyer: Some(RaisedByBuyer { number: p.number.clone(), inbound_id }),
        intra_group,
        ..Default::default()
    };
    doc.freeze_posting_dates();
    // The VAT the buyer states, its rounding included: its notes crediting a sale in parts add up to the sale's VAT.
    let (own, stated) = (doc.totals(), round2(p.tax));
    if credit
        && stated >= Decimal::ZERO
        && stated != own.tax_total
        && (stated - own.tax_total).abs() <= credits::ROUNDING
        && own.breakdown.iter().any(|b| b.category == "S")
    {
        doc.credited_vat = Some(stated);
    }
    let t = doc.totals();
    // The operator may supply a missing rate, but never override contradictory AED amounts.
    if !crate::inbound::matches_aed(p, doc.fx(), true) {
        return Err(AppError::conflict("totals_differ", "The buyer's AED totals disagree with the exchange rate"));
    }
    if (round2(t.tax_inclusive), round2(t.tax_total)) != (round2(p.tax_inclusive), round2(p.tax)) {
        return Err(AppError::conflict(
            "totals_differ",
            format!(
                "The buyer's total {} (VAT {}) is not what these lines come to here ({}, VAT {}): record this sale by hand",
                p.tax_inclusive, p.tax, t.tax_inclusive, t.tax_total
            ),
        ));
    }
    // Keep the entire supplier-facing identifier in raised_by_buyer. The indexed local number
    // must fit even for large XML text. A hashed form is longer than any verbatim prefix.
    let number = if p.number.chars().count() <= 100 {
        p.number.clone()
    } else {
        let digest = crate::crypto::hex(&crate::crypto::sha256(p.number.as_bytes()));
        format!("{}~{digest}", p.number.chars().take(40).collect::<String>())
    };
    let now = OffsetDateTime::now_utc();
    let s = Stored {
        id: Uuid::now_v7(),
        kind: doc.input.kind.clone(),
        status: "issued".into(),
        number: Some(format!("{number}/{issuer}")),
        doc,
        imported: None,
        created_at: now,
        updated_at: now,
    };
    rc_refused(st, ctx, &s).await?;
    sale_registration(st, ctx, &s.doc.input).await?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, posting_dates(&s)).await?;
    Ok(s)
}

/// A till can issue a sale with several payments already on it. Its retry sees the issued
/// document, so those notifications must be durable at the same time as the sale.
async fn queue_issued(st: &AppState, tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &Stored) -> AppResult<()> {
    let event = if s.kind == "credit_note" { "credit_note.issued" } else { "invoice.issued" };
    let data = json!({ "object": s.kind, "id": s.id, "number": s.number, "status": "issued" });
    crate::webhooks::emit_in(st, tx, ctx.id, event, &data).await?;
    let tenders: Vec<_> = s.doc.payments.iter().filter(|p| p.applied_with.is_none()).map(|p| p.id).collect();
    queue_payments(st, tx, ctx, s, &tenders, false).await
}

/// Stores a sale from `received_sale` in the caller's transaction; its number refuses the same document twice.
/// Returns the Stripe links it retired, for `received_booked`.
pub async fn insert_received(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &mut Stored,
) -> AppResult<Vec<String>> {
    s.doc.settles_on_issue = s.kind == "credit_note";
    credits::check(tx, ctx, s).await?;
    let sealed = crate::chain::seal(&mut *tx, ctx, "invoices", s.id, &s.doc).await?;
    let r = sqlx::query(
        "INSERT INTO invoices (id, company_id, kind, status, number, data, einvoice_status) \
         VALUES ($1, $2, $3, 'issued', $4, $5, $6) RETURNING created_at, updated_at",
    )
    .bind(s.id)
    .bind(ctx.id)
    .bind(&s.kind)
    .bind(&s.number)
    .bind(sealed)
    .bind(&s.doc.einvoice.status)
    .fetch_one(&mut *tx)
    .await;
    match r {
        Ok(r) => (s.created_at, s.updated_at) = (r.get("created_at"), r.get("updated_at")),
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            return Err(AppError::conflict("duplicate", "This document is already booked as a sale"));
        }
        Err(e) => return Err(e.into()),
    }
    crate::review::consider_in(tx, ctx, "invoice", s.id, Some("import")).await?;
    queue_issued(st, tx, ctx, s).await?;
    if s.kind != "credit_note" {
        return Ok(Vec::new());
    }
    // A credit note settles the sale it corrects.
    let stale = Box::pin(settle_references(st, tx, ctx, s)).await?;
    crate::projects::release_credited(tx, ctx, Some(&credits::references(s))).await?;
    Ok(stale)
}

/// Once a received sale is committed: the Stripe links it retired go off, and the customer's portal shows it.
pub async fn received_booked(st: &AppState, ctx: &CompanyCtx, s: &Stored, stale: Vec<String>) {
    for link in stale {
        crate::payments::switch_off(st, ctx, Some(link)).await;
    }
    crate::portal::touch(st, ctx, s.doc.input.customer_id).await;
}

/// The principal of an agent-billed draft, frozen with the document on issue.
pub(crate) async fn load_principal(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
) -> AppResult<Option<Box<Customer>>> {
    let Some(id) = id else { return Ok(None) };
    let c = customers::load(&st.db, ctx, id).await.map_err(|_| AppError::field("principal_id", "invalid"))?;
    Ok(Some(Box::new(c)))
}

/// A self-billed invoice records our purchase: booked at once as an expense, exactly as a received supplier
/// e-invoice is converted (inbound.rs), with its XML attached; the expense carries the books and the VAT
/// return (input tax, box 9), never the sales side. In the issuing transaction, so both commit or neither.
/// A self-billed credit note is booked the same way as a supplier credit note (negative costs and input tax).
/// While `bill`, the purchase of the invoice it corrects, is still owed, the credit note is applied to it in the same
/// transaction (credit applied on both, `expenses::apply_credit`'s records): the bill owes that much less and only
/// the rest is paid, whenever and however it is paid (a bill a payment batch holds keeps the open credit note for a
/// later batch or by hand). Any balance stays open until the supplier refunds it or it is applied.
async fn book_self_billed(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    number: &str,
    doc: &InvoiceDoc,
    bill: Option<&crate::expenses::StoredExpense>,
) -> AppResult<crate::expenses::StoredExpense> {
    let xml = pint_ae::to_xml(number, doc)?;
    let parsed = crate::inbound::parse_ubl(&xml).map_err(AppError::internal)?;
    let mut data = crate::inbound::expense_from(&parsed, None, None, None, None);
    crate::inbound::reconcile(&parsed, &data)?;
    data.notes = Some(match &data.original_document {
        Some(o) if data.credit_note => {
            format!("Self-billed credit note {number} for {o}, raised by us for the supplier")
        }
        _ => format!("Self-billed invoice {number}, raised by us for the supplier"),
    });
    let open = bill.filter(|b| {
        data.credit_note
            && b.is_bill()
            && b.open_balance() > Decimal::ZERO
            && b.data.currency == data.currency
            && b.data.reversal.is_none()
    });
    if let Some(b) = open {
        data.supplier_id = b.data.supplier_id;
        data.payment_method = b.data.payment_method.clone().filter(|m| m == "bank_transfer" || m == "cheque");
    }
    let date = data.validate()?;
    if !crate::filings::purchase_registration(st, ctx).await?(date) {
        data.recover_nothing();
    }
    let approval = crate::purchasing::approval_needed(st, ctx, &data).await?.then(|| "pending".to_string());
    let file = Some((xml.as_bytes(), "application/xml"));
    let mut credit =
        crate::expenses::insert_row(&mut *tx, ctx, data, date, file, approval, Some(ctx.auth.user_id)).await?;
    // A bill a payment batch holds is paid as the batch froze it: the credit note stays open for a later one.
    let batched = match open {
        Some(b) => crate::expenses::in_open_batch(tx, ctx, &[b.id]).await?,
        None => false,
    };
    if let Some(b) = open.filter(|b| !batched && b.approval.is_none() && credit.approval.is_none()) {
        let amount = b.open_balance().min(credit.open_balance());
        let applied = crate::expenses::BillPayment {
            id: Uuid::now_v7(),
            date: today().to_string(),
            amount,
            method: "credit_note".into(),
            reference: credit.data.document_number.clone(),
            account: None,
            applied_with: Some(credit.id),
            by: None,
            rate: None,
            rate_missing: None,
            cheque: None,
            cheque_date: None,
            reverse_settlement: false,
            cash_funded: false,
            paid_on: None,
            credited_vat: b.data.credited_vat(&credit.data, amount),
            cleared: None,
            voucher: None,
        };
        let other = crate::expenses::BillPayment {
            method: "applied".into(),
            reference: b.data.document_number.clone(),
            applied_with: Some(b.id),
            ..applied.clone()
        };
        crate::expenses::change_payments(st, &mut *tx, ctx, b.id, false, |_, list| {
            list.push(applied);
            Ok(())
        })
        .await?;
        credit = crate::expenses::change_payments(st, &mut *tx, ctx, credit.id, false, |_, list| {
            list.push(other);
            Ok(())
        })
        .await?
        .1;
    }
    Ok(credit)
}

/// Starts a draft credit note pre-filled from an issued invoice, or a self-billed credit note from an issued
/// self-billed invoice.
async fn credit_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let orig = load_any(&st, &ctx, id, true).await?;
    let (s, customer) = note_draft(&st, &ctx, orig, false, NoteDetails::default()).await?;
    Ok((StatusCode::CREATED, Json(s.to_json(customer.as_ref()))).into_response())
}

/// Starts a draft debit note (an additional tax invoice, Art. 62(1)) pre-filled from an issued invoice:
/// its buyer, currency and lines, which the user cuts down to the additional amount.
async fn debit_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let (s, customer) = note_draft(&st, &ctx, load(&st, &ctx, id).await?, true, NoteDetails::default()).await?;
    Ok((StatusCode::CREATED, Json(s.to_json(customer.as_ref()))).into_response())
}

/// A draft credit note for an issued invoice (the API, the assistant and plugins): all its lines (a full
/// credit) unless `lines` are given, for a reason of Art. 61(1) of the VAT law (default C, the
/// consideration altered). Issuing it stays a separate step. Returns it with the invoice's buyer.
pub async fn credit_note_draft(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    lines: Option<Vec<Line>>,
    reason_code: Option<String>,
    reason: Option<String>,
    creation: Option<&str>,
) -> AppResult<(Stored, Option<Customer>)> {
    let details = NoteDetails { lines, reason_code, reason, creation };
    note_draft(st, ctx, load(st, ctx, id).await?, false, details).await
}

#[derive(Default)]
struct NoteDetails<'a> {
    lines: Option<Vec<Line>>,
    reason_code: Option<String>,
    reason: Option<String>,
    creation: Option<&'a str>,
}

/// Issues a credit note of all of invoice `id` (its supply is cancelled, Art. 61(1)(a) of the VAT law) in `tx`, with
/// what the caller wrote there, and commits it. Where this member's credit notes wait for approval, nothing is written.
pub(crate) async fn credit_whole(
    st: &AppState,
    ctx: &CompanyCtx,
    mut tx: crate::db::Tx,
    id: Uuid,
) -> AppResult<Stored> {
    let orig = load_in(&mut tx, ctx, id).await?;
    if crate::approvals::needed(st, ctx, "credit_note", orig.doc.totals().tax_inclusive_aed).await? {
        return Err(AppError::conflict(
            "approval_required",
            "Credit notes need approval: create the credit note and issue it for approval, or ask an admin",
        ));
    }
    let details = NoteDetails { reason_code: Some("DL8.61.1.A".into()), ..Default::default() };
    let (draft, _) = note_draft_in(&mut tx, ctx, orig, false, details).await?;
    Box::pin(issue_loaded(st, ctx, draft, None, None, None, None, Some(tx))).await
}

/// A draft credit note or (`debit`) debit note for the issued invoice `orig` (a self-billed credit note for a
/// self-billed invoice).
async fn note_draft(
    st: &AppState,
    ctx: &CompanyCtx,
    orig: Stored,
    debit: bool,
    details: NoteDetails<'_>,
) -> AppResult<(Stored, Option<Customer>)> {
    let mut tx = ctx.begin(&st.db).await?;
    let out = note_draft_in(&mut tx, ctx, orig, debit, details).await?;
    tx.commit().await?;
    Ok(out)
}

/// [`note_draft`] in the caller's transaction.
async fn note_draft_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    orig: Stored,
    debit: bool,
    details: NoteDetails<'_>,
) -> AppResult<(Stored, Option<Customer>)> {
    ctx.require(Role::Accountant)?;
    let id = orig.id;
    if !orig.issued() || !["invoice", "self_billed"].contains(&orig.kind.as_str()) || orig.doc.input.credit() {
        return Err(AppError::conflict("conflict", "Credit and debit notes can only be created from issued invoices"));
    }
    let NoteDetails { lines, reason_code, reason, creation } = details;
    let mut input = note_input(&orig, debit, lines, reason_code, reason);
    let kind = input.kind.clone();
    normalize(&mut input);
    input.percentages_as(&orig.doc.input);
    validate(&input)?;
    need_assets(ctx, &input)?;
    let new_id = Uuid::now_v7();
    let doc = InvoiceDoc {
        input,
        created_by: Some(ctx.auth.user_id),
        fx_source: orig.doc.fx_source.clone(),
        ..Default::default()
    };
    let r = sqlx::query(
        "INSERT INTO invoices (id, company_id, kind, status, data, plugin_creation) VALUES ($1, $2, $3, 'draft', $4, $5) RETURNING created_at, updated_at",
    )
    .bind(new_id)
    .bind(ctx.id)
    .bind(&kind)
    .bind(seal_doc(&ctx.dek, "invoices", new_id, &doc))
    .bind(creation)
    .fetch_one(&mut *tx)
    .await?;
    crate::review::consider_in(&mut *tx, ctx, "invoice", new_id, None).await?;
    let note = if debit { "debit_note" } else { "credit_note" };
    let audited = json!({ "invoice_id": new_id, "kind": note, "from": id });
    ctx.audit_tx(&mut *tx, "invoice.draft_created", audited).await?;
    let s = Stored {
        id: new_id,
        kind,
        status: "draft".into(),
        number: None,
        doc,
        imported: None,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    };
    Ok((s, orig.doc.customer))
}

/// A credit note or (`debit`) debit note for the issued invoice `orig`, dated today and never before it: its buyer,
/// currency, rate, flags and stock location, all its lines unless `lines` are given, for a reason of Art. 61(1) of the
/// VAT law (default C, the consideration altered). A self-billed invoice's credit note is self-billed too.
pub fn note_input(
    orig: &Stored,
    debit: bool,
    lines: Option<Vec<Line>>,
    reason_code: Option<String>,
    reason: Option<String>,
) -> InvoiceInput {
    let o = &orig.doc.input;
    let reference = CreditNoteRef {
        original_invoice_id: Some(orig.id),
        original_number: orig.original_number(),
        previous_aed: None,
        original_issue_date: Some(o.issue_date.clone()),
        reason_code: reason_code.unwrap_or_else(|| "DL8.61.1.C".into()),
        reason,
        event_date: None,
        references: Vec::new(),
        values: Vec::new(),
    };
    let (credit_note, debit_note) = if debit { (None, Some(reference)) } else { (Some(reference), None) };
    // The change of price is revenue of the note's own date (IFRS 15.88), not of the invoice's service period,
    // which may be filed: the period is kept only where a summary invoice must state it (ibr-138-ae).
    let summary = o.transaction_flags.as_bytes().get(3) == Some(&b'1');
    let period = |p: &Option<String>| p.clone().filter(|_| summary);
    let given = lines.is_some();
    InvoiceInput {
        kind: match (debit, orig.kind.as_str()) {
            (true, _) => "invoice",
            (false, "self_billed") => "self_billed",
            _ => "credit_note",
        }
        .into(),
        customer_id: o.customer_id,
        issue_date: today().to_string().max(o.issue_date.clone()), // an invoice can be dated ahead
        currency: o.currency.clone(),
        exchange_rate: o.exchange_rate,
        transaction_flags: o.transaction_flags.clone(),
        period_start: period(&o.period_start),
        period_end: period(&o.period_end),
        payment_means: o.payment_means.clone(),
        location_id: o.location_id, // returned goods go back where they left from
        // A note for a margin-scheme or agent-billed sale is one too: same scheme, same principal; and it corrects
        // the supply of the same establishment (VAT 201 box 1a-1g).
        principal_id: o.principal_id,
        emirate: o.emirate.clone(),
        margin_confirmed: o.margin_confirmed,
        // A credit note of an advance gives the advance back (2400), of a final invoice its deduction.
        sales_order_id: o.sales_order_id,
        deposit: o.deposit,
        lines: lines.unwrap_or_else(|| o.lines.clone()),
        credit_note,
        debit_note,
        // The same flags ask for the same deliver-to and beneficiary (ibr-142-ae, ibr-152-ae, ibr-007-ae).
        delivery: o.delivery.clone(),
        beneficiary: o.beneficiary.clone(),
        // A full credit takes back the document's own discounts and charges too.
        adjustments: if given || debit { Vec::new() } else { o.adjustments.clone() },
        ..Default::default()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct PaymentIn {
    pub date: String,
    pub amount: Decimal,
    pub method: String,
    pub reference: Option<String>,
    /// Where the money went ([`Payment::account`], B064): a bank account's ledger code (not a credit card's), 1000 cash
    /// or the undeposited funds account (`ledger::acct::UNDEPOSITED_FUNDS`, by its company code); else the method
    /// decides. A bank reconciliation records its line's account.
    pub account: Option<String>,
    /// AED per unit of a foreign-currency document's currency ([`Payment::rate`], B063); unsaid, the day's rate of the
    /// company's provider (`fx::lookup`), else the document's own. Not on AED documents (`422 rate: invalid`).
    pub rate: Option<Decimal>,
    /// Recorded by a bank reconciliation: its account and rate are the line's (any rate, also on an AED document).
    #[serde(skip)]
    pub reconciled: bool,
    /// The bank said that the money came (a direct debit): recorded from a customer on hold too, or its invoice would
    /// still ask for it. The invoice names the hold.
    #[serde(skip)]
    pub arrived: bool,
    /// The user confirmed that a payment with the date, amount and reference of a recorded one is another one.
    pub allow_duplicate: bool,
}

async fn add_payment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PaymentIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(record_payment(&st, &ctx, id, req).await?.to_json(None)))
}

/// Whether two payments of a document look like one entered twice: the same day, amount and (non-empty) reference.
pub(crate) fn same_payment(a: (&str, Decimal, Option<&str>), b: (&str, Decimal, Option<&str>)) -> bool {
    let reference = |r: Option<&str>| r.map(|r| r.trim().to_lowercase()).filter(|r| !r.is_empty());
    (a.0, a.1) == (b.0, b.1) && reference(a.2).is_some_and(|r| reference(b.2) == Some(r))
}

/// `409 duplicate` for a payment that repeats a recorded one ([`same_payment`]).
pub(crate) fn repeated_payment() -> AppError {
    AppError::conflict("duplicate", "A payment with this date, amount and reference is already recorded here")
}

/// Records a manual payment (used by the API, the AI agent and plugins): a repeated one is refused unless
/// `allow_duplicate`. Payments the app records by itself (bank matches, direct debits, marketplaces) check their own
/// source and take [`record_payment_on`].
pub async fn record_payment(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: PaymentIn) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let s = load(st, ctx, id).await?;
    let new = (req.date.as_str(), req.amount, req.reference.as_deref());
    let recorded = |p: &Payment| same_payment((&p.date, p.amount, p.reference.as_deref()), new);
    // More than is still due is refused as such, not questioned.
    if !req.allow_duplicate && req.amount <= s.doc.totals().due && s.doc.payments.iter().any(recorded) {
        return Err(repeated_payment());
    }
    record_payment_on(st, ctx, s, req).await
}

/// `record_payment` on the version `s` the caller loaded and checked: 409 `invoice_changed` if the invoice changed
/// since, so a check of its payments still holds when the payment is written.
pub async fn record_payment_on(st: &AppState, ctx: &CompanyCtx, s: Stored, req: PaymentIn) -> AppResult<Stored> {
    let mut p = check_payment(st, ctx, s, req, None).await?;
    let mut tx = ctx.begin(&st.db).await?;
    write_payment(st, &mut tx, ctx, &mut p).await?;
    tx.commit().await?;
    touch_portals(st, ctx, &[&mut p.s]).await;
    crate::payments::switch_off(st, ctx, p.stale).await;
    Ok(p.s)
}

/// A payment checked and entered on its document (`check_payment`), not written yet (`write_payment`).
pub(crate) struct NewPayment {
    pub s: Stored,
    pub id: Uuid,
    /// The payment it supersedes, taken out in the same write.
    replaced: Option<Uuid>,
    was_paid: bool,
    /// The Stripe link it retires, for the caller to switch off ([`crate::payments::switch_off`]) once committed.
    pub stale: Option<String>,
    movement: crate::aml::Event,
}

/// A receipt before the sale is a separate tax point to the extent paid (VAT Arts. 25, 26,
/// ER Art. 19; MD 243/2025 Art. 1). The issued document and its transmission deadline are fixed. A payment of `amount` for
/// an invoice this one replaces is none: that invoice declared its VAT, up to its own total.
pub(crate) async fn check_receipt_date(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    day: Date,
    amount: Decimal,
) -> AppResult<()> {
    if s.imported.is_some_and(|cut| day <= cut) {
        return Err(AppError::field("date", "before_cutover"));
    }
    let supply = |s: &Stored| s.late_supply_date().or_else(|| crate::filings::tax_date(s));
    let Some(supplied) = supply(s).filter(|d| !s.doc.input.credit() && day < *d) else {
        return Ok(());
    };
    // Issued before the day it is dated (a month's bill some days early), it takes the money that comes from then on: that
    // is its date of supply (Decree-Law Art. 25(7)), which moves no VAT within one tax period.
    if s.issued_day().is_some_and(|issued| issued <= day) {
        let calendar = crate::filings::settings(&st.db, ctx.id).await?;
        let one_period = |c: &crate::filings::Settings| {
            crate::filings::vat_period(c, day).start == crate::filings::vat_period(c, supplied).start
        };
        let taxed = crate::filings::purchase_registration(st, ctx).await?(supplied);
        return match !taxed || calendar.as_ref().is_none_or(one_period) {
            true => Ok(()),
            false => Err(AppError::field("date", "dated_later")),
        };
    }
    let early = s.doc.payments.iter().filter(|p| p.applied_with.is_none());
    let early = early.filter(|p| v::parse_date(&p.date).is_some_and(|d| d < supplied)).map(|p| p.amount);
    let paid = early.sum::<Decimal>() + amount;
    let (mut child, mut next) = (s.id, s.doc.replaces);
    while let Some(id) = next {
        let old = load(st, ctx, id).await?;
        let total = old.doc.totals();
        let within = if old.doc.input.currency == s.doc.input.currency {
            paid <= total.tax_inclusive
        } else {
            round2(paid * s.doc.fx()) <= total.tax_inclusive_aed
        };
        if old.doc.reissued_as != Some(child) || !within {
            break;
        }
        if supply(&old).is_some_and(|d| d <= day) {
            return Ok(());
        }
        (child, next) = (old.id, old.doc.replaces);
    }
    Err(AppError::field("date", "advance_required"))
}

/// Checks payment `req` on the version `s` the caller loaded, in place of `replacing` (one an interrupted bank match
/// left with another amount). Writes nothing.
pub(crate) async fn check_payment(
    st: &AppState,
    ctx: &CompanyCtx,
    mut s: Stored,
    req: PaymentIn,
    replacing: Option<Uuid>,
) -> AppResult<NewPayment> {
    ctx.require(Role::Accountant)?;
    if let Some(cid) = s.doc.input.customer_id.filter(|_| !req.arrived) {
        crate::sanctions::hold_customer(st, ctx, cid).await?;
    }
    let was_paid = replacing.is_some() && s.payment_status(&s.doc.totals()) == "paid";
    let before = s.doc.payments.len();
    if let Some(old) = replacing {
        s.doc.payments.retain(|p| p.id != old || p.applied_with.is_some());
    }
    let replaced = replacing.filter(|_| s.doc.payments.len() < before);
    // On a credit note a payment is a refund: money paid back to the customer, up to the credit left.
    if !s.issued() {
        return Err(AppError::conflict("conflict", "Payments can only be recorded on issued documents"));
    }
    // A credit note's refunds waiting for their payment provider hold part of its credit; a payment may also bring
    // back what was written off as a bad debt.
    let day = v::parse_date(&req.date);
    let due = s.doc.due_by(day.unwrap_or(Date::MIN)) - crate::payments::held_by_refunds(st, ctx, &s).await?
        + s.doc.bad_debts().unrecovered;
    let mut e = Errors::default();
    if day.is_none() {
        e.add("date", "invalid_date");
    }
    if req.amount <= Decimal::ZERO {
        e.add("amount", "out_of_range");
    } else if req.amount > due {
        e.add("amount", "amount_exceeds_due");
    } else {
        e.decimal("amount", req.amount, Decimal::ZERO, due, 2);
    }
    e.text("method", &req.method, 1, 50);
    e.opt_text("reference", &req.reference, 100);
    let currency = s.doc.input.currency.clone();
    match req.rate {
        // A bank line's: what it brought in AED over the amount, kept exact.
        Some(_) if req.reconciled => {}
        Some(_) if currency == "AED" => e.add("rate", "invalid"),
        Some(r) => e.decimal("rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
        None => {}
    }
    if let Some(a) = req.account.as_deref().filter(|_| !req.reconciled)
        && !deposit_accounts(st, ctx).await?.iter().any(|(c, _)| c == a)
    {
        e.add("account", "invalid");
    }
    e.finish()?;
    let (mut rate, mut rate_missing) = (req.rate, None);
    if let Some(d) = v::parse_date(&req.date) {
        crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?; // payments post on their date
        check_receipt_date(st, ctx, &s, d, req.amount).await?;
        // Unsaid, a foreign-currency payment is worth the day's rate of the company's provider (IAS 21.21-22; the
        // Central Bank's unless it chose another, docs/FX-RATES.md): not a tax document's rate.
        if rate.is_none() {
            (rate, rate_missing) = crate::fx::payment_rate(st, ctx, &currency, d).await;
        }
    }
    let pid = Uuid::now_v7();
    let cash = req.account.as_deref().is_some_and(crate::bank::cash_account);
    let payment = Payment {
        id: pid,
        date: req.date,
        amount: round2(req.amount),
        // Into a cash float it is cash, whatever it was entered as.
        method: if cash && crate::aml::money_method(&req.method) != "cash" { "10".into() } else { req.method },
        reference: req.reference,
        online: false,
        provider: None,
        applied_with: None,
        account: req.account,
        rate: rate.filter(|r| *r != s.doc.fx() || req.reconciled),
        rate_missing,
        deposit: None,
        cheque: None,
        payout: None,
        reverse_settlement: false,
        voucher: None,
        voucher_balance: None,
    };
    let movement = payment_movement(&s.doc, &payment);
    s.doc.payments.push(payment);
    if replaced.is_some() {
        crate::payments::ensure_refunds_covered(&s)?;
    }
    // Recovering a bad debt is a payment after its write-off: dated before it, the relief claimed would be wrong.
    if !s.doc.bad_debts().consistent {
        return Err(AppError::field("date", "before_write_off"));
    }
    let stale = crate::payments::retire_stale_link(&mut s);
    crate::aml::before_save(st, ctx, &movement).await?;
    Ok(NewPayment { s, id: pid, replaced, was_paid, stale, movement })
}

/// What payment `p` moved, in AED at the rate the money is worth (docs/COMPLIANCE.md "AML").
pub(crate) fn payment_movement(doc: &InvoiceDoc, p: &Payment) -> crate::aml::Event {
    crate::aml::Event {
        contact_id: doc.input.customer_id,
        amount: round2(p.amount * p.rate.unwrap_or_else(|| doc.fx())),
        method: crate::aml::money_method(&p.method),
        source_kind: "invoice_payment".into(),
        source_id: p.id,
        on: v::parse_date(&p.date).unwrap_or_else(crate::invoices::today),
        entity: false,
        foreign: false,
    }
}

/// Writes a checked payment in the caller's transaction with everything that goes with it: the audit entry, the
/// webhook events and the AML movement. 409 `invoice_changed` if the document changed since it was checked. After the
/// commit the caller refreshes the customer's portal (`touch_portals`) and switches `stale` off.
pub(crate) async fn write_payment(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    p: &mut NewPayment,
) -> AppResult<()> {
    save_in(&mut *tx, ctx, &mut [&mut p.s]).await?;
    let s = &p.s;
    let action = if s.kind == "credit_note" { "invoice.refund_recorded" } else { "invoice.payment_recorded" };
    ctx.audit_tx(&mut *tx, action, json!({ "invoice_id": s.id, "payment_id": p.id })).await?;
    if let Some(old) = p.replaced {
        crate::aml::forget(&mut *tx, ctx, old).await?;
        // As if it had been deleted first: the audit trail and webhook consumers see both changes.
        payment_removed(st, &mut *tx, ctx, s, old).await?;
    }
    queue_payments(st, &mut *tx, ctx, s, &[p.id], p.was_paid).await?;
    crate::aml::after_checked(tx, ctx, &p.movement).await
}

/// The trail and the webhook of a payment taken off `s`, in the transaction that saves it.
async fn payment_removed(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &Stored,
    pid: Uuid,
) -> AppResult<()> {
    ctx.audit_tx(&mut *tx, "invoice.payment_removed", json!({ "invoice_id": s.id, "payment_id": pid })).await?;
    let status = s.payment_status(&s.doc.totals());
    let data = json!({ "object": s.kind, "id": s.id, "number": s.number, "status": status, "payment_id": pid });
    crate::webhooks::emit_in(st, tx, ctx.id, "payment.deleted", &data).await
}

/// The accounts a member may record a payment into (B064), `(code, name)`: the company's bank accounts (not credit
/// cards, not archived; a payment provider's clearing account included), 1000 cash and its undeposited funds account.
pub async fn deposit_accounts(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, String)>> {
    let custom = crate::ledger::settings(st, ctx).await?.accounts;
    let mut out = crate::bank::deposit_codes(st, ctx).await?;
    out.push((crate::ledger::acct::CASH.into(), "Cash".into()));
    let undeposited = crate::ledger::role_code(&custom, crate::ledger::acct::UNDEPOSITED_FUNDS);
    out.extend(undeposited.map(|c| (c, "Undeposited funds".into())));
    Ok(out)
}

async fn deposit_accounts_route(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let list = deposit_accounts(&st, &ctx).await?;
    Ok(Json(json!(list.into_iter().map(|(code, name)| json!({ "code": code, "name": name })).collect::<Vec<_>>())))
}

/// One payment event per entry, one settlement event for the whole write, in the transaction that records them. A
/// receipt can pay an already settled invoice again (for example a second checkout on a retired payment link).
pub(crate) async fn queue_payments(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &Stored,
    payments: &[Uuid],
    was_paid: bool,
) -> AppResult<()> {
    for (event, data) in payment_events(s, payments, was_paid) {
        crate::webhooks::emit_in(st, &mut *tx, ctx.id, event, &data).await?;
    }
    Ok(())
}

fn payment_events(s: &Stored, payments: &[Uuid], was_paid: bool) -> Vec<(&'static str, Value)> {
    let Some(last) = payments.last() else { return Vec::new() };
    let status = s.payment_status(&s.doc.totals());
    let data = |payment: &Uuid| json!({ "object": s.kind, "id": s.id, "number": s.number, "status": status, "payment_id": payment });
    let mut events: Vec<_> = payments.iter().map(|p| ("payment.recorded", data(p))).collect();
    if s.kind == "invoice" {
        let event = match status {
            "paid" if !was_paid => "invoice.paid",
            "partial" => "invoice.partially_paid",
            _ => return events,
        };
        events.push((event, data(last)));
    }
    events
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ApplyIn {
    /// Defaults to the invoice the credit note corrects.
    pub invoice_id: Option<Uuid>,
    /// Defaults to as much as both documents allow.
    pub amount: Option<Decimal>,
    /// Defaults to today.
    pub date: Option<String>,
}

async fn apply(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ApplyIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(apply_credit(&st, &ctx, id, req).await?.to_json(None)))
}

/// Applies credit from an issued credit note to an open invoice of the same customer and currency:
/// the invoice balance and the credit left both fall by the amount; no money moves.
pub async fn apply_credit(st: &AppState, ctx: &CompanyCtx, id: Uuid, mut req: ApplyIn) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    // The invoice it corrects never changes once issued: read first, to lock both documents in one order.
    let peek = load(st, ctx, id).await?;
    req.invoice_id = req.invoice_id.or_else(|| peek.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id));
    let mut tx = ctx.begin(&st.db).await?;
    crate::orders::lock_invoices(&mut tx, ctx, &req.invoice_id.into_iter().chain([id]).collect::<Vec<_>>()).await?;
    let mut cn = load_in(&mut tx, ctx, id).await?;
    let (mut inv, stale) = settle_credit(st, &mut tx, ctx, &mut cn, req, false).await?;
    tx.commit().await?;
    touch_portals(st, ctx, &[&mut inv, &mut cn]).await;
    crate::payments::switch_off(st, ctx, stale).await;
    Ok(cn)
}

/// Applies credit note `cn` (as `tx` holds it) to an invoice and saves both in `tx`. Everything is checked before the
/// first write. Returns the invoice and the Stripe link it retired.
async fn settle_credit(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    cn: &mut Stored,
    req: ApplyIn,
    on_issue: bool,
) -> AppResult<(Stored, Option<String>)> {
    let id = cn.id;
    if !cn.issued() || cn.kind != "credit_note" {
        return Err(AppError::conflict("conflict", "Only issued credit notes can be applied"));
    }
    let target = req.invoice_id.ok_or_else(|| AppError::field("invoice_id", "required"))?;
    let mut inv = match load_in(&mut *tx, ctx, target).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(AppError::field("invoice_id", "invalid")),
        other => other?,
    };
    let (a, b) = (&inv.doc.input, &cn.doc.input);
    if !inv.issued()
        || inv.kind != "invoice"
        || a.currency != b.currency
        || !inv.doc.same_customer(&cn.doc)
        || !a.same_principal(b)
    {
        return Err(AppError::field("invoice_id", "invalid"));
    }
    let held = crate::payments::held_by_refunds(st, ctx, cn).await?;
    // Automatic settlement can only start once both documents exist, even for a future-dated sale.
    let date = if on_issue {
        a.issue_date.as_str().max(&b.issue_date).to_owned()
    } else {
        req.date.unwrap_or_else(|| today().to_string())
    };
    let day = v::parse_date(&date);
    let open = (cn.doc.totals().due - held).min(inv.doc.due_by(day.unwrap_or(Date::MIN)));
    let amount = round2(req.amount.unwrap_or(open));
    let mut e = Errors::default();
    match day {
        None => e.add("date", "invalid_date"),
        // As for a payment: a document brought over at a cut-over is settled after it (its opening balance
        // holds what came before), and neither side's opening settlement could be undone later.
        Some(d) if [&inv, &*cn].iter().any(|s| s.imported.is_some_and(|c| d <= c)) => e.add("date", "before_cutover"),
        Some(d) if [a, b].iter().any(|i| v::parse_date(&i.issue_date).is_some_and(|issued| d < issued)) => {
            e.add("date", "out_of_range");
        }
        Some(_) => {}
    }
    if amount <= Decimal::ZERO || amount > open {
        e.add("amount", "out_of_range");
    }
    e.finish()?;
    if let Some(d) = v::parse_date(&date) {
        crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?;
    }
    let pid = Uuid::now_v7();
    // At different exchange rates each side keeps the other's: the invoice books the difference (B063,
    // `ledger::applied_fx`).
    let (inv_rate, cn_rate) = (inv.doc.fx(), cn.doc.fx());
    let entry = |with: &Stored, rate: Decimal| Payment {
        id: pid,
        date: date.clone(),
        amount,
        method: "97".into(), // UNTDID 4461: clearing between partners
        reference: with.number.clone(),
        online: false,
        provider: None,
        applied_with: Some(with.id),
        account: None,
        rate: (inv_rate != cn_rate).then_some(rate),
        rate_missing: None,
        deposit: None,
        cheque: None,
        payout: None,
        reverse_settlement: false,
        voucher: None,
        voucher_balance: None,
    };
    let (for_inv, for_cn) = (entry(cn, cn_rate), entry(&inv, inv_rate));
    inv.doc.payments.push(for_inv);
    cn.doc.payments.push(for_cn);
    let stale = crate::payments::retire_stale_link(&mut inv);
    save_in(&mut *tx, ctx, &mut [&mut inv, &mut *cn]).await?;
    // Both entries have the same id. The credit settles the invoice once.
    queue_payments(st, &mut *tx, ctx, &inv, &[pid], false).await?;
    let details = json!({ "credit_note_id": id, "invoice_id": target, "payment_id": pid });
    ctx.audit_tx(tx, "invoice.credit_applied", details).await?;
    Ok((inv, stale))
}

async fn remove_payment(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, pid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(delete_payment(&st, &ctx, id, pid).await?.to_json(None)))
}

/// Remove a payment by hand, holding the same lease a bank match takes before checking its links.
pub async fn delete_payment(st: &AppState, ctx: &CompanyCtx, id: Uuid, pid: Uuid) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let lease = crate::bank::claim(st, pid).await?;
    let result = async {
        // Applied credit is one entry on two documents: both locked in one order.
        let other = load(st, ctx, id).await?.doc.payments.iter().find(|p| p.id == pid).and_then(|p| p.applied_with);
        let mut tx = ctx.begin(&st.db).await?;
        crate::orders::lock_invoices(&mut tx, ctx, &other.into_iter().chain([id]).collect::<Vec<_>>()).await?;
        let mut s = remove_payment_in(st, &mut tx, ctx, id, pid, false).await?;
        tx.commit().await?;
        touch_portals(st, ctx, &[&mut s]).await;
        Ok(s)
    }
    .await;
    lease.release().await;
    result
}

/// Takes payment `pid` off document `id` in the caller's transaction, with its trail. `undo`: a bank reset, which
/// holds the line's lease and removes the payment its own match created. After the commit the caller refreshes the
/// customer's portal (`touch_portals`).
pub(crate) async fn remove_payment_in(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    pid: Uuid,
    undo: bool,
) -> AppResult<Stored> {
    let mut s = load_in(&mut *tx, ctx, id).await?;
    let payment = s.doc.payments.iter().find(|p| p.id == pid).ok_or_else(AppError::not_found)?;
    // Money a payment provider took or gave back really moved: removed here, the next sync would record the
    // payment again under a new id, free of the refunds already made from it (docs/API.md "Online payments").
    if payment.online {
        return Err(AppError::conflict(
            "online_payment",
            "This was recorded from the payment provider; refund it through the provider instead",
        ));
    }
    // The cheque register recorded it: a bounce or a return there reverses it, keeping the cheque's history.
    if payment.cheque.is_some() {
        return Err(AppError::conflict("cheque_payment", "A cheque of the register is this payment: change it there"));
    }
    crate::marketplaces::ensure_not_settled(&payment.method, payment.reference.as_deref())?;
    // Moved transfers have no deposit. The sealed bank link owns them, including older matches.
    if payment.deposit.is_some() || (!undo && crate::bank::reconciled_payments(st, ctx).await?.contains(id, payment)) {
        return Err(AppError::conflict("payment_linked", "A bank line reconciled this payment: undo it there"));
    }
    let date = v::parse_date(&payment.date);
    // What was settled before a cut-over (on either document of applied credit) is part of the opening
    // balance, not a payment to undo.
    let opening = |doc: &Stored| {
        if doc.imported.is_some_and(|c| date.is_some_and(|d| d <= c)) {
            return Err(AppError::conflict(
                "opening_settlement",
                "This was settled before the move; it is part of the opening balance",
            ));
        }
        Ok(())
    };
    opening(&s)?;
    if let Some(d) = date {
        crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?; // closed books keep their payments
    }
    // A till's tender is also in its register's records (drawer, Z report): it is corrected by a POS refund.
    let pos: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pos_sales WHERE invoice_id = $1 AND company_id = $2)")
            .bind(id)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if pos {
        return Err(AppError::conflict("pos_payment", "A payment taken at the till is corrected with a POS refund"));
    }
    let removed = payment.applied_with;
    let gone = payment.clone();
    s.doc.payments.retain(|p| p.id != pid);
    crate::payments::ensure_refunds_covered(&s)?;
    // On the version saved: a dispute won recorded since the bank reset checked it would leave the charge paid twice.
    crate::bank::dispute_order(&s.doc.payments, &gone)?;
    // Applied credit is one entry on two documents: remove it from both.
    match removed {
        Some(other) => {
            let mut o = load_in(&mut *tx, ctx, other).await?;
            opening(&o)?;
            o.doc.payments.retain(|p| p.id != pid);
            crate::payments::ensure_refunds_covered(&o)?;
            save_in(&mut *tx, ctx, &mut [&mut s, &mut o]).await?;
        }
        None => save_in(&mut *tx, ctx, &mut [&mut s]).await?,
    }
    crate::aml::forget(&mut *tx, ctx, pid).await?;
    payment_removed(st, tx, ctx, &s, pid).await?;
    Ok(s)
}

#[derive(Deserialize)]
struct XmlQuery {
    record: Option<Uuid>,
}

async fn xml(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<XmlQuery>,
) -> AppResult<Response> {
    let s = load_any(&st, &ctx, id, false).await?;
    if !s.issued() {
        return Err(AppError::conflict("conflict", "Only issued documents have an e-invoice"));
    }
    if s.doc.b2c {
        return Err(not_einvoice());
    }
    let xml = match q.record {
        Some(record) => crate::einvoices::archived_xml(&st, &ctx, s.id, record).await?,
        None => crate::einvoices::xml(&st, &ctx, &s).await?,
    };
    let number = s.number.unwrap_or_default();
    let filename = crate::io::attachment(&match q.record {
        Some(record) => format!("{number}-{record}.xml"),
        None => format!("{number}.xml"),
    });
    Ok(([(header::CONTENT_TYPE, "application/xml".to_string()), (header::CONTENT_DISPOSITION, filename)], xml)
        .into_response())
}

/// B2C is outside e-invoicing (`pint_ae::consumer`): its documents have no XML and never reach the ASP.
pub(crate) fn not_einvoice() -> AppError {
    AppError::conflict("not_einvoice", "A sale to a consumer (B2C) is a simplified tax invoice, not an e-invoice")
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SubmitQuery {
    /// Send an excluded transaction all the same (MD 243/2025 Art. 4(3)).
    voluntary: bool,
}

pub async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<SubmitQuery>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let settings = load_asp(&st, &ctx).await?;
    if q.voluntary {
        let mut s = load_any(&st, &ctx, id, true).await?;
        if s.issued()
            && !s.doc.b2c
            && s.imported.is_none()
            && s.doc.raised_by_buyer.is_none()
            && s.doc.excluded().is_some()
        {
            crate::mandate::elect_voluntary(&st, &ctx, &mut s).await?;
            save(&st, &ctx, &mut s).await?;
            ctx.audit(&st.db, "einvoice.voluntary", json!({ "invoice_id": id })).await;
        }
    }
    Ok(Json(crate::einvoices::send(&st, &ctx, id, &settings).await?.to_json(None)))
}

async fn refresh(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let settings = load_asp(&st, &ctx).await?;
    Ok(Json(crate::einvoices::refresh(&st, &ctx, id, &settings).await?.to_json(None)))
}

// ---------------------------------------------------------------------------
// Dashboard and VAT report
// ---------------------------------------------------------------------------

/// +1 for invoices, -1 for credit notes: credit notes reduce revenue and output VAT.
fn sign(s: &Stored) -> Decimal {
    if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE }
}

async fn dashboard(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(dashboard_data(&st, &ctx).await?))
}

/// The day what is `open` fell due: an amount due on `due` is settled first, then the `releases` of its retention, the
/// oldest of them first (docs/SALES-ORDERS.md "Retention").
pub(crate) fn fell_due(due: Date, mut releases: Vec<(Date, Decimal)>, open: Decimal) -> Date {
    releases.sort();
    let (mut left, mut from) = (open, due);
    while left > Decimal::ZERO {
        let Some((date, amount)) = releases.pop() else { return due };
        (left, from) = (left - amount, date);
    }
    from.max(due)
}

/// What customers owe today: the open items of the aged receivables report (docs/STATEMENTS.md "Ageing"), so both add up
/// to the same. `credits` is what they are owed (credit notes, overpayments and advances not applied or refunded): the
/// report's total is `receivable` less `credits`. Without `books` a document in another currency is at its own rate, a
/// fils from what its settlements left.
pub(crate) fn receivables(all: &[Stored], books: Option<&crate::ledger::Books>, today: Date) -> Value {
    let mut items: Vec<statements::Item> =
        all.iter().filter_map(|s| statements::invoice_item(s, today, false, &[30, 60])).collect();
    if let Some(b) = books {
        statements::at_carrying(b, crate::ledger::acct::RECEIVABLES, today, &mut items);
    }
    let (owed, credits): (Vec<_>, Vec<_>) = items.iter().partition(|i| i.open > Decimal::ZERO);
    let mut aging = [round2(Decimal::ZERO); 4];
    owed.iter().for_each(|i| aging[i.bucket] += i.aed);
    json!({
        "receivable": aging.iter().sum::<Decimal>(),
        "credits": -credits.iter().map(|i| i.aed).sum::<Decimal>() + round2(Decimal::ZERO),
        "overdue": aging[1..].iter().sum::<Decimal>(),
        "overdue_count": owed.iter().filter(|i| i.bucket > 0).count(),
        "draft_count": all.iter().filter(|s| !s.issued()).count(),
        "aging": { "current": aging[0], "days_1_30": aging[1], "days_31_60": aging[2], "days_61_plus": aging[3] },
    })
}

/// What suppliers are owed today, from the aged payables report's open items: `credits` is what they owe back, `due_soon`
/// falls due within a week.
fn payables(expenses: &[crate::expenses::StoredExpense], books: Option<&crate::ledger::Books>, today: Date) -> Value {
    let mut items: Vec<statements::Item> =
        expenses.iter().filter_map(|e| statements::purchase_item(e, None, today, false, &[30, 60], false)).collect();
    if let Some(b) = books {
        statements::at_carrying(b, crate::ledger::acct::PAYABLES, today, &mut items);
    }
    let (owed, credits): (Vec<_>, Vec<_>) = items.iter().partition(|i| i.open > Decimal::ZERO);
    let zero = round2(Decimal::ZERO);
    let sum = |pick: &dyn Fn(&statements::Item) -> bool| {
        owed.iter().filter(|i| pick(i)).map(|i| i.aed).sum::<Decimal>() + zero
    };
    let week = today + Duration::days(7);
    let soon =
        |i: &statements::Item| i.due_date.as_deref().and_then(v::parse_date).is_some_and(|d| today <= d && d <= week);
    json!({
        "total": sum(&|_| true), "credits": zero - credits.iter().map(|i| i.aed).sum::<Decimal>(),
        "overdue": sum(&|i| i.bucket > 0), "overdue_count": owed.iter().filter(|i| i.bucket > 0).count(),
        "due_soon": sum(&soon),
    })
}

/// The dashboard: every figure is a report's of today. Revenue, expenses and profit are the profit and loss's, on the basis
/// the company reports on (`source: "books"`); a member who cannot open the books sees their sales and purchases by
/// date of supply or service period instead (`"documents"`).
pub async fn dashboard_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    use crate::ledger;
    let (all, customers, today) = (load_all(st, ctx).await?, customer_map(st, ctx).await?, today());
    let basis = ledger::settings(st, ctx).await?.basis;
    // Boxed: the books are loaded deep inside the assistant's and MCP's own futures.
    let books = match ctx.reaches(crate::access::Area::Accounting, false) {
        true => Some(Box::pin(ledger::Books::load(st, ctx)).await?),
        false => None,
    };
    let own = if books.is_some() { Vec::new() } else { crate::expenses::load_range(st, ctx, None, None).await? };
    let expenses = books.as_ref().map_or(&own[..], |b| b.expenses());
    let postings = books.as_ref().map(|b| b.postings(basis));
    let first = |d: Date| d.replace_day(1).expect("day 1 exists");
    let last = |d: Date| crate::payroll::month_bounds(d).1.min(today);
    // The last 12 months, oldest first; the last one runs to today.
    let mut months = vec![first(today)];
    while let Some(d) = months.last().filter(|_| months.len() < 12) {
        months.push(first(*d - Duration::days(1)));
    }
    months.reverse();
    let year = ledger::years(st, ctx).await?.start(today);
    let (mut sales, mut vat, mut costs) = (Vec::new(), Vec::new(), Vec::new());
    let mut by_customer: HashMap<Uuid, Decimal> = HashMap::new();
    let group = crate::vat_group::load(st, ctx).await?;
    for s in all.iter().filter(|s| s.issued() && s.imported.is_none() && !s.doc.input.agent()) {
        // Neither the previous app's books nor the principal's sale we billed as its agent (Decree-Law Art. 9(1)).
        let t = s.doc.totals();
        // As the VAT summary counts it (`vat_report`): on the day of supply, without the sales inside a VAT group. A
        // deemed supply still owes VAT (VAT Decree-Law Arts. 11, 37), as does an invoiced advance.
        let internal = || group.as_ref().is_some_and(|g| g.internal_sale(ctx.id, s));
        if let Some(day) = crate::filings::tax_date(s).filter(|_| crate::filings::in_returns(s) && !internal()) {
            vat.push((day, sign(s) * (t.tax_total_aed + t.margin_vat_aed)));
        }
        let Some(date) = ledger::booked_on(s) else { continue };
        for (day, earned) in ledger::earned_sales(s, &t, date) {
            let revenue = sign(s) * earned;
            sales.push((day, revenue));
            if let Some(id) = s.doc.input.customer_id.filter(|_| year <= day && day <= today) {
                *by_customer.entry(id).or_default() += revenue;
            }
        }
    }
    // A member's own purchases net of VAT, like revenue, by the day of supply. Supplier advances, assets and lease
    // settlements post to the balance sheet. Customs releases add no further goods.
    for e in &own {
        let d = &e.data;
        let balance_sheet = d.capitalize || d.lease_id.is_some() || d.category == "supplier_advance";
        if e.imported.is_some() || d.customs_release || balance_sheet {
            continue;
        }
        let Some(date) = d.supply_day() else { continue };
        let net = d.totals().net_aed;
        costs.extend(d.service_period().map_or_else(|| vec![(date, net)], |(a, b)| ledger::spread(net, a, b)));
    }
    let within = |list: &[(Date, Decimal)], from: Date, to: Date| {
        round2(list.iter().filter(|(d, _)| from <= *d && *d <= to).map(|x| x.1).sum::<Decimal>())
    };
    // Revenue, expenses and, from the books, profit before tax of `[from, to]`.
    let earned = |from: Date, to: Date| match books.as_ref().zip(postings.as_ref()) {
        Some((b, postings)) => {
            let pl = b.pl(postings, from, to, basis);
            let spent = pl.cost_of_sales + pl.operating_expenses;
            (round2(pl.revenue), round2(spent), Some(round2(pl.profit_before_tax)))
        }
        None => (within(&sales, from, to), within(&costs, from, to), None),
    };
    let monthly: Vec<Value> = months
        .iter()
        .map(|m| {
            let (revenue, expenses, profit) = earned(*m, last(*m));
            json!({ "month": m.to_string()[..7], "revenue": revenue, "expenses": expenses, "profit": profit,
                    "vat": within(&vat, *m, last(*m)) })
        })
        .collect();
    let (month, this_year) = (&monthly[11], earned(year, today));
    // The same days of last month, for the change since: a month that has just begun is not compared with a whole one.
    let before = months[10];
    let same_day = before.replace_day(today.day()).unwrap_or(months[11] - Duration::days(1));
    let previous = earned(before, same_day);
    let recent: Vec<Value> = all.iter().take(5).map(|s| s.summary(s.customer_name(&customers), today)).collect();
    let recent_expenses: Vec<Value> = expenses
        .iter()
        .filter(|e| v::parse_date(&e.data.date).is_some_and(|d| d >= months[0]))
        .take(5)
        .map(|e| json!({ "id": e.id, "date": e.data.date, "supplier_name": e.data.supplier_name, "category": e.data.category, "total": e.data.totals().total_aed }))
        .collect();
    let mut top: Vec<(Uuid, Decimal)> = by_customer.into_iter().filter(|(_, r)| *r > Decimal::ZERO).collect();
    top.sort_by_key(|a| std::cmp::Reverse(a.1));
    let top_customers: Vec<Value> = top
        .iter()
        .take(4)
        .filter_map(|(id, r)| customers.get(id).map(|c| json!({ "id": id, "name": c.data.name, "revenue": r })))
        .collect();
    let mut out = receivables(&all, books.as_ref(), today);
    out.as_object_mut().expect("object").extend([
        ("payable".into(), payables(expenses, books.as_ref(), today)),
        ("source".into(), json!(if books.is_some() { "books" } else { "documents" })),
        // The figures of the books leave out the salaries and advances this member may not see.
        ("payroll_hidden".into(), json!(books.is_some() && crate::payroll::hidden(st, ctx).await?)),
        ("revenue_month".into(), month["revenue"].clone()),
        ("expenses_month".into(), month["expenses"].clone()),
        ("profit_month".into(), month["profit"].clone()),
        ("vat_month".into(), month["vat"].clone()),
        ("revenue_year".into(), json!(this_year.0)),
        ("profit_year".into(), json!(this_year.2)),
        ("previous".into(), json!({ "revenue": previous.0, "expenses": previous.1 })),
        ("monthly".into(), json!(monthly)),
        ("top_customers".into(), json!(top_customers)),
        ("recent".into(), json!(recent)),
        ("recent_expenses".into(), json!(recent_expenses)),
        (
            "low_stock".into(),
            json!(if ctx.reaches(crate::access::Area::Inventory, false) {
                crate::inventory::low_stock_count(st, ctx).await?
            } else {
                0
            }),
        ),
    ]);
    Ok(out)
}

#[derive(Deserialize)]
struct Period {
    from: Option<String>,
    to: Option<String>,
}

async fn vat_report(State(st): State<AppState>, ctx: CompanyCtx, Query(p): Query<Period>) -> AppResult<Json<Value>> {
    let today = today();
    let from = match &p.from {
        Some(s) => v::parse_date(s).ok_or_else(|| AppError::field("from", "invalid_date"))?,
        None => today.replace_day(1).expect("day 1 exists"),
    };
    let to = match &p.to {
        Some(s) => v::parse_date(s).ok_or_else(|| AppError::field("to", "invalid_date"))?,
        None => today,
    };
    // An end before the start would read as a period with nothing in it.
    if to < from {
        return Err(AppError::field("to", "out_of_range"));
    }
    let profile = ctx.profile(&st.db).await?;
    let zero = round2(Decimal::ZERO);
    let categories = calc::CATEGORIES.into_iter().chain([calc::MARGIN]);
    let mut rows: Vec<(String, Option<Decimal>, Decimal, Decimal, u32)> =
        categories.map(|c| (c.to_string(), calc::display_rate(c), zero, zero, 0)).collect();
    // A summary may span the start or end of the destination reporting window.
    let split = crate::filings::ecommerce_dates(&st, &ctx).await?;
    let mut box1: std::collections::BTreeMap<String, (Decimal, Decimal)> = Default::default();
    let group = crate::vat_group::load(&st, &ctx).await?;
    let mut internal_vat = Vec::new();
    let documents = load_all(&st, &ctx).await?;
    // VAT due again on a bad debt recovered in the dates: box 1's VAT column too, without a value (Decree-Law Art. 64).
    for s in documents.iter().filter(|s| s.issued() && !s.doc.input.agent()) {
        if group.as_ref().is_some_and(|g| g.internal_sale(ctx.id, s)) {
            continue;
        }
        for e in s.doc.bad_debts().events.iter().filter(|e| !e.written_off && from <= e.date && e.date <= to) {
            let emirate = crate::filings::reporting_emirate(s, profile.address.emirate.as_deref(), split(e.date));
            box1.entry(emirate.to_string()).or_insert((zero, zero)).1 += e.vat;
            if let Some(row) = rows.iter_mut().find(|r| r.0 == "S") {
                (row.3, row.4) = (row.3 + e.vat, row.4 + 1);
            }
        }
    }
    // The documents of the VAT return (VAT 201), by their tax point: the date of supply when given.
    for s in documents.iter().filter(|s| s.issued() && crate::filings::in_returns(s)) {
        let Some(date) = crate::filings::tax_date(s) else { continue };
        if date < from || date > to {
            continue;
        }
        let fx = s.doc.fx();
        let t = s.doc.totals();
        if group.as_ref().is_some_and(|g| g.internal_sale(ctx.id, s)) {
            if !t.tax_total_aed.is_zero() || !t.margin_vat_aed.is_zero() {
                internal_vat.push(s.number.clone().unwrap_or_else(|| s.id.to_string()));
            }
            continue;
        }
        for b in t.breakdown {
            // Margin-scheme sales: the price less the VAT on the margins, and that VAT (FTA guide VATGPM1 6.2).
            let margin_vat = if b.category == calc::MARGIN { t.margin_vat_aed } else { zero };
            let (base, vat) =
                (sign(s) * (round2(b.taxable * fx) - margin_vat), sign(s) * (round2(b.tax * fx) + margin_vat));
            if let Some(row) = rows.iter_mut().find(|r| r.0 == b.category) {
                (row.2, row.3, row.4) = (row.2 + base, row.3 + vat, row.4 + 1);
            }
            if b.category == "S" || b.category == calc::MARGIN {
                let emirate = crate::filings::reporting_emirate(s, profile.address.emirate.as_deref(), split(date));
                let e = box1.entry(emirate.to_string()).or_insert((zero, zero));
                (e.0, e.1) = (e.0 + base, e.1 + vat);
            }
        }
    }
    let get = |cat: &str| rows.iter().find(|r| r.0 == cat).map(|r| (r.2, r.3)).unwrap_or((zero, zero));
    let ((s_base, s_vat), (n_base, n_vat)) = (get("S"), get(calc::MARGIN));
    let (s_base, s_vat) = (s_base + n_base, s_vat + n_vat);
    Ok(Json(json!({
        "from": from.to_string(), "to": to.to_string(), "emirate": profile.address.emirate,
        "internal_vat": internal_vat,
        "rows": rows.iter().filter(|r| r.4 > 0).map(|r| json!({
            "category": r.0, "rate": r.1, "taxable_aed": r.2, "tax_aed": r.3, "documents": r.4,
        })).collect::<Vec<_>>(),
        "totals": { "taxable_aed": rows.iter().map(|r| r.2).sum::<Decimal>(), "tax_aed": rows.iter().map(|r| r.3).sum::<Decimal>() },
        "boxes": {
            "box1_standard": { "taxable": s_base, "vat": s_vat },
            "box1_by_emirate": box1.iter().map(|(e, (t, v))| json!({ "emirate": e, "taxable": t, "vat": v })).collect::<Vec<_>>(),
            "box4_zero": get("Z").0, "box5_exempt": get("E").0, "out_of_scope": get("O").0, "reverse_charge": get("AE").0,
        },
    })))
}
