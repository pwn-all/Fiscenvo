//! Transfer Pricing Disclosure: transactions with Related Parties (CT Law Art. 35) and payments to
//! Connected Persons (Art. 36) in one Tax Period, grouped the way the return's disclosure schedules
//! ask for them (Art. 55(1); FTA guide CTGTXR1, Nov 2024, §9.3 and §16). Rules: docs/CORPORATE-TAX.md.
//!
//! The thresholds are published only in that FTA guide (an FTA Decision "to be published" is
//! announced in the Transfer Pricing guide CTGTP1 and was not found on 11 Dec 2026):
//! - the Related Party schedule is needed when all transactions with all Related Parties exceed
//!   AED 40m in the period; then every transaction type whose value with all Related Parties
//!   exceeds AED 4m is disclosed. Dividends are neither disclosed nor counted;
//! - the Connected Person schedule lists each Connected Person paid (or given benefits of) more than
//!   AED 500,000 in the period, "together with its Related Parties" (CTGTXR1 §9.3.9, §16.2): the parties tagged as
//!   its Related Parties are added to it, whatever the Related Party total.
//! - The Related Party total is tested on the values recorded and on the market values entered (§16.1: "recorded in the
//!   Financial Statements or at Market Value").
//!
//! Each schedule row can carry its transfer pricing method and arm's length (or Market) value with the evidence
//! ([`TpValue`]): the difference is an upward adjustment of taxable income, or a disclosed decrease
//! (Art. 34(1), CTP011), in the Tax Periods whose profit holds the cost or the income ([`Gaps`]). A master file and a local file are required above the thresholds of MD 97/2023 Art. 2(1)
//! ([`documentation_required`]); the local file covers only the parties of Art. 2(2)-(3) ([`in_local_file`]).
use std::collections::{BTreeMap, HashMap, HashSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

use crate::calc::round2;
use crate::expenses::StoredExpense;
use crate::invoices::Stored;
use crate::validate::{self as v, Errors};

pub const TOTAL_THRESHOLD: i64 = 40_000_000;
pub const TYPE_THRESHOLD: i64 = 4_000_000;
pub const CONNECTED_THRESHOLD: i64 = 500_000;
/// MD 97/2023 Art. 2(1)(b) and (a).
pub const MASTER_FILE_REVENUE: i64 = 200_000_000;
pub const MNE_GROUP_REVENUE: i64 = 3_150_000_000;
/// Transfer pricing methods (Art. 34(3)-(4); return field 16.1.6).
pub const METHODS: [&str; 6] = ["cup", "resale_price", "cost_plus", "tnmm", "profit_split", "other"];

/// Transaction types of the Related Party schedule (CTGTXR1 field 16.1.2), plus dividends, which
/// are kept apart because they are neither disclosed nor counted.
pub const TYPES: [&str; 8] =
    ["goods", "services", "intellectual_property", "interest", "assets", "liabilities", "other", "dividends"];

/// Why a counterparty is related or connected: Art. 35(1)(a)-(f) and Art. 36(2).
pub const BASES: [&str; 9] = [
    "family",
    "ownership",
    "control",
    "permanent_establishment",
    "partnership",
    "trust",
    "owner",
    "director",
    "related_to_owner_or_director",
];

/// A counterparty the company tagged. One party can be both (an owner holding 50% or more is a
/// Related Party and a Connected Person).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Party {
    pub id: Uuid,
    pub name: String,
    /// Invoices and credit notes to this customer belong to the party.
    pub customer_id: Option<Uuid>,
    /// Invoices to customers and expenses from suppliers with this TRN belong to the party.
    pub trn: Option<String>,
    /// Tax identification number abroad (form field 16.1.4 / 16.2.2).
    pub tin: Option<String>,
    /// Country of tax residence, ISO alpha-2 (field 16.1.3).
    pub country: String,
    pub related_party: bool,
    pub connected_person: bool,
    pub basis: String,
    /// The tagged parties that are its Related Parties: a Connected Person is tested together with them (CTGTXR1 §16.2).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related_parties: Vec<Uuid>,
    /// For the local file (MD 97/2023 Art. 2(2)(b)-(d)): an Exempt Person, a resident under Small Business Relief, a
    /// resident taxed at another rate (a Qualifying Free Zone Person); and (Art. 2(3)(b)-(c)) a natural person or a
    /// partner dealing as if independent, left out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub exempt: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sbr: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other_rate: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub independent: bool,
    /// MD 97/2023 Art. 2(3)(d). Tag the establishment separately from its head office.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub same_rate_uae_pe: bool,
}

// A registration number can belong to several parties in a VAT group.
// A tie is a document for review, never a choice based on the order of the tags.
fn unique<'a>(mut candidates: impl Iterator<Item = &'a Party>) -> Result<Option<&'a Party>, ()> {
    let first = candidates.next();
    if candidates.next().is_some() { Err(()) } else { Ok(first) }
}

fn sale_party<'a>(parties: &'a [Party], s: &Stored) -> Result<Option<&'a Party>, ()> {
    let Some(c) = &s.doc.customer else { return Ok(None) };
    if let Some(exact) = unique(parties.iter().filter(|p| p.customer_id == Some(c.id)))? {
        return Ok(Some(exact));
    }
    unique(parties.iter().filter(|p| p.trn.is_some() && p.trn == c.data.trn))
}

fn purchase_party<'a>(parties: &'a [Party], e: &StoredExpense) -> Result<Option<&'a Party>, ()> {
    let name_matches = |p: &&Party| e.data.supplier_name.trim().eq_ignore_ascii_case(p.name.trim());
    if let Some(trn) = &e.data.supplier_trn {
        let by_trn = parties.iter().filter(|p| p.trn.as_ref() == Some(trn));
        match unique(by_trn.clone()) {
            Ok(Some(p)) => return Ok(Some(p)),
            Err(()) => return unique(by_trn.filter(name_matches))?.map(Some).ok_or(()),
            Ok(None) => {}
        }
    }
    unique(parties.iter().filter(|p| p.is_purchase(e)))
}

impl Party {
    /// Expenses carry no supplier id: the TRN matches, else (one side has none) the exact supplier name.
    fn is_purchase(&self, e: &StoredExpense) -> bool {
        match (&self.trn, &e.data.supplier_trn) {
            (Some(ours), Some(theirs)) => ours == theirs,
            _ => e.data.supplier_name.trim().eq_ignore_ascii_case(self.name.trim()),
        }
    }
}

pub fn validate(parties: &mut [Party], e: &mut Errors) {
    if parties.len() > 500 {
        e.add("parties", "too_many");
    }
    let mut customers = std::collections::BTreeSet::new();
    let mut ids = std::collections::BTreeSet::new();
    for (i, p) in parties.iter_mut().enumerate() {
        if p.id.is_nil() {
            p.id = Uuid::now_v7();
        }
        if !ids.insert(p.id) {
            e.add(format!("parties.{i}.id"), "duplicate");
        }
        if p.customer_id.is_some_and(|id| !customers.insert(id)) {
            e.add(format!("parties.{i}.customer_id"), "duplicate");
        }
        p.trn = p.trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        p.country = p.country.to_ascii_uppercase();
        e.text(&format!("parties.{i}.name"), p.name.trim(), 1, 200);
        e.opt(&format!("parties.{i}.trn"), &p.trn, v::is_trn, "invalid_trn");
        e.opt_text(&format!("parties.{i}.tin"), &p.tin, 40);
        if !v::is_country(&p.country) || (p.same_rate_uae_pe && p.country == "AE") {
            e.add(format!("parties.{i}.country"), "invalid");
        }
        if !p.related_party && !p.connected_person {
            e.add(format!("parties.{i}.related_party"), "required");
        }
        if !BASES.contains(&p.basis.as_str()) {
            e.add(format!("parties.{i}.basis"), "invalid");
        }
    }
    for (i, p) in parties.iter_mut().enumerate() {
        p.related_parties.sort();
        p.related_parties.dedup();
        if p.related_parties.len() > 50 || p.related_parties.iter().any(|r| *r == p.id || !ids.contains(r)) {
            e.add(format!("parties.{i}.related_parties"), "invalid");
        }
    }
}

/// A transaction entered by hand: loans, interest or benefits booked by journal have no
/// counterparty in the books.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Manual {
    pub party: Uuid,
    #[serde(rename = "type")]
    pub kind: String,
    /// Income received from the party (else expenditure, a payment or a benefit given).
    pub income: bool,
    pub amount: Decimal,
    pub description: String,
}

pub fn validate_manual(lines: &[Manual], parties: &[Party], e: &mut Errors) {
    if lines.len() > 200 {
        e.add("tp_manual", "too_many");
    }
    for (i, l) in lines.iter().enumerate() {
        if !parties.iter().any(|p| p.id == l.party) {
            e.add(format!("tp_manual.{i}.party"), "invalid");
        }
        if !TYPES.contains(&l.kind.as_str()) {
            e.add(format!("tp_manual.{i}.type"), "invalid");
        }
        e.decimal(&format!("tp_manual.{i}.amount"), l.amount, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
        e.text(&format!("tp_manual.{i}.description"), l.description.trim(), 0, 200);
    }
}

/// One document (by type) or manual line with a tagged party, in AED net of VAT.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Txn {
    pub id: Option<Uuid>,
    pub party: Uuid,
    /// "invoice", "credit_note", "expense" or "manual".
    pub source: &'static str,
    pub reference: String,
    pub date: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub income: bool,
    pub amount: Decimal,
    /// It bought a fixed asset.
    #[serde(skip)]
    pub capital: bool,
    /// An advance: what bills of the same schedule took up of it. They count, `amount` is the rest.
    #[serde(skip)]
    pub billed: Vec<(Uuid, Decimal)>,
    /// "default" (from the line or expense), "document" (set by the user) or "manual".
    pub by: &'static str,
}

/// Type of a sale line or an expense when the user has not set one: goods for goods lines and
/// purchases booked as cost of sales, assets for capitalised purchases, services otherwise.
pub(crate) fn default_sale_type(item_type: &str) -> &'static str {
    if item_type == "G" { "goods" } else { "services" }
}

fn default_purchase_type(e: &StoredExpense) -> &'static str {
    if e.data.capitalize {
        "assets"
    } else if e.data.category == "cost_of_sales" {
        "goods"
    } else {
        "services"
    }
}

/// The type of a charge that belongs to no line of its document (delivery, say).
pub(crate) const STANDALONE_TYPE: &str = "services";

/// The document's charges less allowances, in AED, in VAT categories none of its lines has: transactions of their own
/// (`STANDALONE_TYPE`). The others are part of the lines of their category (IBG-20/21).
pub(crate) fn standalone_charges(s: &Stored, totals: &crate::calc::Totals) -> Decimal {
    let input = &s.doc.input;
    let mut changes = BTreeMap::<&str, Decimal>::new();
    for (a, t) in input.adjustments.iter().zip(&totals.adjustments).filter(|(a, _)| !a.on_behalf) {
        *changes.entry(&a.tax_category).or_default() += if a.charge { t.amount } else { -t.amount };
    }
    let has_lines = |category: &str| {
        let mut lines = input.lines.iter().zip(&totals.lines);
        lines.any(|(l, t)| l.is_supply() && l.tax_category == category && t.net > Decimal::ZERO)
    };
    changes.into_iter().filter(|(c, _)| !has_lines(c)).map(|(_, x)| round2(x * s.doc.fx())).sum()
}

/// CT Law Art. 34. Compare arm's length values with the consideration actually
/// booked. A header discount or charge is for its own VAT category (IBG-20/21).
fn sale_amounts<'a>(s: &Stored, override_kind: Option<&'a str>) -> BTreeMap<&'a str, Decimal> {
    let input = &s.doc.input;
    let totals = s.doc.totals();
    let mut amounts = BTreeMap::<_, Decimal>::new();
    let kind = |line: &crate::invoices::Line| override_kind.unwrap_or(default_sale_type(&line.item_type));
    for (line, t) in input.lines.iter().zip(&totals.lines) {
        if !line.retention && line.retention_of.is_none() {
            *amounts.entry(kind(line)).or_default() += t.net_aed - t.margin_vat_aed;
        }
    }
    if input.adjustments.is_empty() {
        return amounts;
    }
    let mut changes = BTreeMap::<_, Decimal>::new();
    for (a, t) in input.adjustments.iter().zip(&totals.adjustments).filter(|(a, _)| !a.on_behalf) {
        *changes.entry(&a.tax_category).or_default() += if a.charge { t.amount } else { -t.amount };
    }
    for (category, change) in changes {
        let mut weights = BTreeMap::<_, Decimal>::new();
        for (l, t) in input.lines.iter().zip(&totals.lines) {
            if l.is_supply() && &l.tax_category == category && t.net > Decimal::ZERO {
                *weights.entry(kind(l)).or_default() += t.net;
            }
        }
        let aed = round2(change * s.doc.fx());
        let parts = crate::assembly::shares(aed, &weights.values().copied().collect::<Vec<_>>());
        for (key, part) in weights.keys().zip(parts) {
            *amounts.entry(key).or_default() += part;
        }
    }
    let alone = standalone_charges(s, &totals);
    if !alone.is_zero() {
        *amounts.entry(override_kind.unwrap_or(STANDALONE_TYPE)).or_default() += alone;
    }
    // AED is rounded for the document as a whole. Leave any conversion
    // difference with the largest type, excluding charges collected for others.
    let rest = s.doc.booked_aed().0 - amounts.values().sum::<Decimal>();
    if let Some(largest) = amounts.values_mut().max_by_key(|x| x.abs()) {
        *largest += rest;
    }
    amounts
}

/// Transactions of the period's invoices, credit notes and expenses with tagged parties, plus the
/// manual lines. `overrides` sets the type of a whole document.
pub fn collect(
    parties: &[Party],
    invoices: &[Stored],
    expenses: &[StoredExpense],
    overrides: &BTreeMap<Uuid, String>,
    manual: &[Manual],
) -> Vec<Txn> {
    collect_checked(parties, invoices, expenses, overrides, manual).0
}

/// Also return the ids of documents whose counterparty needs confirmation.
pub(crate) fn collect_checked(
    parties: &[Party],
    invoices: &[Stored],
    expenses: &[StoredExpense],
    overrides: &BTreeMap<Uuid, String>,
    manual: &[Manual],
) -> (Vec<Txn>, Vec<Uuid>) {
    let mut ambiguous = Vec::new();
    let mut matched = |id, found| match found {
        Ok(p) => p,
        Err(()) => {
            ambiguous.push(id);
            None
        }
    };
    let mut out = Vec::new();
    // A disclosed agent's invoices are its principal's transactions (Decree-Law Art. 9(1)), not ours.
    for s in invoices.iter().filter(|s| !s.doc.input.agent()) {
        let Some(p) = matched(s.id, sale_party(parties, s)) else { continue };
        let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        for (kind, amount) in sale_amounts(s, overrides.get(&s.id).map(String::as_str)) {
            out.push(Txn {
                id: Some(s.id),
                party: p.id,
                source: if s.kind == "credit_note" { "credit_note" } else { "invoice" },
                reference: s.number.clone().unwrap_or_default(),
                date: Some(s.doc.input.supply_date.clone().unwrap_or_else(|| s.doc.input.issue_date.clone())),
                kind: kind.to_string(),
                income: true,
                amount: round2(sign * amount),
                capital: false,
                billed: Vec::new(),
                by: if overrides.contains_key(&s.id) { "document" } else { "default" },
            });
        }
    }
    // A release from customs suspension books only import VAT: its goods were counted when they arrived.
    let purchases: Vec<(&StoredExpense, &Party)> = expenses
        .iter()
        .filter(|e| !e.data.customs_release)
        .filter_map(|e| Some((e, matched(e.id, purchase_party(parties, e))?)))
        .collect();
    let here: HashSet<(Uuid, Uuid)> = purchases.iter().map(|(e, p)| (e.id, p.id)).collect();
    for (e, p) in purchases {
        let net = e.data.totals().net_aed;
        let billed = billed(e, net, |bill| here.contains(&(bill, p.id)));
        let kind = overrides.get(&e.id).cloned().unwrap_or_else(|| default_purchase_type(e).to_string());
        out.push(Txn {
            id: Some(e.id),
            party: p.id,
            source: "expense",
            reference: e.data.document_number.clone().unwrap_or_default(),
            date: Some(e.data.date.clone()),
            kind,
            income: false,
            amount: net - billed.iter().map(|x| x.1).sum::<Decimal>(),
            capital: e.data.capitalize,
            billed,
            by: if overrides.contains_key(&e.id) { "document" } else { "default" },
        });
    }
    out.extend(manual.iter().map(|m| Txn {
        id: None,
        party: m.party,
        source: "manual",
        reference: m.description.clone(),
        date: None,
        kind: m.kind.clone(),
        income: m.income,
        amount: round2(m.amount),
        capital: false,
        billed: Vec::new(),
        by: "manual",
    }));
    (out, ambiguous)
}

/// Of advance `e` (`net` in AED), what each bill `here` took up: the same payment is not counted twice.
fn billed(e: &StoredExpense, net: Decimal, here: impl Fn(Uuid) -> bool) -> Vec<(Uuid, Decimal)> {
    let total = e.payable_amount();
    if e.data.category != "supplier_advance" || total.is_zero() {
        return Vec::new();
    }
    let paid = e.data.paid().iter().filter_map(|p| Some((p.applied_with?, p.amount))).filter(|(id, _)| here(*id));
    let mut share = crate::calc::running_shares(net, total);
    paid.map(|(id, amount)| (id, share(amount))).collect()
}

/// Expenses whose Connected Person flag disagrees with the tags: flagged but from no tagged
/// Connected Person, and from a tagged Connected Person but not flagged.
pub fn flag_mismatches(parties: &[Party], expenses: &[StoredExpense]) -> (Vec<Uuid>, Vec<Uuid>) {
    let tagged = |e: &StoredExpense| matches!(purchase_party(parties, e), Ok(Some(p)) if p.connected_person);
    let untagged = expenses.iter().filter(|e| e.data.connected_person && !tagged(e)).map(|e| e.id).collect();
    let unflagged = expenses.iter().filter(|e| !e.data.connected_person && tagged(e)).map(|e| e.id).collect();
    (untagged, unflagged)
}

/// What a return records of one schedule row (CTGTXR1 16.1.6-16.1.9, 16.2.6-16.2.7), keyed `<party>:<type>` for a
/// Related Party row and `<party>:<type>:connected` for a Connected Person's.
/// The original `<party>:connected` key covers the person's payments together.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct TpValue {
    /// `METHODS`; "other" with its description (16.1.7).
    pub method: Option<String>,
    pub method_other: Option<String>,
    /// The arm's length value of the income and of the expenditure (16.1.8), or a Connected Person's Market Value of
    /// what was paid (16.2.6, in `market_expenditure`).
    pub market_income: Option<Decimal>,
    pub market_expenditure: Option<Decimal>,
    /// What supports it: a benchmarking study, quotes (text).
    pub evidence: Option<String>,
    /// Confirmation that the CTP011 evidence is held.
    pub downward_approved: bool,
    /// Confirmation that the seller of an asset bought below market value has the difference in its Taxable Income: only
    /// then does the buyer take it off (MD 134/2023 Art. 3(1)(b)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub seller_taxed: bool,
}

/// The key of a row's recorded value.
pub fn value_key(party: Uuid, kind: &str) -> String {
    format!("{party}:{kind}")
}

pub fn validate_values(values: &BTreeMap<String, Option<TpValue>>, parties: &[Party], e: &mut Errors) {
    if values.len() > 1000 {
        e.add("tp_values", "too_many");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    for (key, x) in values {
        let f = |name: &str| format!("tp_values.{key}.{name}");
        let ok = key.split_once(':').is_some_and(|(id, kind)| {
            id.parse::<Uuid>().is_ok_and(|id| parties.iter().any(|p| p.id == id))
                && (kind == "connected" || {
                    let payment = kind.strip_suffix(":connected").unwrap_or(kind);
                    TYPES.contains(&payment) && payment != "dividends"
                })
        });
        if !ok {
            e.add(format!("tp_values.{key}"), "invalid");
        }
        let Some(x) = x else { continue };
        if x.method.as_deref().is_some_and(|m| !METHODS.contains(&m)) {
            e.add(f("method"), "invalid");
        }
        e.opt_text(&f("method_other"), &x.method_other, 200);
        e.opt_text(&f("evidence"), &x.evidence, 300);
        for (name, v) in [("market_income", x.market_income), ("market_expenditure", x.market_expenditure)] {
            if let Some(v) = v {
                e.decimal(&f(name), v, Decimal::ZERO, max, 2);
            }
        }
    }
}

/// Related Party schedule line: one party and transaction type, income and expenditure apart.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Row {
    pub party: Uuid,
    #[serde(rename = "type")]
    pub kind: String,
    pub income: Decimal,
    pub expenditure: Decimal,
    /// The schedule is required and this type is above the per-type threshold.
    pub disclose: bool,
    /// What the return records for the row (left out while none, as before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<TpValue>,
    /// Adjustments the recorded values make: up (more taxable income) and down (only with the FTA's approval).
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub upward: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub downward: Decimal,
    /// Assets bought below market value: the difference not taken off without the confirmation `TpValue::seller_taxed`.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub unconfirmed: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ConnectedRow {
    pub party: Uuid,
    /// Field 16.2.5 separates different types of benefits for the same recipient.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Payments and benefits to the person in the period, its Related Parties' included.
    pub value: Decimal,
    pub disclose: bool,
    /// Of `value`, what went to the parties tagged as its Related Parties.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub related: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<TpValue>,
    /// Payment to this recipient (16.2.5), when the threshold also includes
    /// linked parties or other payment types. Absent for earlier returns which recorded only the aggregate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_payment: Option<Decimal>,
    /// Excess still to add after the same payment's Art. 34 adjustment (Art. 36(1), (5)).
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub upward: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Schedule {
    /// Keep the export identities and local file tests with the approved rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parties: Vec<Party>,
    pub rows: Vec<Row>,
    /// Value of all Related Party transactions per type (income and expenditure added up).
    pub by_type: BTreeMap<String, Decimal>,
    /// Value of all Related Party transactions, dividends left out.
    pub related_total: Decimal,
    pub related_required: bool,
    pub connected: Vec<ConnectedRow>,
    pub connected_required: bool,
    pub total_threshold: Decimal,
    pub type_threshold: Decimal,
    pub connected_threshold: Decimal,
    /// The same total at the market values recorded (the recorded value where there is none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_total_market: Option<Decimal>,
    /// Applied adjustments. downward_pending is the portion awaiting confirmation of evidence.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub upward: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub downward: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub downward_pending: Decimal,
    /// What the return's Taxable Income holds of the adjustments. Absent on returns approved when the whole difference
    /// of the period's documents was taxed at once: later periods add nothing for those documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
    /// The documents here whose cost or income the books recognise in a period before the one they are billed in: with an
    /// approved return they stay in its schedule, and out of the others (`filings::tp_inputs`). Absent on returns approved
    /// when a schedule held what was billed in its period and took the seller's tax on an asset for granted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub across: Option<Vec<Uuid>>,
}

/// The adjustments in a period's Taxable Income: of its own documents and of earlier ones, as far as its profit holds
/// their costs and income.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Applied {
    pub upward: Decimal,
    pub downward: Decimal,
}

impl Schedule {
    /// A person Art. 36(6) takes out of Clause 1 (`Profile::connected_limit_exempt`): what it pays a Connected Person is
    /// not limited to Market Value, so nothing is added back; the payments are still disclosed (16.2).
    pub fn without_connected_limit(&mut self) {
        for c in &mut self.connected {
            self.upward -= c.upward;
            c.upward = Decimal::ZERO;
        }
    }
}

/// Values are gross: a credit note reduces its own direction, and income and expenditure add up.
pub fn schedule(parties: &[Party], txns: &[Txn], values: &BTreeMap<String, TpValue>) -> Schedule {
    schedule_as(parties, txns, values, false)
}

/// `sellers_taxed`: taken as confirmed on every row (`TpValue::seller_taxed`), as returns approved before it was asked.
pub(crate) fn schedule_as(
    parties: &[Party],
    txns: &[Txn],
    values: &BTreeMap<String, TpValue>,
    sellers_taxed: bool,
) -> Schedule {
    let party = |id: Uuid| parties.iter().find(|p| p.id == id);
    let mut rows: BTreeMap<(Uuid, String), (Decimal, Decimal)> = BTreeMap::new();
    let mut paid = BTreeMap::<Uuid, BTreeMap<&str, Decimal>>::new();
    // An advance the bills took up whole is no payment of its own.
    for t in txns.iter().filter(|t| t.billed.is_empty() || !t.amount.is_zero()) {
        let Some(p) = party(t.party) else { continue };
        if p.related_party {
            let r = rows.entry((p.id, t.kind.clone())).or_default();
            if t.income { r.0 += t.amount } else { r.1 += t.amount }
        }
        // Dividends are not deductible (Art. 33(4)), so outside the Art. 36 market value test.
        if !t.income && t.kind != "dividends" {
            *paid.entry(p.id).or_default().entry(&t.kind).or_default() += t.amount;
        }
    }
    let zero = Decimal::ZERO;
    let assets: HashSet<(Uuid, &str)> = txns.iter().filter(|t| t.capital).map(|t| (t.party, t.kind.as_str())).collect();
    let mut by_type: BTreeMap<String, (Decimal, Decimal)> = BTreeMap::new();
    for ((p, kind), (i, x)) in &rows {
        let v = values.get(&value_key(*p, kind));
        let at = |recorded: Decimal, market: Option<Decimal>| market.unwrap_or(recorded.abs());
        let t = by_type.entry(kind.clone()).or_default();
        t.0 += i.abs() + x.abs();
        t.1 += at(*i, v.and_then(|v| v.market_income)) + at(*x, v.and_then(|v| v.market_expenditure));
    }
    let sum = |at: fn(&(Decimal, Decimal)) -> Decimal| -> Decimal {
        by_type.iter().filter(|(k, _)| *k != "dividends").map(|(_, v)| at(v)).sum()
    };
    let (related_total, at_market) = (sum(|v| v.0), sum(|v| v.1));
    let (total, per_type, cp) =
        (Decimal::from(TOTAL_THRESHOLD), Decimal::from(TYPE_THRESHOLD), Decimal::from(CONNECTED_THRESHOLD));
    let related_required = related_total > total || at_market > total;
    let (mut upward, mut downward, mut downward_pending) = (zero, zero, zero);
    let mut disallowed = BTreeMap::<(Uuid, String), Decimal>::new();
    let rows: Vec<Row> = rows
        .into_iter()
        .map(|((party, kind), (income, expenditure))| {
            let recorded = values.get(&value_key(party, &kind)).filter(|_| kind != "dividends").cloned();
            let gap = |market: Option<Decimal>, booked: Decimal| market.map_or(zero, |m| m - booked);
            let v = recorded.as_ref();
            let i = gap(v.and_then(|v| v.market_income), income);
            let x = gap(v.and_then(|v| v.market_expenditure), expenditure);
            // Income below its arm's length value and expenditure above it raise taxable income.
            let confirmed = sellers_taxed || v.is_some_and(|v| v.seller_taxed);
            let asset = kind == "assets" || assets.contains(&(party, kind.as_str()));
            let unconfirmed = if asset && !confirmed { x.max(zero) } else { zero };
            let (up, down) = (i.max(zero) + (-x).max(zero), (-i).max(zero) + x.max(zero) - unconfirmed);
            upward += up;
            disallowed.insert((party, kind.clone()), (-x).max(zero));
            downward += down;
            if !v.is_some_and(|v| v.downward_approved) {
                downward_pending += down;
            }
            let sizes = by_type[&kind];
            let disclose =
                down > zero || (related_required && kind != "dividends" && (sizes.0 > per_type || sizes.1 > per_type));
            Row {
                disclose,
                party,
                kind,
                income: round2(income),
                expenditure: round2(expenditure),
                recorded,
                upward: round2(up),
                downward: round2(down),
                unconfirmed: round2(unconfirmed),
            }
        })
        .collect();
    let mut connected = Vec::new();
    let total_paid = |id: &Uuid| -> Decimal { paid.get(id).into_iter().flat_map(|x| x.values()).sum() };
    for p in parties.iter().filter(|p| p.connected_person) {
        let own = total_paid(&p.id);
        let related: Decimal = p.related_parties.iter().filter(|r| **r != p.id).map(total_paid).sum();
        let value = own + related;
        if value.is_zero() {
            continue;
        }
        let payments = paid.get(&p.id);
        let combined = value_key(p.id, "connected");
        // Preserve an existing combined assessment until it is explicitly cleared.
        // Otherwise 16.2.5–7 tests each type separately. Only the threshold is pooled.
        let separate = payments.is_some_and(|types| {
            !values.contains_key(&combined)
                && (types.len() > 1 || types.keys().any(|k| values.contains_key(&format!("{}:{k}:connected", p.id))))
        });
        let mut line = |kind: Option<&str>, amount: Decimal, already: Decimal| {
            let key = kind.map_or_else(|| combined.clone(), |k| format!("{}:{k}:connected", p.id));
            let recorded = values.get(&key).cloned();
            // The same expense may already be partly disallowed under Art. 34.
            // Neither an income shortfall nor another payment offsets this excess.
            let up =
                recorded.as_ref().and_then(|v| v.market_expenditure).map_or(zero, |m| (amount - m - already).max(zero));
            upward += up;
            connected.push(ConnectedRow {
                party: p.id,
                kind: kind.map(str::to_owned),
                value: round2(value),
                own_payment: (amount != value).then(|| round2(amount)),
                disclose: value > cp,
                related: round2(related),
                recorded,
                upward: round2(up),
            });
        };
        let excess = |kind: &str| disallowed.get(&(p.id, kind.to_owned())).copied().unwrap_or_default();
        if let Some(types) = payments.filter(|_| separate) {
            for (&kind, &amount) in types {
                line(Some(kind), amount, excess(kind));
            }
        } else {
            let already = payments.into_iter().flat_map(|types| types.keys()).map(|k| excess(k)).sum();
            line(None, own, already);
        }
    }
    Schedule {
        parties: parties
            .iter()
            .filter(|p| rows.iter().any(|r| r.party == p.id) || connected.iter().any(|c| c.party == p.id))
            .cloned()
            .collect(),
        connected_required: connected.iter().any(|c| c.disclose),
        rows,
        by_type: by_type.into_iter().map(|(k, v)| (k, round2(v.0))).collect(),
        related_total: round2(related_total),
        related_required: related_required || downward > zero,
        connected,
        total_threshold: total,
        type_threshold: per_type,
        connected_threshold: cp,
        related_total_market: (at_market != related_total).then(|| round2(at_market)),
        upward: round2(upward),
        downward: round2(downward),
        downward_pending: round2(downward_pending),
        applied: None,
        across: None,
    }
}

/// A difference from the arm's length or Market Value, as an amount or as a share of what was booked: what raises
/// Taxable Income, what lowers it, and the change of revenue (signed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gap {
    pub up: Decimal,
    pub down: Decimal,
    pub revenue: Decimal,
    /// The share above market value an earlier return already taxed: only the rest is left for the tags.
    pub taxed: Decimal,
}

impl Gap {
    pub fn add(&mut self, share: &Gap, of: Decimal) {
        self.up += share.up * of;
        self.down += share.down * of;
        self.revenue += share.revenue * of;
    }
}

/// The recorded values as shares of each document, so that a period's adjustment is that share of what its profit and
/// loss holds of the document: the depreciation of an asset (MD 134/2023 Art. 3(1)), the months of a service, the part
/// paid on the cash basis. Art. 36(1) and Art. 34(1) limit what is deducted, so nothing is added before the deduction.
#[derive(Clone, Debug, Default)]
pub struct Gaps {
    /// Purchase → the share of its cost above (`up`) or below (`down`) market value.
    pub cost: HashMap<Uuid, Gap>,
    /// Those of a Connected Person who is no Related Party. Art. 36(1) limits what is deducted to market value, so every
    /// deduction of an asset loses the same share; MD 134/2023 Art. 3, which first excludes the whole of it until the
    /// book value is down to market value, is for transfers between Related Parties.
    pub limited: HashSet<Uuid>,
    /// Of an advance bills took up, by the bill (none: what no bill of its schedule took up): the share of that part. `cost`
    /// has the advance's whole payment, what a bill takes back of it has its own part's (`Gaps::taken_back`).
    pub advances: HashMap<(Uuid, Option<Uuid>), Gap>,
    /// Sale → the share its income is below (`up`) or above (`down`) market value.
    pub income: HashMap<Uuid, Gap>,
    /// Sale of several types → the share of each type's own income that brings it to market value (`Gap::revenue`).
    pub types: HashMap<Uuid, HashMap<String, Decimal>>,
    /// Amounts no document carries (manual lines, a row that nets to nothing): in their own period.
    pub at_once: Gap,
    /// The part of the user's own figure for payments to Connected Persons above Market Value that is about purchases, and
    /// their purchases.
    pub typed_excess: Decimal,
    pub connected: HashSet<Uuid>,
    /// Purchases a Tax Group eliminates: no payment to a Connected Person of the group's.
    pub internal: HashSet<Uuid>,
    /// The return was approved with the whole difference taxed at once and with each add-back on the whole cost.
    pub whole: bool,
}

impl Gaps {
    /// The share of the cost bill `by` takes back of advance `id`: what the payment counted for that part.
    pub fn taken_back(&self, id: Uuid, by: Uuid) -> Option<&Gap> {
        self.advances.get(&(id, Some(by))).or_else(|| self.advances.get(&(id, None))).or_else(|| self.cost.get(&id))
    }

    /// Adds the documents of earlier periods.
    pub fn extend(&mut self, earlier: &Gaps) {
        self.cost.extend(&earlier.cost);
        self.limited.extend(&earlier.limited);
        self.advances.extend(&earlier.advances);
        self.income.extend(&earlier.income);
        self.types.extend(earlier.types.iter().map(|(id, by)| (*id, by.clone())));
    }

    /// The same documents once a return has taxed their whole difference: nothing is left to add.
    pub fn taxed(mut self) -> Self {
        for g in self.cost.values_mut().chain(self.advances.values_mut()) {
            *g = Gap { taxed: g.up, ..Default::default() };
        }
        self.income.clear();
        self
    }

    /// The same values with the whole difference in the period of the documents.
    pub fn at_once(mut self, s: &Schedule) -> Self {
        self.cost.clear();
        self.limited.clear();
        self.advances.clear();
        for g in self.income.values_mut() {
            (g.up, g.down) = (Decimal::ZERO, Decimal::ZERO);
        }
        (self.at_once.up, self.at_once.down) = (s.upward, s.downward);
        self.whole = true;
        self
    }
}

/// The shares a schedule's rows put on the documents behind them. A cost above market value under both Art. 34 and
/// Art. 36 counts once: the Connected Person row holds only what the other leaves.
pub fn gaps(s: &Schedule, txns: &[Txn]) -> Gaps {
    let zero = Decimal::ZERO;
    let mut out = Gaps::default();
    let mut shares: HashMap<(Uuid, &str, bool), Gap> = HashMap::new();
    for r in &s.rows {
        let Some(v) = &r.recorded else { continue };
        for (income, market, booked) in
            [(true, v.market_income, r.income), (false, v.market_expenditure, r.expenditure)]
        {
            let Some(market) = market else { continue };
            let more = if income { market - booked } else { booked - market };
            // Directive 9/2026 clauses 1 and 3: financing principal is no revenue.
            let revenue = if income && r.kind != "liabilities" { more } else { zero };
            // Of a cost below market value, what the row took off (`Row::unconfirmed`).
            let earned = v.market_income.map_or(zero, |m| (r.income - m).max(zero));
            let taken = if income { r.downward } else { (r.downward - earned).max(zero) };
            let down = (-more).max(zero).min(taken);
            let gap = Gap { up: more.max(zero), down, revenue, taxed: zero };
            if booked > zero {
                shares.entry((r.party, &r.kind, income)).or_default().add(&gap, Decimal::ONE / booked);
            } else {
                out.at_once.add(&gap, Decimal::ONE);
            }
        }
    }
    let connected: HashMap<(Uuid, Option<&str>), Decimal> = s
        .connected
        .iter()
        .filter(|c| c.upward > zero)
        .map(|c| ((c.party, c.kind.as_deref()), c.upward / c.own_payment.unwrap_or(c.value)))
        .collect();
    // An invoice can hold several transaction types: its share is on all of its income.
    let mut documents: HashMap<(Uuid, bool), (Gap, Decimal)> = HashMap::new();
    for t in txns {
        let mut share = shares.get(&(t.party, t.kind.as_str(), t.income)).copied().unwrap_or_default();
        if !t.income && t.kind != "dividends" {
            let of = |kind| connected.get(&(t.party, kind)).copied().unwrap_or_default();
            share.up += of(None) + of(Some(t.kind.as_str()));
        }
        match t.id {
            None => out.at_once.add(&share, t.amount),
            Some(id) => {
                if t.income {
                    out.types.entry(id).or_default().insert(t.kind.clone(), share.revenue);
                }
                if !t.income && s.parties.iter().any(|p| p.id == t.party && !p.related_party) {
                    out.limited.insert(id);
                }
                let x = documents.entry((id, t.income)).or_default();
                x.0.add(&share, t.amount);
                x.1 += t.amount;
            }
        }
    }
    for ((id, income), (gap, booked)) in documents.into_iter().filter(|(_, (g, _))| *g != Gap::default()) {
        if booked.is_zero() {
            out.at_once.add(&gap, Decimal::ONE);
            continue;
        }
        let mut share = Gap::default();
        share.add(&gap, Decimal::ONE / booked);
        if income { &mut out.income } else { &mut out.cost }.insert(id, share);
    }
    out.types.retain(|id, by| by.len() > 1 && out.income.contains_key(id));
    // The cash basis deducts an advance before its bill: the part a bill took up has that bill's share.
    for t in txns.iter().filter(|t| !t.billed.is_empty()) {
        let Some(id) = t.id else { continue };
        let of = |id: &Uuid| out.cost.get(id).copied().unwrap_or_default();
        let whole = t.amount + t.billed.iter().map(|x| x.1).sum::<Decimal>();
        if whole.is_zero() {
            continue;
        }
        let mut share = Gap::default();
        for (from, amount) in t.billed.iter().chain([&(id, t.amount)]) {
            share.add(&of(from), *amount / whole);
            out.advances.insert((id, (*from != id).then_some(*from)), of(from));
        }
        if share != Gap::default() {
            out.cost.insert(id, share);
        }
    }
    out
}

/// The purchases paid to a Connected Person: flagged on the purchase or from a tagged one.
pub fn connected_purchases(parties: &[Party], expenses: &[StoredExpense]) -> HashSet<Uuid> {
    let tagged = |e: &StoredExpense| matches!(purchase_party(parties, e), Ok(Some(p)) if p.connected_person);
    expenses.iter().filter(|e| e.data.connected_person || tagged(e)).map(|e| e.id).collect()
}

/// MD 97/2023 Art. 2(1): a master file and a local file are kept when the period's revenue is AED 200m or more, or for
/// a member of a multinational group whose consolidated revenue is AED 3.15bn or more. Returns why.
pub fn documentation_required(
    revenue: Decimal,
    mne_member: bool,
    group_revenue: Option<Decimal>,
) -> Option<&'static str> {
    if revenue >= Decimal::from(MASTER_FILE_REVENUE) {
        Some("revenue")
    } else if mne_member && group_revenue.is_some_and(|g| g >= Decimal::from(MNE_GROUP_REVENUE)) {
        Some("mne_group")
    } else {
        None
    }
}

/// A party whose transactions the local file covers (MD 97/2023 Art. 2(2)-(3)): a non-resident, an Exempt Person, a
/// resident under Small Business Relief or taxed at another rate; never a natural person or partner dealing as if
/// independent. A resident taxed like the company is left out.
pub fn in_local_file(p: &Party) -> bool {
    !p.independent && !p.same_rate_uae_pe && (p.country != "AE" || p.exempt || p.sbr || p.other_rate)
}

/// The local file's transactions: the schedule's rows of the parties it covers, with what was recorded for them.
pub fn local_file(parties: &[Party], s: &Schedule) -> Schedule {
    let covered = |id: Uuid| parties.iter().find(|p| p.id == id).is_some_and(in_local_file);
    let mut out = s.clone();
    out.rows.retain(|r| covered(r.party) && r.kind != "dividends");
    out.connected.retain(|c| covered(c.party));
    out
}

/// The schedule as table rows for the CSV / XLSX / PDF export, with the party details the form asks for and what the
/// return recorded: method, arm's length or Market Value and the adjustments. `summary`: the thresholds below (not
/// for the local file).
pub fn table(
    parties: &[Party],
    s: &Schedule,
    start: Date,
    end: Date,
    summary: bool,
) -> (Vec<String>, Vec<Vec<String>>) {
    let header = [
        "Party",
        "Schedule",
        "Type",
        "Country",
        "TRN/TIN",
        "Income (AED)",
        "Expenditure (AED)",
        "Disclose",
        "TP method",
        "Arm's length / market value",
        "Upward adjustment",
        "Downward adjustment",
        "Evidence",
    ]
    .map(String::from)
    .to_vec();
    let who = |id: Uuid| parties.iter().find(|p| p.id == id).cloned().unwrap_or_default();
    let id_of = |p: &Party| p.trn.clone().or(p.tin.clone()).unwrap_or_default();
    let yes = |b: bool| if b { "yes" } else { "no" }.to_string();
    let amount = |d: Decimal| if d.is_zero() { String::new() } else { d.to_string() };
    let method = |v: &Option<TpValue>| {
        let v = v.as_ref();
        match (v.and_then(|v| v.method.clone()), v.and_then(|v| v.method_other.clone())) {
            (Some(m), Some(other)) if m == "other" => format!("other: {other}"),
            (m, _) => m.unwrap_or_default(),
        }
    };
    let market = |v: &Option<TpValue>| {
        let v = v.as_ref();
        [v.and_then(|v| v.market_income), v.and_then(|v| v.market_expenditure)]
            .iter()
            .flatten()
            .map(Decimal::to_string)
            .collect::<Vec<_>>()
            .join(" / ")
    };
    let evidence = |v: &Option<TpValue>| v.as_ref().and_then(|v| v.evidence.clone()).unwrap_or_default();
    let mut rows = vec![vec![format!("Tax Period {start} to {end}"), String::new()]];
    for r in &s.rows {
        let p = who(r.party);
        let confirmed = r.recorded.as_ref().is_some_and(|v| v.downward_approved);
        let down = if r.downward.is_zero() || confirmed {
            amount(r.downward)
        } else {
            format!("{} (evidence unconfirmed)", r.downward)
        };
        rows.push(vec![
            p.name.clone(),
            "Related Party (16.1)".into(),
            r.kind.clone(),
            p.country.clone(),
            id_of(&p),
            r.income.to_string(),
            r.expenditure.to_string(),
            yes(r.disclose),
            method(&r.recorded),
            market(&r.recorded),
            amount(r.upward),
            down,
            evidence(&r.recorded),
        ]);
    }
    for c in &s.connected {
        let p = who(c.party);
        rows.push(vec![
            p.name.clone(),
            "Connected Person (16.2)".into(),
            c.kind.clone().unwrap_or_else(|| "payment or benefit".into()),
            p.country.clone(),
            id_of(&p),
            String::new(),
            c.own_payment.unwrap_or(c.value).to_string(),
            yes(c.disclose),
            method(&c.recorded),
            market(&c.recorded),
            amount(c.upward),
            String::new(),
            evidence(&c.recorded),
        ]);
    }
    if !summary {
        return (header, rows);
    }
    // Summary lines: a label and one value in column `col`.
    let line = |label: String, col: usize, value: String| {
        let mut r = vec![String::new(); col + 1];
        (r[0], r[col]) = (label, value);
        r
    };
    rows.push(vec![]);
    rows.push(line("Related Party transactions (dividends excluded)".into(), 5, s.related_total.to_string()));
    if let Some(m) = s.related_total_market {
        rows.push(line("The same at arm's length / market value".into(), 9, m.to_string()));
    }
    let label = format!("Related Party schedule required (above AED {} or a decrease)", s.total_threshold);
    rows.push(line(label, 7, yes(s.related_required)));
    let label = format!("Connected Person schedule required (one person above AED {})", s.connected_threshold);
    rows.push(line(label, 7, yes(s.connected_required)));
    if !(s.upward.is_zero() && s.downward.is_zero() && s.downward_pending.is_zero()) {
        rows.push(line("Upward adjustments of the period's documents".into(), 10, s.upward.to_string()));
        rows.push(line("Downward adjustments of the period's documents".into(), 11, s.downward.to_string()));
        rows.push(line("Decreases with evidence unconfirmed".into(), 11, s.downward_pending.to_string()));
    }
    if let Some(a) = s.applied.as_ref().filter(|a| !(a.upward.is_zero() && a.downward.is_zero())) {
        let label = "In this period's taxable income, with documents of earlier periods";
        let mut r = line(label.into(), 11, a.downward.to_string());
        r[10] = a.upward.to_string();
        rows.push(r);
    }
    (header, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn party(rp: bool, cp: bool) -> Party {
        Party {
            id: Uuid::now_v7(),
            name: "P".into(),
            country: "AE".into(),
            related_party: rp,
            connected_person: cp,
            basis: "ownership".into(),
            ..Default::default()
        }
    }

    /// An invoice of 300 in services (market value 450: half more) and 700 in goods (at market value) is 15% short on all
    /// of its 1,000. A purchase of 1,000 worth 900 to the related party and 600 to the owner is 10% and 30% above, and one
    /// worth 1,200 is 20% below. A manual line has no document.
    #[test]
    fn recorded_values_are_shares_of_the_documents() {
        let p = party(true, true);
        let seller = party(true, false);
        let (sale, bill, cheap) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let of = |id: Uuid, t: Txn| Txn { id: Some(id), ..t };
        let txns = [
            of(sale, txn(&p, "services", true, "300")),
            of(sale, txn(&p, "goods", true, "700")),
            of(bill, txn(&p, "services", false, "1000")),
            of(cheap, txn(&seller, "assets", false, "1000")),
            txn(&seller, "interest", false, "200"),
        ];
        let income = |x: &str| TpValue { market_income: Some(d(x)), ..Default::default() };
        let cost = |x: &str| TpValue { market_expenditure: Some(d(x)), ..Default::default() };
        let values = BTreeMap::from([
            (value_key(p.id, "services"), TpValue { market_expenditure: Some(d("900")), ..income("450") }),
            (value_key(p.id, "goods"), income("700")),
            (format!("{}:connected", p.id), cost("600")),
            (value_key(seller.id, "assets"), TpValue { seller_taxed: true, ..cost("1200") }),
            (value_key(seller.id, "interest"), cost("150")),
        ]);
        let g = gaps(&schedule(&[p, seller], &txns, &values), &txns);
        let share = |g: &Gap| (round2(g.up), round2(g.down), round2(g.revenue));
        assert_eq!(share(&g.income[&sale]), (d("0.15"), d("0"), d("0.15")));
        assert_eq!(share(&g.cost[&bill]), (d("0.40"), d("0"), d("0")));
        assert_eq!(share(&g.cost[&cheap]), (d("0"), d("0.20"), d("0")));
        assert_eq!(share(&g.at_once), (d("50"), d("0"), d("0")));
        assert!(g.limited.is_empty(), "both are Related Parties");
    }

    /// An asset bought for 1,000 worth 1,250 (MD 134/2023 Art. 3(1)(b)): nothing is taken off until the seller's tax on the
    /// 250 is confirmed, whatever type the purchase has; goods need no such confirmation. A return approved before it was
    /// asked keeps its decrease, and so do the shares later periods read from it.
    #[test]
    fn an_asset_below_market_value_needs_the_sellers_tax() {
        let seller = party(true, false);
        let bill = Uuid::now_v7();
        for (kind, capital) in [("assets", false), ("intellectual_property", true)] {
            let txns = [Txn { id: Some(bill), capital, ..txn(&seller, kind, false, "1000") }];
            let worth = |seller_taxed| {
                let v = TpValue { market_expenditure: Some(d("1250")), seller_taxed, ..Default::default() };
                BTreeMap::from([(value_key(seller.id, kind), v)])
            };
            let parties = std::slice::from_ref(&seller);
            let s = schedule(parties, &txns, &worth(false));
            assert_eq!((s.rows[0].downward, s.rows[0].unconfirmed, s.downward), (d("0"), d("250"), d("0")), "{kind}");
            assert!(gaps(&s, &txns).cost.is_empty(), "{kind}");
            for s in [schedule(parties, &txns, &worth(true)), schedule_as(parties, &txns, &worth(false), true)] {
                assert_eq!((s.rows[0].downward, s.rows[0].unconfirmed, s.downward), (d("250"), d("0"), d("250")));
                assert_eq!(gaps(&s, &txns).cost[&bill].down, d("0.25"), "{kind}");
            }
        }
        // The decrease of the income on the same row does not stand for the cost's.
        let txns = [
            Txn { id: Some(bill), capital: true, ..txn(&seller, "assets", false, "1000") },
            txn(&seller, "assets", true, "1000"),
        ];
        let v = TpValue { market_expenditure: Some(d("1250")), market_income: Some(d("700")), ..Default::default() };
        let s = schedule(std::slice::from_ref(&seller), &txns, &BTreeMap::from([(value_key(seller.id, "assets"), v)]));
        let g = gaps(&s, &txns);
        assert_eq!((s.downward, g.at_once.down, g.cost.is_empty()), (d("300"), d("300"), true));
    }

    /// The director is a Connected Person only: his purchases are marked for Art. 36; the owner's, a Related Party too, not.
    #[test]
    fn a_connected_persons_purchases_keep_their_origin() {
        let (director, owner) = (party(false, true), party(true, true));
        let (his, hers) = (Uuid::now_v7(), Uuid::now_v7());
        let txns = [
            Txn { id: Some(his), capital: true, ..txn(&director, "assets", false, "1000") },
            Txn { id: Some(hers), capital: true, ..txn(&owner, "assets", false, "1000") },
        ];
        let v = || TpValue { market_expenditure: Some(d("600")), ..Default::default() };
        let values =
            BTreeMap::from([(format!("{}:connected", director.id), v()), (format!("{}:connected", owner.id), v())]);
        let g = gaps(&schedule(&[director, owner], &txns, &values), &txns);
        assert_eq!((g.cost[&his].up, g.cost[&hers].up), (d("0.4"), d("0.4")));
        assert_eq!(g.limited, HashSet::from([his]));
        let mut later = Gaps::default();
        later.extend(&g.taxed());
        assert_eq!((later.limited, later.cost[&his].taxed), (HashSet::from([his]), d("0.4")));
    }

    /// An advance of 400 of which a bill of 300 in goods took up 300: the person was paid 400, not 700. Worth 240, the
    /// bill is 20% above market value; the 100 left, worth 70, are 30% above. Deducted when it is paid, the advance is
    /// (300 x 20% + 100 x 30%) / 400 = 22.5% above. Taken up whole, it makes no row.
    #[test]
    fn an_advance_counts_for_what_no_bill_took_up() {
        let director = party(false, true);
        let (bill, advance) = (Uuid::now_v7(), Uuid::now_v7());
        let txns = |rest: &str| {
            [
                Txn { id: Some(bill), ..txn(&director, "goods", false, "300") },
                Txn { id: Some(advance), billed: vec![(bill, d("300"))], ..txn(&director, "services", false, rest) },
            ]
        };
        let worth = |x: &str| TpValue { market_expenditure: Some(d(x)), ..Default::default() };
        let key = |kind: &str| format!("{}:{kind}", director.id);
        let share = |g: &Gaps, id: &Uuid| g.cost[id].up.round_dp(6);
        let parties = std::slice::from_ref(&director);
        let values = BTreeMap::from([(key("goods:connected"), worth("240")), (key("services:connected"), worth("70"))]);
        let s = schedule(parties, &txns("100"), &values);
        assert_eq!((s.connected.len(), s.connected[0].value, s.upward), (2, d("400"), d("90")));
        let g = gaps(&s, &txns("100"));
        assert_eq!((share(&g, &bill), share(&g, &advance)), (d("0.2"), d("0.225")));
        // Each bill takes back what its part was counted at: this one 20%, one of a later year the advance's own 30%.
        let back = |by| g.taken_back(advance, by).unwrap().up.round_dp(6);
        assert_eq!((back(bill), back(Uuid::now_v7())), (d("0.2"), d("0.3")));

        let s = schedule(parties, &txns("0"), &BTreeMap::from([(key("connected"), worth("240"))]));
        assert_eq!((s.connected.len(), s.connected[0].value, s.upward), (1, d("300"), d("60")));
        let g = gaps(&s, &txns("0"));
        assert_eq!((share(&g, &bill), share(&g, &advance)), (d("0.2"), d("0.2")));
    }

    fn txn(p: &Party, kind: &str, income: bool, amount: &str) -> Txn {
        Txn {
            id: None,
            party: p.id,
            source: "manual",
            reference: String::new(),
            date: None,
            kind: kind.into(),
            income,
            amount: d(amount),
            capital: false,
            billed: Vec::new(),
            by: "manual",
        }
    }

    /// Worked example: AED 40m exactly is not above the threshold; one dirham more is, and then only
    /// the types above AED 4m are disclosed. Dividends never count.
    #[test]
    fn related_party_thresholds_at_the_edges() {
        let (a, b) = (party(true, false), party(true, false));
        let mut txns = vec![
            txn(&a, "goods", true, "30000000"),
            txn(&b, "services", false, "6000000"),
            txn(&a, "interest", false, "4000000"),
            txn(&b, "dividends", true, "9000000"),
        ];
        let s = schedule(&[a.clone(), b.clone()], &txns, &BTreeMap::new());
        assert_eq!((s.related_total, s.related_required), (d("40000000.00"), false));
        assert!(s.rows.iter().all(|r| !r.disclose));

        txns.push(txn(&b, "goods", false, "0.01"));
        let s = schedule(&[a.clone(), b.clone()], &txns, &BTreeMap::new());
        assert!(s.related_required);
        // Goods (30m + 0.01) and services (6m) are above 4m; interest is exactly 4m; dividends never.
        let row = |p: &Party, k: &str| s.rows.iter().find(|r| r.party == p.id && r.kind == k).unwrap().disclose;
        assert!(row(&a, "goods") && row(&b, "goods") && row(&b, "services"));
        assert!(!row(&a, "interest") && !row(&b, "dividends"));
        assert_eq!(s.by_type["goods"], d("30000000.01"));
    }

    #[test]
    fn connected_persons_are_tested_one_by_one() {
        let (director, owner) = (party(false, true), party(true, true));
        let txns = vec![
            txn(&director, "services", false, "500000"),
            txn(&director, "services", true, "900000"), // income from the person is not a payment
            txn(&owner, "other", false, "300000"),
            txn(&owner, "services", false, "200000.01"),
            txn(&director, "dividends", false, "1"), // not a deductible payment (CTL Art. 33(4), 36(1))
        ];
        let s = schedule(&[director.clone(), owner.clone()], &txns, &BTreeMap::new());
        let value = |p: &Party| s.connected.iter().find(|c| c.party == p.id).unwrap().clone();
        assert_eq!((value(&director).value, value(&director).disclose), (d("500000.00"), false));
        assert_eq!((value(&owner).value, value(&owner).disclose), (d("500000.01"), true));
        assert!(s.connected_required);
        // The owner is also a Related Party; the director is not.
        assert!(s.rows.iter().all(|r| r.party == owner.id));
        assert!(!s.related_required);
    }

    /// Sales count as booked: a margin sale less the VAT on its margin; an agent's sale is its principal's.
    #[test]
    fn margin_and_agent_sales_as_booked() {
        use crate::customers::{Customer, CustomerData};
        use crate::invoices::{InvoiceDoc, InvoiceInput, Line};
        let mut p = party(true, false);
        let customer = Customer {
            id: Uuid::now_v7(),
            data: CustomerData::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        p.customer_id = Some(customer.id);
        let sale = |flags: &str| Stored {
            id: Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: None,
            doc: InvoiceDoc {
                input: InvoiceInput {
                    transaction_flags: flags.into(),
                    lines: vec![Line {
                        description: "Used car".into(),
                        item_type: "G".into(),
                        quantity: Decimal::ONE,
                        unit_code: "H87".into(),
                        unit_price: d("21000"),
                        tax_category: "N".into(),
                        purchase_price: Some(d("0")),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                customer: Some(customer.clone()),
                ..Default::default()
            },
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let txns = collect(std::slice::from_ref(&p), &[sale("00100000"), sale("00000100")], &[], &BTreeMap::new(), &[]);
        assert_eq!(txns.iter().map(|t| t.amount).collect::<Vec<_>>(), [d("20000.00")], "21,000 less 1,000 margin VAT");
    }

    #[test]
    fn a_different_trn_is_another_supplier() {
        let mut p = party(true, false);
        p.trn = Some("100123456700003".into());
        let bill = |name: &str, trn: Option<&str>| StoredExpense {
            id: Uuid::now_v7(),
            data: crate::expenses::ExpenseData {
                supplier_name: name.into(),
                supplier_trn: trn.map(String::from),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
            deferral: None,
            rules_from: None,
        };
        assert!(p.is_purchase(&bill("Other name", Some("100123456700003"))));
        assert!(p.is_purchase(&bill(" p ", None)), "no TRN on the bill: the exact name decides");
        assert!(!p.is_purchase(&bill("P", Some("100765432100003"))), "same name, another TRN");

        // Goods into a customs suspension, then their release: one purchase of AED 10,000.
        let import = |release: bool| {
            let mut e = bill("Other name", Some("100123456700003"));
            e.data.treatment = "import_goods".into();
            e.data.customs = if release { "paid_at_customs" } else { "suspended" }.into();
            e.data.customs_release = release;
            e.data.net_amount = d("10000");
            e
        };
        let txns = collect(std::slice::from_ref(&p), &[], &[import(false), import(true)], &BTreeMap::new(), &[]);
        assert_eq!(txns.iter().map(|t| t.amount).collect::<Vec<_>>(), [d("10000.00")]);
    }

    /// A Connected Person is tested together with its Related Parties (CTGTXR1 §16.2): a director and the company he
    /// owns are paid 300,000 each: linked, 600,000 is above AED 500,000; either alone is not.
    #[test]
    fn connected_person_with_its_related_parties() {
        let mut director = party(false, true);
        director.basis = "director".into();
        let mut his_company = party(false, true);
        his_company.basis = "related_to_owner_or_director".into();
        let txns = vec![txn(&director, "services", false, "300000"), txn(&his_company, "services", false, "300000")];
        let alone = schedule(&[director.clone(), his_company.clone()], &txns, &BTreeMap::new());
        assert!(!alone.connected_required && alone.connected.iter().all(|c| !c.disclose));
        director.related_parties = vec![his_company.id];
        let s = schedule(&[director.clone(), his_company.clone()], &txns, &BTreeMap::new());
        let row = s.connected.iter().find(|c| c.party == director.id).unwrap();
        assert_eq!((row.value, row.related, row.disclose), (d("600000.00"), d("300000.00"), true));
        assert!(s.connected_required);
        // Links are checked: to a tagged party other than itself.
        let mut e = Errors::default();
        let mut bad = vec![Party { related_parties: vec![Uuid::now_v7()], ..director.clone() }];
        validate(&mut bad, &mut e);
        assert_eq!(e.0, [("parties.0.related_parties".to_string(), "invalid")]);
    }

    /// Recorded transactions of 39m with an arm's length value of 41m require the schedule (CTGTXR1 §16.1: "recorded
    /// ... or at Market Value"); the 2m is an upward adjustment. Goods bought for 1m worth 1.2m at arm's length are a
    /// downward one, disclosed regardless of the thresholds.
    #[test]
    fn market_values_and_adjustments() {
        let rp = party(true, false);
        let txns = vec![txn(&rp, "services", true, "39000000"), txn(&rp, "goods", false, "1000000")];
        let none = schedule(std::slice::from_ref(&rp), &txns, &BTreeMap::new());
        assert!(!none.related_required && none.related_total_market.is_none());
        let mut values = BTreeMap::from([
            (
                value_key(rp.id, "services"),
                TpValue { method: Some("cup".into()), market_income: Some(d("41000000")), ..Default::default() },
            ),
            (
                value_key(rp.id, "goods"),
                TpValue {
                    method: Some("cost_plus".into()),
                    market_expenditure: Some(d("1200000")),
                    ..Default::default()
                },
            ),
        ]);
        let s = schedule(std::slice::from_ref(&rp), &txns, &values);
        assert_eq!(
            (s.related_total, s.related_total_market, s.related_required),
            (d("40000000.00"), Some(d("42200000.00")), true)
        );
        assert_eq!((s.upward, s.downward, s.downward_pending), (d("2000000.00"), d("200000.00"), d("200000.00")));
        let goods = s.rows.iter().find(|r| r.kind == "goods").unwrap();
        assert_eq!((goods.upward, goods.downward), (d("0.00"), d("200000.00")));
        assert!(goods.disclose);
        let small = schedule(std::slice::from_ref(&rp), &txns[1..], &values);
        assert!(small.related_required && small.rows[0].disclose);
        assert_eq!(small.downward, d("200000"));
        values.get_mut(&value_key(rp.id, "goods")).unwrap().downward_approved = true;
        let s = schedule(std::slice::from_ref(&rp), &txns, &values);
        assert_eq!((s.downward, s.downward_pending), (d("200000.00"), d("0.00")));
        // A Connected Person paid 600,000 for services worth 450,000: 150,000 is added back (Art. 36(1)).
        let cp = party(false, true);
        let txns = vec![txn(&cp, "services", false, "600000")];
        let values = BTreeMap::from([(
            value_key(cp.id, "connected"),
            TpValue { market_expenditure: Some(d("450000")), ..Default::default() },
        )]);
        let s = schedule(std::slice::from_ref(&cp), &txns, &values);
        assert_eq!((s.connected[0].upward, s.upward), (d("150000.00"), d("150000.00")));
        let (header, rows) = table(
            std::slice::from_ref(&cp),
            &s,
            time::macros::date!(2026 - 01 - 01),
            time::macros::date!(2026 - 12 - 31),
            true,
        );
        assert_eq!(rows[1][header.iter().position(|h| h == "Upward adjustment").unwrap()], "150000.00");
    }

    /// MD 97/2023 Art. 2: revenue of 199,999,999.99 needs no master and local file, 200,000,000 does, and so does a
    /// member of a group with AED 3.15bn of consolidated revenue. The local file leaves out a resident party taxed like
    /// the company and keeps a non-resident one.
    #[test]
    fn master_and_local_file() {
        assert_eq!(documentation_required(d("199999999.99"), false, None), None);
        assert_eq!(documentation_required(d("200000000"), false, None), Some("revenue"));
        assert_eq!(documentation_required(d("1"), true, Some(d("3149999999.99"))), None);
        assert_eq!(documentation_required(d("1"), true, Some(d("3150000000"))), Some("mne_group"));
        assert_eq!(documentation_required(d("1"), false, Some(d("9000000000"))), None, "not a group member");
        let resident = party(true, false);
        let mut abroad = party(true, false);
        abroad.country = "IN".into();
        let branch = Party { id: Uuid::now_v7(), same_rate_uae_pe: true, ..abroad.clone() };
        let free_zone = Party { other_rate: true, ..party(true, false) };
        let txns = vec![
            txn(&resident, "services", true, "1000"),
            txn(&abroad, "services", true, "2000"),
            txn(&branch, "services", false, "2000000"),
            txn(&free_zone, "goods", false, "3000"),
        ];
        let parties = [resident.clone(), abroad.clone(), free_zone.clone(), branch.clone()];
        let local = local_file(&parties, &schedule(&parties, &txns, &BTreeMap::new()));
        let covered: Vec<Uuid> = local.rows.iter().map(|r| r.party).collect();
        assert!(!covered.contains(&branch.id));
        assert!(!covered.contains(&resident.id) && covered.contains(&abroad.id) && covered.contains(&free_zone.id));
        assert!(!in_local_file(&Party { independent: true, ..abroad }), "a natural person dealing as if independent");
    }
}
