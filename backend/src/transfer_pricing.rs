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
//!   AED 500,000 in the period, whatever the Related Party total.
use std::collections::BTreeMap;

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
}

impl Party {
    fn is_sale(&self, s: &Stored) -> bool {
        let c = s.doc.customer.as_ref();
        c.is_some_and(|c| Some(c.id) == self.customer_id)
            || self.trn.is_some() && c.and_then(|c| c.data.trn.as_ref()) == self.trn.as_ref()
    }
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
    for (i, p) in parties.iter_mut().enumerate() {
        if p.id.is_nil() {
            p.id = Uuid::now_v7();
        }
        p.trn = p.trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        p.country = p.country.to_ascii_uppercase();
        e.text(&format!("parties.{i}.name"), p.name.trim(), 1, 200);
        e.opt(&format!("parties.{i}.trn"), &p.trn, v::is_trn, "invalid_trn");
        e.opt_text(&format!("parties.{i}.tin"), &p.tin, 40);
        if !v::is_country(&p.country) {
            e.add(format!("parties.{i}.country"), "invalid");
        }
        if !p.related_party && !p.connected_person {
            e.add(format!("parties.{i}.related_party"), "required");
        }
        if !BASES.contains(&p.basis.as_str()) {
            e.add(format!("parties.{i}.basis"), "invalid");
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
    /// "default" (from the line or expense), "document" (set by the user) or "manual".
    pub by: &'static str,
}

/// Type of a sale line or an expense when the user has not set one: goods for goods lines and
/// purchases booked as cost of sales, assets for capitalised purchases, services otherwise.
fn default_sale_type(item_type: &str) -> &'static str {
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

/// Transactions of the period's invoices, credit notes and expenses with tagged parties, plus the
/// manual lines. `overrides` sets the type of a whole document.
pub fn collect(
    parties: &[Party],
    invoices: &[Stored],
    expenses: &[StoredExpense],
    overrides: &BTreeMap<Uuid, String>,
    manual: &[Manual],
) -> Vec<Txn> {
    let mut out = Vec::new();
    // A disclosed agent's invoices are its principal's transactions (Decree-Law Art. 9(1)), not ours.
    for s in invoices.iter().filter(|s| !s.doc.input.agent()) {
        let Some(p) = parties.iter().find(|p| p.is_sale(s)) else { continue };
        let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let mut by_type: BTreeMap<&str, Decimal> = BTreeMap::new();
        for (line, t) in s.doc.input.lines.iter().zip(s.doc.totals().lines) {
            let kind = overrides.get(&s.id).map(String::as_str).unwrap_or(default_sale_type(&line.item_type));
            *by_type.entry(kind).or_default() += sign * (t.net_aed - t.margin_vat_aed); // as booked
        }
        for (kind, amount) in by_type {
            out.push(Txn {
                id: Some(s.id),
                party: p.id,
                source: if s.kind == "credit_note" { "credit_note" } else { "invoice" },
                reference: s.number.clone().unwrap_or_default(),
                date: Some(s.doc.input.supply_date.clone().unwrap_or_else(|| s.doc.input.issue_date.clone())),
                kind: kind.to_string(),
                income: true,
                amount: round2(amount),
                by: if overrides.contains_key(&s.id) { "document" } else { "default" },
            });
        }
    }
    // A release from customs suspension books only import VAT: its goods were counted when they arrived.
    for e in expenses.iter().filter(|e| !e.data.customs_release) {
        let Some(p) = parties.iter().find(|p| p.is_purchase(e)) else { continue };
        let kind = overrides.get(&e.id).cloned().unwrap_or_else(|| default_purchase_type(e).to_string());
        out.push(Txn {
            id: Some(e.id),
            party: p.id,
            source: "expense",
            reference: e.data.document_number.clone().unwrap_or_default(),
            date: Some(e.data.date.clone()),
            kind,
            income: false,
            amount: e.data.totals().net_aed,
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
        by: "manual",
    }));
    out
}

/// Expenses whose Connected Person flag disagrees with the tags: flagged but from no tagged
/// Connected Person, and from a tagged Connected Person but not flagged.
pub fn flag_mismatches(parties: &[Party], expenses: &[StoredExpense]) -> (Vec<Uuid>, Vec<Uuid>) {
    let tagged = |e: &StoredExpense| parties.iter().any(|p| p.connected_person && p.is_purchase(e));
    let untagged = expenses.iter().filter(|e| e.data.connected_person && !tagged(e)).map(|e| e.id).collect();
    let unflagged = expenses.iter().filter(|e| !e.data.connected_person && tagged(e)).map(|e| e.id).collect();
    (untagged, unflagged)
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
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ConnectedRow {
    pub party: Uuid,
    /// Payments and benefits to the person in the period.
    pub value: Decimal,
    pub disclose: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Schedule {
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
}

/// Values are gross: a credit note reduces its own direction, and income and expenditure add up.
pub fn schedule(parties: &[Party], txns: &[Txn]) -> Schedule {
    let party = |id: Uuid| parties.iter().find(|p| p.id == id);
    let mut rows: BTreeMap<(Uuid, String), (Decimal, Decimal)> = BTreeMap::new();
    let mut connected: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    for t in txns {
        let Some(p) = party(t.party) else { continue };
        if p.related_party {
            let r = rows.entry((p.id, t.kind.clone())).or_default();
            if t.income { r.0 += t.amount } else { r.1 += t.amount }
        }
        // Dividends are not deductible (Art. 33(4)), so outside the Art. 36 market value test.
        if p.connected_person && !t.income && t.kind != "dividends" {
            *connected.entry(p.id).or_default() += t.amount;
        }
    }
    let mut by_type: BTreeMap<String, Decimal> = BTreeMap::new();
    for ((_, kind), (i, x)) in &rows {
        *by_type.entry(kind.clone()).or_default() += i.abs() + x.abs();
    }
    let related_total: Decimal = by_type.iter().filter(|(k, _)| *k != "dividends").map(|(_, v)| *v).sum();
    let (total, per_type, cp) =
        (Decimal::from(TOTAL_THRESHOLD), Decimal::from(TYPE_THRESHOLD), Decimal::from(CONNECTED_THRESHOLD));
    let related_required = related_total > total;
    let rows: Vec<Row> = rows
        .into_iter()
        .map(|((party, kind), (income, expenditure))| Row {
            disclose: related_required && kind != "dividends" && by_type[&kind] > per_type,
            party,
            kind,
            income: round2(income),
            expenditure: round2(expenditure),
        })
        .collect();
    let connected: Vec<ConnectedRow> = connected
        .into_iter()
        .map(|(party, value)| ConnectedRow { party, value: round2(value), disclose: value > cp })
        .collect();
    Schedule {
        connected_required: connected.iter().any(|c| c.disclose),
        rows,
        by_type: by_type.into_iter().map(|(k, v)| (k, round2(v))).collect(),
        related_total: round2(related_total),
        related_required,
        connected,
        total_threshold: total,
        type_threshold: per_type,
        connected_threshold: cp,
    }
}

/// The schedule as table rows for the CSV / XLSX / PDF export, with the party details the form asks
/// for. TP method, arm's length value and market value are left for the adviser.
pub fn table(parties: &[Party], s: &Schedule, start: Date, end: Date) -> (Vec<String>, Vec<Vec<String>>) {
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
    ]
    .map(String::from)
    .to_vec();
    let who = |id: Uuid| parties.iter().find(|p| p.id == id).cloned().unwrap_or_default();
    let id_of = |p: &Party| p.trn.clone().or(p.tin.clone()).unwrap_or_default();
    let yes = |b: bool| if b { "yes" } else { "no" }.to_string();
    let mut rows = vec![vec![format!("Tax Period {start} to {end}"), String::new()]];
    for r in &s.rows {
        let p = who(r.party);
        rows.push(vec![
            p.name.clone(),
            "Related Party (16.1)".into(),
            r.kind.clone(),
            p.country.clone(),
            id_of(&p),
            r.income.to_string(),
            r.expenditure.to_string(),
            yes(r.disclose),
            String::new(),
            String::new(),
        ]);
    }
    for c in &s.connected {
        let p = who(c.party);
        rows.push(vec![
            p.name.clone(),
            "Connected Person (16.2)".into(),
            "payment or benefit".into(),
            p.country.clone(),
            id_of(&p),
            String::new(),
            c.value.to_string(),
            yes(c.disclose),
            String::new(),
            String::new(),
        ]);
    }
    // Summary lines: a label and one value in column `col`.
    let summary = |label: String, col: usize, value: String| {
        let mut r = vec![String::new(); col + 1];
        (r[0], r[col]) = (label, value);
        r
    };
    rows.push(vec![]);
    rows.push(summary("Related Party transactions (dividends excluded)".into(), 5, s.related_total.to_string()));
    let label = format!("Related Party schedule required (above AED {})", s.total_threshold);
    rows.push(summary(label, 7, yes(s.related_required)));
    let label = format!("Connected Person schedule required (one person above AED {})", s.connected_threshold);
    rows.push(summary(label, 7, yes(s.connected_required)));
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
        let s = schedule(&[a.clone(), b.clone()], &txns);
        assert_eq!((s.related_total, s.related_required), (d("40000000.00"), false));
        assert!(s.rows.iter().all(|r| !r.disclose));

        txns.push(txn(&b, "goods", false, "0.01"));
        let s = schedule(&[a.clone(), b.clone()], &txns);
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
        let s = schedule(&[director.clone(), owner.clone()], &txns);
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
}
