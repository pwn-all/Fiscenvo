//! Statements of account, ageing and credit control (docs/STATEMENTS.md).
//!
//! - **Statements.** A customer's account comes from its issued documents exactly as its portal page shows it
//!   (`portal::statement`); a supplier's from our purchases (`supplier_entries`). Per currency: the balance brought
//!   forward, the period's lines with a running balance, the closing balance, and the documents still open on the last
//!   day with their ageing. As JSON for the page, or a bilingual PDF, XLSX or CSV; emailed with the PDF to one
//!   customer, or to many in one run, by hand or each month (sales settings), each customer once a month.
//! - **Ageing.** Open receivables and payables on any day, by due date or document date, in buckets of one's choice,
//!   per customer or supplier and currency with AED totals, every document behind each figure, and reconciled with the
//!   control accounts (1100, 2000) of the ledger.
//! - **Credit control.** A customer's credit limit (AED) and hold, checked when an invoice is issued or a sales order
//!   confirmed (sales settings: off, warn or block, open orders counted or not); an owner or admin may go past it with
//!   a reason, kept on the document.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::customers::{self, Customer};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::invoices::{self, Stored};
use crate::io::{self, Sheet};
use crate::mail::Outgoing;
use crate::portal::Entry;
use crate::sales::{self, SendReq, grouped};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, ledger, reports, rfc3339, suppliers};

/// Ageing buckets unless asked otherwise: not yet due, 1–30, 31–60, 61–90 and over 90 days.
pub const BUCKETS: [u32; 3] = [30, 60, 90];
/// Customers one statement run looks at.
// shortcut: a run stops after this many customers (the response says `more`); run again or page by ids for more.
const MAX_RUN: usize = 1000;
const ADVANCE: &str = "supplier_advance";

// ---------------------------------------------------------------------------
// Lines and open documents (pure)
// ---------------------------------------------------------------------------

/// A document still open on a day: what it asks (+) or credits (−) then, in its currency and in AED at its own rate.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Item {
    pub doc_id: Uuid,
    pub party_id: Option<Uuid>,
    pub party: String,
    /// "invoice", "credit_note", "bill" or "advance".
    pub kind: &'static str,
    pub number: String,
    pub date: String,
    pub due_date: Option<String>,
    pub currency: String,
    /// Its whole amount, signed like `open`.
    pub total: Decimal,
    pub open: Decimal,
    pub aed: Decimal,
    /// Days past its due date (`by` "due"; none: 0, not due yet) or since its date (`by` "date").
    pub days: i64,
    /// 0: not due yet; 1: up to the first bucket's days; … the last: over the last bucket's.
    pub bucket: usize,
}

/// The bucket of `days` (ascending `buckets`): 0 when not past due, else the first bucket that holds them.
pub fn bucket(days: i64, buckets: &[u32]) -> usize {
    if days <= 0 {
        return 0;
    }
    1 + buckets.iter().take_while(|b| days > i64::from(**b)).count()
}

/// What a document is, for the open item made of it.
struct Doc<'a> {
    id: Uuid,
    party_id: Option<Uuid>,
    party: &'a str,
    kind: &'static str,
    number: &'a str,
    date: Date,
    /// The day the account books it, which ageing by date counts from (`ledger::booked_on`).
    booked: Date,
    due: Option<Date>,
    currency: &'a str,
    fx: Decimal,
    total: Decimal,
}

impl Doc<'_> {
    fn item(&self, open: Decimal, as_of: Date, by_date: bool, buckets: &[u32]) -> Item {
        let from = if by_date { Some(self.booked) } else { self.due };
        let days = from.map_or(0, |d| (as_of - d).whole_days());
        Item {
            doc_id: self.id,
            party_id: self.party_id,
            party: self.party.to_string(),
            kind: self.kind,
            number: self.number.to_string(),
            date: self.date.to_string(),
            due_date: self.due.map(|d| d.to_string()),
            currency: self.currency.to_string(),
            total: self.total,
            open,
            aed: round2(open * self.fx),
            days,
            bucket: bucket(days, buckets),
        }
    }
}

/// What an issued sales document still asks (+) or credits (−) at the end of `as_of`, in its currency: its total less
/// every payment and credit applied by then and what was written off as a bad debt (less what a later payment
/// recovered), plus an overpayment given back. Over all of a customer's documents this adds up to `portal::statement`'s
/// lines up to that day: credit applied counts on both of its documents here, on neither there.
pub fn invoice_open(s: &Stored, as_of: Date) -> Decimal {
    let by = |d: &str| v::parse_date(d).is_some_and(|d| d <= as_of);
    let paid: Decimal = s.doc.payments.iter().filter(|p| by(&p.date)).map(|p| p.amount).sum();
    let refunded: Decimal = s
        .doc
        .overpayment_refunds()
        .filter(|r| by(r.date.as_deref().unwrap_or(&s.doc.input.issue_date)))
        .map(|r| r.amount)
        .sum();
    let written: Decimal = s
        .doc
        .bad_debts()
        .events
        .iter()
        .filter(|e| e.date <= as_of)
        .map(|e| if e.written_off { e.amount } else { -e.amount })
        .sum();
    // Retention withheld upfront waits in 1105 until a release makes it due (B151; `portal::statement` says so too).
    let t = s.doc.totals();
    let open = t.tax_inclusive - paid + refunded - written - s.doc.retention_unreleased(&t, as_of);
    if s.kind == "credit_note" { -open } else { open }
}

/// An issued sales document open at the end of `as_of` (a deemed supply asks nobody for anything).
pub(crate) fn invoice_item(s: &Stored, as_of: Date, by_date: bool, buckets: &[u32]) -> Option<Item> {
    let date = v::parse_date(&s.doc.input.issue_date).filter(|_| s.issued() && !s.doc.deemed)?;
    let credit = s.kind == "credit_note";
    let t = s.doc.totals();
    let mut open = invoice_open(s, as_of);
    let mut doc = Doc {
        id: s.id,
        party_id: s.doc.input.customer_id,
        party: s.doc.customer.as_ref().map_or("", |c| c.data.name.as_str()),
        kind: if credit { "credit_note" } else { "invoice" },
        number: s.number.as_deref().unwrap_or_default(),
        date,
        booked: crate::ledger::booked_on(s).unwrap_or(date),
        due: s.doc.due_on(open, as_of).filter(|_| !credit),
        currency: &s.doc.input.currency,
        fx: s.doc.fx(),
        total: if credit { -t.tax_inclusive } else { t.tax_inclusive },
    };
    // Not booked yet (1100 holds it from its date of supply: `ledger::booked_on`), a receipt recorded on it is an advance.
    if crate::ledger::booked_on(s).is_some_and(|booked| booked > as_of) {
        // The statement already carries the receipts. Leave off only what will
        // become due on issue, so any completed refund still reduces the credit.
        let billed = t.tax_inclusive - s.doc.retention_unreleased(&t, Date::MIN);
        open -= if credit { -billed } else { billed };
        doc.kind = "advance";
        doc.total = open;
        doc.due = None;
        doc.date = s.doc.payments.iter().filter_map(|p| v::parse_date(&p.date)).filter(|d| *d <= as_of).min()?;
        doc.booked = doc.date;
    }
    (!open.is_zero()).then(|| doc.item(open, as_of, by_date, buckets))
}

/// A supplier's account from our purchases (docs/STATEMENTS.md "Supplier statements"): what we owe goes up with a bill
/// and down with what we paid; a supplier credit note lowers it and the money it pays back raises it again; an advance
/// is money paid ahead. Credit applied between two of its documents moves no money and is left out, as on a customer's
/// account. A purchase paid when bought shows the purchase and its payment.
pub fn supplier_entries(e: &StoredExpense) -> Vec<Entry> {
    let d = &e.data;
    let number = d.document_number.clone().unwrap_or_default();
    let entry = |date: &str, kind, amount| Entry {
        date: date.into(),
        doc_date: None,
        kind,
        number: number.clone(),
        currency: d.currency.clone(),
        amount,
        doc: e.id,
    };
    let paid_on = d.paid_date().map_or_else(|| d.date.clone(), |p| p.to_string());
    if d.category == ADVANCE && !d.credit_note {
        return vec![entry(&paid_on, "advance", -d.gross())];
    }
    let sign = if d.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let (doc, money) = if d.credit_note { ("credit_note", "refund") } else { ("bill", "payment") };
    let total = if e.is_bill() { e.payable_amount() } else { d.gross() };
    let mut out = vec![entry(&d.date, doc, sign * total)];
    if e.is_bill() {
        for p in d.paid().iter().filter(|p| p.applied_with.is_none()) {
            out.push(entry(&p.date, money, -sign * p.amount));
        }
    } else {
        // Paid by an employee, the supplier had its money on the day (the company repays the employee later).
        let on = if d.payment_method.as_deref() == Some("employee") { d.date.clone() } else { paid_on };
        out.push(entry(&on, money, -sign * total));
    }
    out
}

/// What a purchase still owes the supplier (+) or the supplier owes back (−) at the end of `as_of`, in its currency:
/// a bill or credit note less what paid or applied it by then; an advance less what is applied of it; a purchase paid
/// when bought, nothing outside the days between its date and its payment.
pub fn purchase_open(e: &StoredExpense, as_of: Date) -> Decimal {
    let d = &e.data;
    let by = |x: &str| v::parse_date(x).is_some_and(|x| x <= as_of);
    let applied = || d.paid().iter().filter(|p| by(&p.date)).map(|p| p.amount).sum::<Decimal>();
    if d.category == ADVANCE && !d.credit_note {
        return match d.paid_date() {
            Some(p) if p <= as_of => applied() - d.gross(),
            _ => Decimal::ZERO,
        };
    }
    if !by(&d.date) {
        return Decimal::ZERO;
    }
    let open = if e.is_bill() {
        e.payable_amount() - applied()
    } else if d.payment_method.as_deref() != Some("employee") && d.paid_date().is_some_and(|p| p > as_of) {
        d.gross()
    } else {
        Decimal::ZERO
    };
    if d.credit_note { -open } else { open }
}

/// The supplier profile a purchase belongs to: its link, else the one profile that fits it (`suppliers::payee`).
fn supplier_of(e: &StoredExpense, profiles: &[suppliers::Profile]) -> Option<Uuid> {
    e.data
        .supplier_id
        .or_else(|| suppliers::payee(profiles, e.data.supplier_trn.as_deref(), &e.data.supplier_name).map(|p| p.id))
}

/// A purchase open at the end of `as_of`: with `advances` as the supplier's account shows it, by the document's date and
/// with the money the supplier holds; without, as account 2000 holds it, which has a bill from the day it is booked.
pub(crate) fn purchase_item(
    e: &StoredExpense,
    party: Option<(Uuid, &str)>,
    as_of: Date,
    by_date: bool,
    buckets: &[u32],
    advances: bool,
) -> Option<Item> {
    let d = &e.data;
    let advance = d.category == ADVANCE && !d.credit_note;
    if advance && !advances {
        return None;
    }
    if !advances && e.imported.is_none() && d.tax_point().is_some_and(|booked| booked > as_of) {
        return paid_early(e, party, as_of, by_date, buckets);
    }
    let open = purchase_open(e, as_of);
    if open.is_zero() {
        return None;
    }
    let date = if advance { d.paid_date()? } else { v::parse_date(&d.date)? };
    let total = if e.is_bill() { e.payable_amount() } else { d.gross() };
    let negative = d.credit_note || advance;
    let doc = Doc {
        id: e.id,
        party_id: party.map(|p| p.0),
        party: party.map_or(d.supplier_name.as_str(), |p| p.1),
        kind: if advance {
            "advance"
        } else if d.credit_note {
            "credit_note"
        } else {
            "bill"
        },
        number: d.document_number.as_deref().unwrap_or_default(),
        date,
        booked: date,
        due: e.due_on(open, as_of).filter(|_| !negative),
        currency: &d.currency,
        fx: d.fx(),
        total: if negative { -total } else { total },
    };
    Some(doc.item(open, as_of, by_date, buckets))
}

/// What was paid by the end of `as_of` on a purchase not booked yet: an advance on account 2000.
fn paid_early(
    e: &StoredExpense,
    party: Option<(Uuid, &str)>,
    as_of: Date,
    by_date: bool,
    buckets: &[u32],
) -> Option<Item> {
    let d = &e.data;
    let paid: Vec<(Date, Decimal)> = if e.is_bill() {
        d.paid().iter().filter_map(|p| Some((v::parse_date(&p.date)?, p.amount))).collect()
    } else if d.payment_method.as_deref() == Some("employee") {
        Vec::new() // booked with the purchase
    } else {
        d.paid_date().map(|p| (p, d.gross())).into_iter().collect()
    };
    let date = paid.iter().map(|p| p.0).filter(|p| *p <= as_of).min()?;
    let amount: Decimal = paid.iter().filter(|p| p.0 <= as_of).map(|p| p.1).sum();
    let open = if d.credit_note { amount } else { -amount };
    let doc = Doc {
        id: e.id,
        party_id: party.map(|p| p.0),
        party: party.map_or(d.supplier_name.as_str(), |p| p.1),
        kind: "advance",
        number: d.document_number.as_deref().unwrap_or_default(),
        date,
        booked: date,
        due: None,
        currency: &d.currency,
        fx: d.fx(),
        total: open,
    };
    (!open.is_zero()).then(|| doc.item(open, as_of, by_date, buckets))
}

/// One line of a statement, with the balance after it.
#[derive(Serialize, Clone, Debug)]
pub struct Line {
    pub date: String,
    /// The document's own date, shown instead of `date` (`portal::Entry`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_date: Option<String>,
    pub kind: &'static str,
    pub number: String,
    pub doc_id: Uuid,
    pub amount: Decimal,
    pub balance: Decimal,
}

/// One currency of an account from `from` to `to`.
#[derive(Serialize, Clone, Debug)]
pub struct Account {
    pub currency: String,
    /// Everything before `from`: the balance brought forward.
    pub opening: Decimal,
    pub lines: Vec<Line>,
    pub closing: Decimal,
    /// The documents open at the end of `to` (they add up to `closing`), aged by due date.
    pub items: Vec<Item>,
    /// `items` per bucket of `BUCKETS`.
    pub aging: Vec<Decimal>,
}

/// The accounts of a party per currency, from its lines (sorted by date) and its open items at `to`.
fn accounts(entries: &[Entry], items: Vec<Item>, from: Date, to: Date) -> Vec<Account> {
    let day = |e: &Entry| v::parse_date(&e.date);
    let mut currencies: Vec<&str> =
        entries.iter().map(|e| e.currency.as_str()).chain(items.iter().map(|i| i.currency.as_str())).collect();
    currencies.sort_unstable();
    currencies.dedup();
    let zero = round2(Decimal::ZERO);
    currencies
        .into_iter()
        .map(|currency| {
            let mine = || entries.iter().filter(move |e| e.currency == currency);
            let opening = zero + mine().filter(|e| day(e).is_some_and(|d| d < from)).map(|e| e.amount).sum::<Decimal>();
            let mut balance = opening;
            let lines = mine()
                .filter(|e| day(e).is_some_and(|d| d >= from && d <= to))
                .map(|e| {
                    balance += e.amount;
                    Line {
                        date: e.date.clone(),
                        doc_date: e.doc_date.clone(),
                        kind: e.kind,
                        number: e.number.clone(),
                        doc_id: e.doc,
                        amount: e.amount,
                        balance,
                    }
                })
                .collect();
            let mut items: Vec<Item> = items.iter().filter(|i| i.currency == currency).cloned().collect();
            items.sort_by(|a, b| (&a.date, &a.number).cmp(&(&b.date, &b.number)));
            let mut aging = vec![zero; BUCKETS.len() + 2];
            for i in &items {
                aging[i.bucket] += i.open;
            }
            Account { currency: currency.to_string(), opening, lines, closing: balance, items, aging }
        })
        .filter(|a| !(a.opening.is_zero() && a.lines.is_empty() && a.items.is_empty()))
        .collect()
}

/// Lines by date; on one day the documents first, then the money that settles them.
fn sorted(mut out: Vec<Entry>) -> Vec<Entry> {
    let rank = |e: &Entry| ["invoice", "bill", "credit_note"].iter().position(|k| *k == e.kind).unwrap_or(3);
    out.sort_by(|a, b| (&a.date, rank(a), &a.number).cmp(&(&b.date, rank(b), &b.number)));
    out
}

/// A statement of one customer or supplier.
#[derive(Serialize, Clone, Debug)]
pub struct Statement {
    pub party: Value,
    pub from: String,
    pub to: String,
    pub accounts: Vec<Account>,
}

/// `pay_to`: the customer's virtual account (`{ iban, currency }`, `virtual_accounts::pay_to`), the payment instruction
/// of the statement.
pub fn customer_statement(all: &[Stored], c: &Customer, from: Date, to: Date, pay_to: Option<&Value>) -> Statement {
    let docs: Vec<&Stored> = all.iter().filter(|s| s.issued() && s.doc.input.customer_id == Some(c.id)).collect();
    let items = docs.iter().filter_map(|s| invoice_item(s, to, false, &BUCKETS)).collect();
    Statement {
        party: json!({ "id": c.id, "name": c.data.name, "legal_name": c.data.legal_name(), "trn": c.data.trn, "email": c.data.email,
                       "pay_to": pay_to }),
        from: from.to_string(),
        to: to.to_string(),
        accounts: accounts(&crate::portal::statement(&docs), items, from, to),
    }
}

pub fn supplier_statement(
    all: &[StoredExpense],
    profiles: &[suppliers::Profile],
    p: &suppliers::Profile,
    from: Date,
    to: Date,
) -> Statement {
    let docs: Vec<&StoredExpense> =
        all.iter().filter(|e| e.booked() && supplier_of(e, profiles) == Some(p.id)).collect();
    let party = Some((p.id, p.data.name.as_str()));
    let items = docs.iter().filter_map(|e| purchase_item(e, party, to, false, &BUCKETS, true)).collect();
    let entries = sorted(docs.iter().flat_map(|e| supplier_entries(e)).collect());
    Statement {
        party: json!({ "id": p.id, "name": p.data.name, "trn": p.data.trn, "email": p.data.email }),
        from: from.to_string(),
        to: to.to_string(),
        accounts: accounts(&entries, items, from, to),
    }
}

// ---------------------------------------------------------------------------
// Printable statements (bilingual PDF, XLSX, CSV)
// ---------------------------------------------------------------------------

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "invoice" => "Invoice / الفاتورة",
        "credit_note" => "Credit note / إشعار دائن",
        "payment" => "Payment / الدفع",
        "cheque" => "Cheque received / شيك مستلم",
        "cheque_returned" => "Cheque returned unpaid / شيك مرتجع",
        "refund" => "Refund / استرداد الأموال",
        "write_off" => "Written off / تم شطبها",
        "retention" => "Retention / المبالغ المحتجزة",
        "bill" => "Bill / فاتورة",
        "advance" => "Advance / دفعة مقدمة",
        _ => "",
    }
}

/// Bucket labels for `buckets`: "Not yet due", "1–30 days", …, "Over 90 days", in English and Arabic.
pub fn bucket_labels(buckets: &[u32]) -> Vec<String> {
    let mut out = vec!["Not yet due / لم يحن موعدها بعد".to_string()];
    let mut low = 1;
    for b in buckets {
        out.push(format!("{low}–{b} days / {low}–{b} يومًا"));
        low = b + 1;
    }
    let last = buckets.last().copied().unwrap_or(0);
    out.push(format!("Over {last} days / أكثر من {last} يومًا"));
    out
}

/// The statement as tables: one per currency, the account's lines (`activity`) or its open documents (`open`), each
/// followed by the ageing of what is open at the end.
pub fn sheets(s: &Statement, kind: &str) -> Vec<Sheet> {
    let name = s.party["name"].as_str().unwrap_or_default();
    let trn = s.party["trn"].as_str().map(|t| format!(" · TRN {t}")).unwrap_or_default();
    // Where to pay what is owed in the virtual account's currency.
    let pay_to = |currency: &str| {
        let p = &s.party["pay_to"];
        match p["iban"].as_str() {
            Some(iban) if p["currency"].as_str().is_none_or(|c| c == currency) => {
                format!(" · Pay to IBAN / الدفع إلى رقم IBAN {iban}")
            }
            _ => String::new(),
        }
    };
    let labels = bucket_labels(&BUCKETS);
    s.accounts
        .iter()
        .map(|a| {
            let cell = |d: Decimal| d.to_string();
            let mut sheet = if kind == "open" {
                let header = [
                    "Date / التاريخ",
                    "Number / الرقم",
                    "Due / مستحق",
                    "Days late / أيام التأخير",
                    "Total / الإجمالي",
                    "Open / المبلغ المفتوح",
                ];
                let mut sh = Sheet {
                    title: format!("Open items / البنود المفتوحة · {}", a.currency),
                    note: format!("{name}{trn} · at {} / في {}{}", s.to, s.to, pay_to(&a.currency)),
                    header: header.iter().map(|h| h.to_string()).collect(),
                    numeric: vec![false, false, false, true, true, true],
                    rows: Vec::new(),
                    strong: Vec::new(),
                };
                for i in &a.items {
                    let late = if i.due_date.is_some() && i.days > 0 { i.days.to_string() } else { String::new() };
                    sh.rows.push(vec![
                        i.date.clone(),
                        format!("{} {}", kind_label(i.kind), i.number),
                        i.due_date.clone().unwrap_or_default(),
                        late,
                        cell(i.total),
                        cell(i.open),
                    ]);
                }
                sh.strong.push(sh.rows.len());
                sh.rows.push(vec![
                    String::new(),
                    "Total open / الإجمالي المفتوح".into(),
                    String::new(),
                    String::new(),
                    String::new(),
                    cell(a.closing),
                ]);
                sh
            } else {
                let header = ["Date / التاريخ", "Details / التفاصيل", "Amount / المبلغ", "Balance / الرصيد"];
                let mut sh = Sheet {
                    title: format!("Statement of account / كشف الحساب · {}", a.currency),
                    note: format!("{name}{trn} · {} – {}{}", s.from, s.to, pay_to(&a.currency)),
                    header: header.iter().map(|h| h.to_string()).collect(),
                    numeric: vec![false, false, true, true],
                    rows: Vec::new(),
                    strong: vec![0],
                };
                sh.rows.push(vec![
                    String::new(),
                    "Opening balance / الرصيد الافتتاحي".into(),
                    String::new(),
                    cell(a.opening),
                ]);
                for l in &a.lines {
                    sh.rows.push(vec![
                        l.doc_date.clone().unwrap_or_else(|| l.date.clone()),
                        format!("{} {}", kind_label(l.kind), l.number),
                        cell(l.amount),
                        cell(l.balance),
                    ]);
                }
                sh.strong.push(sh.rows.len());
                sh.rows.push(vec![
                    String::new(),
                    "Closing balance / الرصيد الختامي".into(),
                    String::new(),
                    cell(a.closing),
                ]);
                sh
            };
            // The ageing of the closing balance, in the amount column.
            let width = sheet.header.len();
            let at = width - if kind == "open" { 1 } else { 2 };
            sheet.strong.push(sheet.rows.len());
            let mut title = vec![String::new(); width];
            title[1] = format!("Ageing at {} / التقسيم حسب الأقدمية", s.to);
            sheet.rows.push(title);
            for (label, amount) in labels.iter().zip(&a.aging) {
                let mut row = vec![String::new(); width];
                (row[1], row[at]) = (label.clone(), cell(*amount));
                sheet.rows.push(row);
            }
            sheet
        })
        .collect()
}

/// The tables as one CSV, the currency first on every row.
fn sheets_csv(sheets: &[Sheet]) -> String {
    let mut header = vec!["Currency".to_string()];
    header.extend(sheets.first().map(|s| s.header.clone()).unwrap_or_default());
    let rows = sheets.iter().flat_map(|s| {
        let currency = s.title.rsplit(" · ").next().unwrap_or_default().to_string();
        s.rows
            .iter()
            .map(move |r| std::iter::once(currency.clone()).chain(r.iter().cloned()).map(Value::String).collect())
    });
    io::csv(&header, rows)
}

pub async fn pdf(company: &str, s: &Statement, kind: &str) -> AppResult<Vec<u8>> {
    let mut tables = sheets(s, kind);
    if tables.is_empty() {
        // Nothing in the period and nothing open: one page that says so.
        tables.push(Sheet {
            title: "Statement of account / كشف الحساب".into(),
            note: format!("{} · {} – {}", s.party["name"].as_str().unwrap_or_default(), s.from, s.to),
            header: vec!["Details / التفاصيل".into()],
            numeric: vec![false],
            rows: Vec::new(),
            strong: Vec::new(),
        });
    }
    let title = format!("{} {}", if kind == "open" { "Open items" } else { "Statement" }, s.to);
    reports::render_pdf(company.to_string(), title, tables).await
}

fn file_base(s: &Statement) -> String {
    reports::file_name(&format!("Statement {}", s.party["name"].as_str().unwrap_or_default()))
}

// ---------------------------------------------------------------------------
// Ageing
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
pub struct AgingRow {
    pub party_id: Option<Uuid>,
    pub party: String,
    pub currency: String,
    /// Per bucket, in `currency`.
    pub amounts: Vec<Decimal>,
    pub total: Decimal,
    pub total_aed: Decimal,
}

/// Rows per party and currency, the AED totals per bucket and the AED total.
pub fn summarize(items: &[Item], buckets: &[u32]) -> (Vec<AgingRow>, Vec<Decimal>, Decimal) {
    let zero = round2(Decimal::ZERO);
    let n = buckets.len() + 2;
    let mut by: BTreeMap<(String, Option<Uuid>, String), AgingRow> = BTreeMap::new();
    let mut totals = vec![zero; n];
    for i in items {
        let key = (i.party.to_lowercase(), i.party_id, i.currency.clone());
        let row = by.entry(key).or_insert_with(|| AgingRow {
            party_id: i.party_id,
            party: i.party.clone(),
            currency: i.currency.clone(),
            amounts: vec![zero; n],
            total: zero,
            total_aed: zero,
        });
        row.amounts[i.bucket] += i.open;
        row.total += i.open;
        row.total_aed += i.aed;
        totals[i.bucket] += i.aed;
    }
    let total = totals.iter().copied().sum::<Decimal>() + zero;
    (by.into_values().collect(), totals, total)
}

/// Documents in another currency at what `account` carries for them: their rate, less the AED their settlements took.
pub(crate) fn at_carrying(books: &ledger::Books, account: &str, as_of: Date, items: &mut [Item]) {
    let sign = if account == ledger::acct::PAYABLES { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    if items.iter().any(|i| i.currency != "AED") {
        let balances = books.foreign_balances(as_of, account);
        for item in items {
            if let Some(balance) = balances.get(&item.doc_id) {
                item.aed = sign * *balance;
            }
        }
    }
}

/// A stock receipt or landed cost whose supplier's bill is not in the books yet, whole or in part.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
struct Unbilled {
    date: String,
    days: i64,
    /// The purchase order's or landed cost's number.
    reference: String,
    description: String,
    /// The order's supplier.
    #[serde(skip_serializing_if = "Option::is_none")]
    party: Option<String>,
    aed: Decimal,
}

/// The control account on the ledger at the end of `as_of` (accrual), as an asset (1100) or a liability (2000); the
/// part of it stock receipts and landed costs booked before their purchase (received, not billed yet), oldest first; and
/// the part an exchange revaluation run restated (`fx.rs`: on its day only, reversed the next), as documents stay at
/// their rates.
fn control(books: &ledger::Books, account: &str, as_of: Date, items: &mut [Item]) -> (Decimal, Vec<Unbilled>, Decimal) {
    let sign = if account == ledger::acct::PAYABLES { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let zero = round2(Decimal::ZERO);
    at_carrying(books, account, as_of, items);
    let (mut all, mut revalued) = (zero, zero);
    // A receipt and what its bills clear carry its id, the receipt first (`items::postings`).
    let (mut stock, mut at): (Vec<Unbilled>, HashMap<Uuid, usize>) = Default::default();
    for p in books.postings(ledger::Basis::Accrual).iter().filter(|p| p.date <= as_of) {
        for l in p.lines.iter().filter(|l| l.account == account) {
            let x = sign * (l.debit - l.credit);
            all += x;
            match p.source {
                "stock" => {
                    let i = *at.entry(p.source_id.unwrap_or_default()).or_insert(stock.len());
                    if i == stock.len() {
                        stock.push(Unbilled {
                            date: p.date.to_string(),
                            days: (as_of - p.date).whole_days(),
                            reference: p.reference.clone(),
                            description: p.memo.clone(),
                            party: None,
                            aed: zero,
                        });
                    }
                    stock[i].aed += x;
                }
                "fx_revaluation" => revalued += x,
                _ => {}
            }
        }
    }
    stock.retain(|u| !u.aed.is_zero());
    stock.sort_by(|a, b| (&a.date, &a.reference).cmp(&(&b.date, &b.reference)));
    (all, stock, revalued)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AgingQuery {
    as_of: Option<String>,
    /// "due" (default) or "date".
    by: Option<String>,
    /// Ascending days, comma separated: "30,60,90".
    buckets: Option<String>,
    /// "json" (default), "csv", "xlsx" or "pdf".
    format: Option<String>,
}

struct AgingParams {
    as_of: Date,
    by_date: bool,
    buckets: Vec<u32>,
    format: String,
}

fn aging_params(q: &AgingQuery) -> AppResult<AgingParams> {
    let mut e = Errors::default();
    let as_of = match q.as_of.as_deref() {
        None => Some(invoices::today()),
        Some(s) => v::parse_date(s),
    };
    if as_of.is_none() {
        e.add("as_of", "invalid_date");
    }
    let by = q.by.as_deref().unwrap_or("due");
    if !["due", "date"].contains(&by) {
        e.add("by", "invalid");
    }
    let buckets: Vec<u32> = match q.buckets.as_deref() {
        None => BUCKETS.to_vec(),
        Some(s) => s.split(',').map(|x| x.trim().parse().unwrap_or(0)).collect(),
    };
    if buckets.is_empty()
        || buckets.len() > 6
        || buckets.iter().any(|b| !(1..=999).contains(b))
        || !buckets.is_sorted()
        || buckets.windows(2).any(|w| w[0] == w[1])
    {
        e.add("buckets", "invalid");
    }
    let format = q.format.clone().unwrap_or_else(|| "json".into());
    if !["json", "csv", "xlsx", "pdf"].contains(&format.as_str()) {
        e.add("format", "invalid");
    }
    e.finish()?;
    Ok(AgingParams { as_of: as_of.expect("checked"), by_date: by == "date", buckets, format })
}

/// Open receivables (`payables` false) or payables at `p.as_of`, with their reconciliation to the control account.
pub async fn aging(
    st: &AppState,
    ctx: &CompanyCtx,
    payables: bool,
    as_of: Date,
    by_date: bool,
    buckets: &[u32],
) -> AppResult<Value> {
    aging_of(st, ctx, &ledger::Books::load(st, ctx).await?, payables, as_of, by_date, buckets).await
}

/// `aging` from books already loaded.
pub(crate) async fn aging_of(
    st: &AppState,
    ctx: &CompanyCtx,
    books: &ledger::Books,
    payables: bool,
    as_of: Date,
    by_date: bool,
    buckets: &[u32],
) -> AppResult<Value> {
    let (items, account): (Vec<Item>, &str) = if payables {
        let profiles = suppliers::load_all(st, ctx).await?;
        let items = books
            .expenses()
            .iter()
            .filter_map(|e| {
                let party = supplier_of(e, &profiles)
                    .and_then(|id| profiles.iter().find(|p| p.id == id))
                    .map(|p| (p.id, p.data.name.as_str()));
                purchase_item(e, party, as_of, by_date, buckets, false)
            })
            .collect();
        (items, ledger::acct::PAYABLES)
    } else {
        // A customer's documents under its name of today (each keeps the name it was issued to): one row per customer.
        let names = invoices::customer_map(st, ctx).await?;
        let items = books
            .invoices()
            .iter()
            .filter_map(|s| invoice_item(s, as_of, by_date, buckets))
            .map(|mut i| {
                if let Some(c) = i.party_id.and_then(|id| names.get(&id)) {
                    i.party.clone_from(&c.data.name);
                }
                i
            })
            .collect();
        (items, ledger::acct::RECEIVABLES)
    };
    let mut items: Vec<Item> = items;
    items.sort_by(|a, b| {
        (a.party.to_lowercase(), &a.date, &a.number).cmp(&(b.party.to_lowercase(), &b.date, &b.number))
    });
    let (ledger_total, mut unbilled, revalued) = control(books, account, as_of, &mut items);
    if payables && !unbilled.is_empty() {
        let billed = |o: &crate::purchasing::Po| unbilled.iter().any(|u| u.reference == o.number);
        let orders = crate::purchasing::load_where(st, ctx, billed).await?;
        for u in &mut unbilled {
            let order = orders.iter().find(|o| !u.reference.is_empty() && o.number == u.reference);
            u.party = order.map(|o| o.doc.input.supplier.name.clone());
        }
    }
    let (rows, totals, total) = summarize(&items, buckets);
    let received = unbilled.iter().map(|u| u.aed).sum::<Decimal>() + round2(Decimal::ZERO);
    Ok(json!({
        "as_of": as_of.to_string(), "by": if by_date { "date" } else { "due" }, "buckets": buckets,
        "labels": bucket_labels(buckets), "rows": rows, "totals": totals, "total": total, "items": items,
        "reconciliation": {
            "account": account, "ledger": ledger_total, "documents": total,
            "received_not_billed": if payables { Some(received) } else { None },
            "unbilled": unbilled,
            "revaluation": revalued,
            "difference": ledger_total - total - received - revalued,
        },
    }))
}

/// The ageing as tables: the summary (with the reconciliation) and the documents.
pub fn aging_sheets(r: &Value, payables: bool) -> Vec<Sheet> {
    let s = |v: &Value| match v {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    };
    let labels: Vec<String> = r["labels"].as_array().into_iter().flatten().map(s).collect();
    let who = if payables { "Supplier / المورد" } else { "Customer / العميل" };
    let mut header = vec![who.to_string(), "Currency / العملة".into()];
    header.extend(labels.iter().cloned());
    header.extend(["Total / الإجمالي".into(), "Total AED / الإجمالي بالدرهم الإماراتي".into()]);
    let mut numeric = vec![false, false];
    numeric.extend(std::iter::repeat_n(true, labels.len() + 2));
    let title = if payables {
        "Aged payables / الذمم الدائنة المتأخرة"
    } else {
        "Aged receivables / المبالغ المستحقة القبض المتأخرة"
    };
    let at = r["as_of"].as_str().unwrap_or_default();
    let by = if r["by"] == "date" {
        "by document date / حسب تاريخ المستند"
    } else {
        "by due date / بحلول تاريخ الاستحقاق"
    };
    let mut summary = Sheet {
        title: title.into(),
        note: format!("At {at} · {by}"),
        header,
        numeric,
        rows: Vec::new(),
        strong: Vec::new(),
    };
    for row in r["rows"].as_array().into_iter().flatten() {
        let mut cells = vec![s(&row["party"]), s(&row["currency"])];
        cells.extend(row["amounts"].as_array().into_iter().flatten().map(s));
        cells.extend([s(&row["total"]), s(&row["total_aed"])]);
        summary.rows.push(cells);
    }
    summary.strong.push(summary.rows.len());
    let mut total = vec!["Total AED / الإجمالي بالدرهم الإماراتي".to_string(), "AED".into()];
    total.extend(r["totals"].as_array().into_iter().flatten().map(s));
    total.extend([s(&r["total"]), s(&r["total"])]);
    summary.rows.push(total);
    let rec = &r["reconciliation"];
    let width = summary.header.len();
    let line = |label: String, v: &Value| {
        let mut row = vec![String::new(); width];
        (row[0], row[width - 1]) = (label, s(v));
        row
    };
    summary.rows.push(line(format!("Ledger {} / دفتر الأستاذ", s(&rec["account"])), &rec["ledger"]));
    if payables {
        summary.rows.push(line("Received, not billed / تم الاستلام دون فاتورة".into(), &rec["received_not_billed"]));
    }
    summary.rows.push(line("Exchange revaluation / إعادة تقييم العملات الأجنبية".into(), &rec["revaluation"]));
    summary.rows.push(line("Difference / الفرق".into(), &rec["difference"]));
    let header = [
        "Party / الطرف",
        "Document / الوثيقة",
        "Date / التاريخ",
        "Due / مستحق",
        "Days / الأيام",
        "Currency / العملة",
        "Open / المبلغ المفتوح",
        "AED / درهم إماراتي",
    ];
    let mut detail = Sheet {
        title: format!("{title} · detail / التفاصيل"),
        note: format!("At {at}"),
        header: header.iter().map(|h| h.to_string()).collect(),
        numeric: vec![false, false, false, false, true, false, true, true],
        rows: Vec::new(),
        strong: Vec::new(),
    };
    for i in r["items"].as_array().into_iter().flatten() {
        let kind = kind_label(i["kind"].as_str().unwrap_or_default());
        detail.rows.push(vec![
            s(&i["party"]),
            format!("{kind} {}", s(&i["number"])),
            s(&i["date"]),
            s(&i["due_date"]),
            s(&i["days"]),
            s(&i["currency"]),
            s(&i["open"]),
            s(&i["aed"]),
        ]);
    }
    let mut out = vec![summary, detail];
    if let Some(list) = r["reconciliation"]["unbilled"].as_array().filter(|u| !u.is_empty()) {
        let header = [
            "Received / تاريخ الاستلام",
            "Days / الأيام",
            "Order / أمر الشراء",
            "Supplier / المورد",
            "Description / الوصف",
            "AED / درهم إماراتي",
        ];
        let row = |u: &Value| ["date", "days", "reference", "party", "description", "aed"].map(|k| s(&u[k])).to_vec();
        out.push(Sheet {
            title: "Received, not billed / تم الاستلام دون فاتورة".into(),
            note: format!("At {at}"),
            header: header.iter().map(|h| h.to_string()).collect(),
            numeric: vec![false, true, false, false, false, true],
            rows: list.iter().map(row).collect(),
            strong: Vec::new(),
        });
    }
    out
}

async fn aging_route(st: &AppState, ctx: &CompanyCtx, payables: bool, q: &AgingQuery) -> AppResult<Response> {
    use axum::response::IntoResponse;
    let p = aging_params(q)?;
    let r = aging(st, ctx, payables, p.as_of, p.by_date, &p.buckets).await?;
    if p.format == "json" {
        return Ok(Json(r).into_response());
    }
    let sheets = aging_sheets(&r, payables);
    let name = format!("{}-{}.{}", if payables { "aged-payables" } else { "aged-receivables" }, p.as_of, p.format);
    Ok(match p.format.as_str() {
        "csv" => {
            let header: Vec<&str> = sheets[1].header.iter().map(String::as_str).collect();
            let rows = sheets[1].rows.iter().map(|r| r.iter().cloned().map(Value::String).collect());
            io::download("text/csv; charset=utf-8", name, io::csv(&header, rows))
        }
        "xlsx" => io::download(io::XLSX_TYPE, name, io::xlsx(&sheets)),
        _ => {
            let company = ctx.profile(&st.db).await?.display_name().to_string();
            let title = sheets[0].title.clone();
            io::download("application/pdf", name, reports::render_pdf(company, title, sheets).await?)
        }
    })
}

async fn aged_receivables(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AgingQuery>,
) -> AppResult<Response> {
    aging_route(&st, &ctx, false, &q).await
}

async fn aged_payables(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AgingQuery>,
) -> AppResult<Response> {
    aging_route(&st, &ctx, true, &q).await
}

// ---------------------------------------------------------------------------
// Statement endpoints
// ---------------------------------------------------------------------------

/// The period and kind of a statement: `to` today and `from` the first of its month unless given.
fn period(
    from: &Option<String>,
    to: &Option<String>,
    to_field: &str,
    kind: &Option<String>,
) -> AppResult<(Date, Date, String)> {
    let mut e = Errors::default();
    let mut date = |field: &str, s: &Option<String>| match s.as_deref().map(v::parse_date) {
        Some(None) => {
            e.add(field, "invalid_date");
            None
        }
        Some(d) => d,
        None => None,
    };
    let to = date(to_field, to).unwrap_or_else(invoices::today);
    let from = date("from", from).unwrap_or_else(|| to.replace_day(1).expect("day 1 exists"));
    if from > to {
        e.add("from", "out_of_range");
    }
    let kind = kind.clone().unwrap_or_else(|| "activity".into());
    if !["activity", "open"].contains(&kind.as_str()) {
        e.add("type", "invalid");
    }
    e.finish()?;
    Ok((from, to, kind))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StatementQuery {
    from: Option<String>,
    to: Option<String>,
    /// "activity" (default) or "open".
    #[serde(rename = "type")]
    kind: Option<String>,
    /// "json" (default), "pdf", "xlsx" or "csv".
    format: Option<String>,
}

async fn respond(
    st: &AppState,
    ctx: &CompanyCtx,
    s: Statement,
    kind: &str,
    format: Option<&str>,
) -> AppResult<Response> {
    use axum::response::IntoResponse;
    let base = file_base(&s);
    Ok(match format.unwrap_or("json") {
        "json" => Json(s).into_response(),
        "pdf" => {
            let company = ctx.profile(&st.db).await?.display_name().to_string();
            io::download("application/pdf", format!("{base}.pdf"), pdf(&company, &s, kind).await?)
        }
        "xlsx" => io::download(io::XLSX_TYPE, format!("{base}.xlsx"), io::xlsx(&sheets(&s, kind))),
        "csv" => io::download("text/csv; charset=utf-8", format!("{base}.csv"), sheets_csv(&sheets(&s, kind))),
        _ => return Err(AppError::field("format", "invalid")),
    })
}

async fn customer_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<StatementQuery>,
) -> AppResult<Response> {
    let (from, to, kind) = period(&q.from, &q.to, "to", &q.kind)?;
    let c = customers::load(&st.db, &ctx, id).await?;
    let pay = crate::virtual_accounts::pay_to(&st, &ctx).await?;
    let s = customer_statement(&invoices::load_all(&st, &ctx).await?, &c, from, to, pay.get(&c.id));
    respond(&st, &ctx, s, &kind, q.format.as_deref()).await
}

async fn supplier_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<StatementQuery>,
) -> AppResult<Response> {
    let (from, to, kind) = period(&q.from, &q.to, "to", &q.kind)?;
    let p = suppliers::load(&st, &ctx, id).await?;
    let profiles = suppliers::load_all(&st, &ctx).await?;
    let s = supplier_statement(&expenses::load_range(&st, &ctx, None, None).await?, &profiles, &p, from, to);
    respond(&st, &ctx, s, &kind, q.format.as_deref()).await
}

/// The email that carries a statement, in English, Arabic or both.
fn compose(company: &str, s: &Statement, kind: &str, lang: &str, message: Option<&str>) -> (String, String) {
    let balances: Vec<String> = s
        .accounts
        .iter()
        .filter(|a| !a.closing.is_zero())
        .map(|a| format!("{} {}", a.currency, grouped(a.closing)))
        .collect();
    let (what_en, what_ar) = if kind == "open" {
        (format!("the documents open on your account at {}", s.to), format!("المستندات المفتوحة في حسابك على {}", s.to))
    } else {
        (format!("your statement of account for {} – {}", s.from, s.to), format!("كشف حسابك لـ {} – {}", s.from, s.to))
    };
    let (balance_en, balance_ar) = if balances.is_empty() {
        ("Your account is settled.".to_string(), "تمت تسوية حسابك.".to_string())
    } else {
        (
            format!("Balance at {}: {}.", s.to, balances.join("; ")),
            format!("الرصيد في {}: {}.", s.to, balances.join("؛ ")),
        )
    };
    let lead = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let en = format!(
        "{lead}{company} sends you {what_en}, attached as a PDF.\n{balance_en}\nIf something does not match your records, \
         please reply to this email.\n\n{company}"
    );
    let ar = format!(
        "{lead}{company} يرسل إليك {what_ar}، مرفقًا بصيغة PDF.\n{balance_ar}\nإذا كان هناك أي تباين مع سجلاتكم، يرجى الرد على هذه الرسالة الإلكترونية.\n\n{company}"
    );
    let (subject_en, subject_ar) = (format!("Statement of account from {company}"), format!("كشف حساب من {company}"));
    match lang {
        "en" => (subject_en, en),
        "ar" => (subject_ar, ar),
        _ => (format!("{subject_en} / {subject_ar}"), format!("{en}\n\n———\n\n{ar}")),
    }
}

/// Emails a customer its statement with the PDF and logs it on the customer (`sales_emails`, origin "statement").
/// `claim`: a run's period (`statement:2026-11`), sent to each customer once: two runs at once send it once.
/// `Ok(None)` when the claim was taken already.
#[allow(clippy::too_many_arguments)]
async fn email_one(
    st: &AppState,
    ctx: &CompanyCtx,
    mailer: Option<&crate::mail::Mailer>,
    template: Option<crate::messengers::Template>,
    s: &Statement,
    c: &Customer,
    kind: &str,
    req: &SendReq,
    claim: Option<&str>,
) -> AppResult<Option<sales::EmailLog>> {
    let to = if let Some(t) = &template {
        vec![t.phone.clone()]
    } else if req.to.is_empty() {
        c.data.email.clone().into_iter().collect()
    } else {
        req.to.clone()
    };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let pending = sales::EmailLog {
        to: to.clone(),
        cc: req.cc.clone(),
        origin: if template.is_some() { "whatsapp" } else { "statement" }.into(),
        at: sales::now(),
        ..Default::default()
    };
    let Some(log_id) = sales::insert_log(st, ctx, "customer", c.id, Some(c.id), claim, &pending).await? else {
        return Ok(None);
    };
    let profile = ctx.profile(&st.db).await?;
    let company = profile.display_name().to_string();
    let (subject, body) = compose(&company, s, kind, req.language.as_deref().unwrap_or("both"), req.message.as_deref());
    let file = format!("{}.pdf", file_base(s));
    let sent = match pdf(&company, s, kind).await {
        Ok(pdf) if let Some(t) = template => t
            .send(st, ctx, c.id, log_id, &company, vec![(file.clone(), pdf)])
            .await
            .map_err(|_| "WhatsApp delivery failed".to_owned()),
        Ok(pdf) => {
            let out = Outgoing {
                to: to.clone(),
                cc: req.cc.clone(),
                reply_to: profile.email.clone().or_else(|| Some(ctx.auth.email.clone())),
                from_name: Some(company.clone()),
                subject: req.subject.clone().unwrap_or(subject.clone()),
                body,
                attachments: vec![(file.clone(), "application/pdf".into(), pdf)],
            };
            mailer.ok_or_else(sales::email_off)?.send_full(&out).await
        }
        Err(e) => Err(format!("{e:?}")),
    };
    if let Err(e) = &sent {
        tracing::warn!("statement email for customer {} failed: {e}", c.id);
    }
    let log = sales::EmailLog {
        subject: req.subject.clone().unwrap_or(subject),
        ok: sent.is_ok(),
        error: sent.err(),
        by: Some(ctx.auth.name.clone()),
        attachments: vec![file],
        ..pending
    };
    sales::update_log(st, ctx, log_id, &log).await?;
    ctx.audit(
        &st.db,
        "statement.emailed",
        json!({ "customer_id": c.id, "ok": log.ok, "recipients": log.to.len() + log.cc.len(), "claim": claim }),
    )
    .await;
    Ok(Some(log))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EmailIn {
    from: Option<String>,
    /// The statement's last day (`to` names the recipients here).
    until: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(flatten)]
    send: SendReq,
}

async fn email_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EmailIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    req.send.validate()?;
    let (from, to, kind) = period(&req.from, &req.until, "until", &req.kind)?;
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(sales::email_off)?;
    let c = customers::load(&st.db, &ctx, id).await?;
    let pay = crate::virtual_accounts::pay_to(&st, &ctx).await?;
    let s = customer_statement(&invoices::load_all(&st, &ctx).await?, &c, from, to, pay.get(&c.id));
    let log = email_one(&st, &ctx, Some(&mailer), None, &s, &c, &kind, &req.send, None)
        .await?
        .ok_or_else(AppError::not_found)?;
    if let Some(e) = &log.error {
        return Err(AppError::new(
            axum::http::StatusCode::FAILED_DEPENDENCY,
            "email_failed",
            format!("The email was not sent: {e}"),
        ));
    }
    Ok(Json(json!(log)))
}

/// Which customers a run sends to: `balance` (something owed or credited at the end), `overdue` (an invoice past its
/// due date then) or `all` (also those with only lines in the period).
fn selected(s: &Statement, filter: &str) -> bool {
    let to = v::parse_date(&s.to).unwrap_or(Date::MAX);
    match filter {
        "overdue" => s.accounts.iter().flat_map(|a| &a.items).any(|i| {
            i.kind == "invoice"
                && i.open > Decimal::ZERO
                && i.due_date.as_deref().and_then(v::parse_date).is_some_and(|d| d < to)
        }),
        "all" => !s.accounts.is_empty(),
        _ => s.accounts.iter().any(|a| !a.closing.is_zero()),
    }
}

pub const FILTERS: [&str; 3] = ["balance", "overdue", "all"];

/// Sends statements to the customers chosen (`ids`) or to every customer `filter` keeps; each send is logged on the
/// customer. Returns the counts and, per customer acted on, what happened.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    st: &AppState,
    ctx: &CompanyCtx,
    ids: Option<&[Uuid]>,
    filter: &str,
    from: Date,
    to: Date,
    kind: &str,
    req: &SendReq,
    claim: Option<&str>,
) -> AppResult<Value> {
    let mailer = crate::smtp::mailer(st, ctx).await?;
    if claim.is_none() && mailer.is_none() {
        return Err(sales::email_off());
    }
    let docs = invoices::load_all(st, ctx).await?;
    let pay = crate::virtual_accounts::pay_to(st, ctx).await?;
    let mut all = customers::load_all(&st.db, ctx).await?;
    all.sort_by_key(|c| c.data.name.to_lowercase());
    let (mut sent, mut failed, mut skipped, mut results, mut more) = (0, 0, 0, Vec::new(), false);
    let chosen = all.iter().filter(|c| ids.is_none_or(|ids| ids.contains(&c.id)));
    for (n, c) in chosen.enumerate() {
        if n >= MAX_RUN {
            more = true;
            break;
        }
        let s = customer_statement(&docs, c, from, to, pay.get(&c.id));
        if !selected(&s, filter) {
            skipped += 1;
            continue;
        }
        let one = SendReq { to: Vec::new(), cc: Vec::new(), subject: None, ..req.clone() };
        let template = if claim.is_some() { crate::messengers::template(st, ctx, c, "statement").await? } else { None };
        let (status, error) = match (template, mailer.as_deref()) {
            (None, None) => continue,
            (None, _) if c.data.email.is_none() => ("no_email", None),
            (template, mailer) => match email_one(st, ctx, mailer, template, &s, c, kind, &one, claim).await {
                Ok(None) => ("already", None),
                Ok(Some(log)) if log.ok => ("sent", None),
                Ok(Some(log)) => ("failed", log.error),
                Err(e) => ("failed", Some(format!("{e:?}"))),
            },
        };
        match status {
            "sent" => sent += 1,
            "already" => skipped += 1,
            _ => failed += 1,
        }
        if status != "already" {
            results.push(json!({ "customer_id": c.id, "name": c.data.name, "status": status, "error": error }));
        }
    }
    ctx.audit(&st.db, "statement.run", json!({ "sent": sent, "failed": failed, "skipped": skipped, "claim": claim }))
        .await;
    Ok(json!({ "sent": sent, "failed": failed, "skipped": skipped, "more": more, "results": results }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunIn {
    /// These customers; absent: every customer the filter keeps.
    customer_ids: Option<Vec<Uuid>>,
    filter: Option<String>,
    from: Option<String>,
    until: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    message: Option<String>,
    language: Option<String>,
}

/// "Send statements": to the chosen customers, or to all the filter keeps. The path ends in `email`, so API tokens need
/// the full scope.
async fn run_route(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<RunIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let (from, to, kind) = period(&req.from, &req.until, "until", &req.kind)?;
    let filter = req.filter.clone().unwrap_or_else(|| "balance".into());
    let mut e = Errors::default();
    if !FILTERS.contains(&filter.as_str()) {
        e.add("filter", "invalid");
    }
    if req.customer_ids.as_ref().is_some_and(|ids| ids.is_empty() || ids.len() > MAX_RUN) {
        e.add("customer_ids", "out_of_range");
    }
    e.finish()?;
    let send = SendReq { message: req.message, language: req.language, ..Default::default() };
    send.validate()?;
    st.guard.hit(&format!("statement-run:{}", ctx.id), 20, 3600).await?;
    Ok(Json(run(&st, &ctx, req.customer_ids.as_deref(), &filter, from, to, &kind, &send, None).await?))
}

/// Statements due this month (sales settings "Monthly statements"): on and after its day, for the last calendar month,
/// to each customer once (`statement:YYYY-MM` claims).
pub async fn automate(st: &AppState, ctx: &CompanyCtx, s: &StatementRun) -> AppResult<Value> {
    let today = invoices::today();
    if !s.enabled || today.day() < s.day {
        return Ok(json!({ "sent": 0, "failed": 0 }));
    }
    let to = today.replace_day(1).expect("day 1 exists") - Duration::days(1);
    let from = to.replace_day(1).expect("day 1 exists");
    let claim = format!("statement:{}", &from.to_string()[..7]);
    let req = SendReq { message: s.message.clone(), ..Default::default() };
    run(st, ctx, None, &s.filter, from, to, &s.kind, &req, Some(&claim)).await
}

/// Monthly statements (sales settings).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct StatementRun {
    pub enabled: bool,
    /// Sent on and after this day of the month (1–28), for the month before.
    pub day: u8,
    /// "activity" or "open".
    #[serde(rename = "type")]
    pub kind: String,
    /// `FILTERS`.
    pub filter: String,
    pub message: Option<String>,
}

impl Default for StatementRun {
    fn default() -> Self {
        Self { enabled: false, day: 1, kind: "activity".into(), filter: "balance".into(), message: None }
    }
}

impl StatementRun {
    pub fn validate(&self, e: &mut Errors) {
        if !(1..=28).contains(&self.day) {
            e.add("statements.day", "out_of_range");
        }
        if !["activity", "open"].contains(&self.kind.as_str()) {
            e.add("statements.type", "invalid");
        }
        if !FILTERS.contains(&self.filter.as_str()) {
            e.add("statements.filter", "invalid");
        }
        e.opt_text("statements.message", &self.message, 2000);
    }
}

// ---------------------------------------------------------------------------
// Credit control
// ---------------------------------------------------------------------------

/// Credit control (sales settings): `off`, `warn` (issued with a warning kept on the document) or `block` (refused, `409
/// credit_limit_exceeded`, unless an owner or admin gives a reason); `include_orders`: confirmed sales orders not yet
/// invoiced count towards the limit.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct CreditControl {
    pub mode: String,
    pub include_orders: bool,
}

impl Default for CreditControl {
    fn default() -> Self {
        Self { mode: "off".into(), include_orders: false }
    }
}

/// Kept on an invoice or sales order that went past its customer's limit or hold: in warn mode, or an owner's or
/// admin's override with its reason.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CreditCheck {
    pub limit: Option<Decimal>,
    pub hold: bool,
    /// What the customer owed and had on order with this document, AED.
    pub exposure: Decimal,
    /// "warned" or "overridden".
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub by: String,
    pub at: String,
}

/// What a customer owes now in AED: its open documents at their own rates (credit lowers it). An issued invoice is owed
/// even dated ahead; a credit note, a payment or a write-off lowers it only from its own date.
pub fn owed_aed(all: &[Stored], customer: Uuid) -> Decimal {
    let today = invoices::today();
    let mine = all.iter().filter(|s| {
        s.issued()
            && !s.doc.deemed
            && s.doc.input.customer_id == Some(customer)
            && (s.kind != "credit_note" || v::parse_date(&s.doc.input.issue_date).is_some_and(|date| date <= today))
    });
    round2(Decimal::ZERO) + mine.map(|s| round2(invoice_open(s, today) * s.doc.fx())).sum::<Decimal>()
}

/// A customer's credit on its page: limit, hold, what it owes, what its open orders hold and the policy.
pub async fn credit_json(st: &AppState, ctx: &CompanyCtx, c: &Customer, all: &[Stored]) -> AppResult<Value> {
    let policy = sales::settings_of(st, ctx).await?.credit;
    let owed = owed_aed(all, c.id);
    let orders =
        if policy.include_orders { crate::orders::open_aed(st, ctx, c.id, None).await? } else { Decimal::ZERO };
    Ok(json!({ "limit": c.data.credit_limit, "hold": c.data.credit_hold, "owed": owed, "orders": orders,
               "exposure": owed + orders, "mode": policy.mode, "include_orders": policy.include_orders }))
}

pub(crate) fn validate_override(ctx: &CompanyCtx, r: &str) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    // A person's exceptional decision (as an excise `override`): an API token needs the full scope, also on an
    // order's status change, whose path does not show it.
    crate::integrations::require_full_scope(&ctx.auth)?;
    let mut e = Errors::default();
    e.text("credit_override_reason", r, 3, 500);
    e.finish()
}

/// Checks a new invoice or confirmed order of `amount` AED against its customer's credit, in the transaction that
/// issues or confirms it: the customer's row is locked first, so two documents at once never both use the same room
/// under the limit. `order`: the order the invoice bills (with the amount it takes off what the order still holds).
/// `Ok(Some)`: past the limit but allowed (warn mode, or overridden with `reason` by an owner or admin), to keep on the
/// document; `Ok(None)`: within it. Every time it is exceeded, the rule event `customer.credit_exceeded` is queued.
#[allow(clippy::too_many_arguments)]
pub async fn credit_check(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    customer: Uuid,
    amount: Decimal,
    order: Option<(Uuid, Decimal)>,
    reason: Option<&str>,
) -> AppResult<Option<CreditCheck>> {
    let policy = sales::settings_of(st, ctx).await?.credit;
    if policy.mode == "off" {
        return Ok(None);
    }
    sqlx::query("SELECT 1 FROM customers WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(customer)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    // Read after the lock (a limit saved meanwhile counts; documents issued meanwhile by the one before us too).
    let Ok(c) = customers::load(&st.db, ctx, customer).await else { return Ok(None) };
    let (limit, hold) = (c.data.credit_limit, c.data.credit_hold);
    if limit.is_none() && !hold {
        return Ok(None);
    }
    let owed = owed_aed(&invoices::load_all(st, ctx).await?, customer);
    let orders =
        if policy.include_orders { crate::orders::open_aed(st, ctx, customer, order).await? } else { Decimal::ZERO };
    let exposure = owed + orders + amount;
    if !hold && limit.is_none_or(|l| exposure <= l) {
        return Ok(None);
    }
    crate::rules::emit(st, ctx.id, "customer", customer, "credit_exceeded", &[], &[]).await;
    let check = |outcome: &str, reason: Option<String>| CreditCheck {
        limit,
        hold,
        exposure,
        outcome: outcome.into(),
        reason,
        by: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
    };
    if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        validate_override(ctx, r)?;
        return Ok(Some(check("overridden", Some(r.to_string()))));
    }
    if policy.mode == "warn" && !hold {
        return Ok(Some(check("warned", None)));
    }
    Err(if hold {
        AppError::conflict(
            "credit_hold",
            "This customer is on credit hold: an owner or admin may go ahead with a reason",
        )
    } else {
        let limit = limit.unwrap_or_default();
        AppError::conflict(
            "credit_limit_exceeded",
            format!(
                "This would take the customer to AED {} against a credit limit of AED {}: an owner or admin may go ahead \
                 with a reason",
                grouped(exposure),
                grouped(limit)
            ),
        )
    })
}

/// Audits a document that went past its customer's credit (once it is committed): ids and the outcome only.
pub async fn audit_check(
    st: &AppState,
    ctx: &CompanyCtx,
    check: Option<&CreditCheck>,
    customer: Option<Uuid>,
    doc: Uuid,
) {
    let Some(c) = check else { return };
    let action = if c.outcome == "overridden" { "customer.credit_override" } else { "customer.credit_exceeded" };
    ctx.audit(&st.db, action, json!({ "customer_id": customer, "doc_id": doc, "outcome": c.outcome })).await;
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/customers/{id}/statement", get(customer_route))
        .route("/api/companies/{cid}/customers/{id}/statement/email", post(email_route))
        .route("/api/companies/{cid}/suppliers/{id}/statement", get(supplier_route))
        .route("/api/companies/{cid}/statements/email", post(run_route))
        .route("/api/companies/{cid}/ledger/reports/aged-receivables", get(aged_receivables))
        .route("/api/companies/{cid}/ledger/reports/aged-payables", get(aged_payables))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoices::{InvoiceDoc, InvoiceInput, Line, Payment, WriteOff};
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn doc(
        kind: &str,
        number: &str,
        date: &str,
        due: Option<&str>,
        price: &str,
        payments: Vec<(&str, &str, bool)>,
    ) -> Stored {
        let customer = Customer {
            id: Uuid::nil(),
            data: customers::CustomerData { name: "Oasis".into(), ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        Stored {
            id: Uuid::new_v4(),
            kind: kind.into(),
            status: "issued".into(),
            number: Some(number.into()),
            doc: InvoiceDoc {
                input: InvoiceInput {
                    kind: kind.into(),
                    customer_id: Some(Uuid::nil()),
                    issue_date: date.into(),
                    due_date: due.map(str::to_string),
                    lines: vec![Line {
                        quantity: Decimal::ONE,
                        unit_price: d(price),
                        tax_category: "S".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                customer: Some(customer),
                payments: payments
                    .into_iter()
                    .map(|(date, amount, applied)| Payment {
                        id: Uuid::new_v4(),
                        date: date.into(),
                        amount: d(amount),
                        applied_with: applied.then(Uuid::new_v4),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            imported: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn buckets_at_their_edges() {
        let b = BUCKETS;
        assert_eq!([0, -5, 1, 30, 31, 45, 60, 61, 90, 91].map(|x| bucket(x, &b)), [0, 0, 1, 1, 2, 2, 2, 3, 3, 4]);
        assert_eq!(bucket(15, &[15, 45]), 1);
        assert_eq!(bucket(16, &[15, 45]), 2);
        assert_eq!(bucket(46, &[15, 45]), 3);
        let labels = bucket_labels(&[15, 45]);
        assert_eq!((labels.len(), labels[3].as_str()), (4, "Over 45 days / أكثر من 45 يومًا"));
    }

    #[test]
    fn every_line_of_a_statement_says_what_it_is() {
        // The kinds of `portal::statement` and `supplier_entries`.
        for kind in [
            "invoice",
            "credit_note",
            "payment",
            "cheque",
            "cheque_returned",
            "refund",
            "write_off",
            "retention",
            "bill",
            "advance",
        ] {
            assert!(!kind_label(kind).is_empty(), "{kind}");
        }
    }

    /// 105,000 due on 9 February 2026 less 10,000 of retention, paid on 5 February: the retention is due when released.
    #[test]
    fn released_retention_is_due_from_its_release() {
        let mut inv =
            doc("invoice", "INV-1", "2026-01-10", Some("2026-02-09"), "100000", vec![("2026-02-05", "95000", false)]);
        inv.doc.input.retention =
            Some(crate::invoices::Retention { percent: d("10"), vat: "upfront".into(), ..Default::default() });
        assert!(invoice_item(&inv, date!(2026 - 12 - 31), false, &BUCKETS).is_none(), "held: not asked for");
        let release = |date: &str, amount: &str| crate::invoices::RetentionEvent {
            date: date.into(),
            amount: d(amount),
            kind: "release".into(),
            ..Default::default()
        };
        inv.doc.retention_events.push(release("2027-01-10", "10000"));
        let item = |s: &Stored, on: Date| invoice_item(s, on, false, &BUCKETS).unwrap();
        let on = item(&inv, date!(2027 - 01 - 10));
        assert_eq!((on.open, on.days, on.bucket, on.due_date.as_deref()), (d("10000.00"), 0, 0, Some("2027-01-10")));
        assert_eq!(item(&inv, date!(2027 - 02 - 10)).days, 31);
        let late = |s: &Stored, on: Date| s.overdue(&s.doc.totals_on(on), on);
        assert_eq!([date!(2027 - 01 - 10), date!(2027 - 01 - 11)].map(|on| late(&inv, on)), [false, true]);
        // In two halves: a payment of 5,000 settles the older one, and the other counts from its own day.
        inv.doc.retention_events = vec![release("2027-01-10", "5000"), release("2027-06-10", "5000")];
        assert_eq!(item(&inv, date!(2027 - 06 - 10)).days, 151, "the older half is still open");
        // The invoice asks for what the statement does: nothing the day before a release, its half from its day on.
        for (on, open) in [
            (date!(2027 - 01 - 09), "0.00"),
            (date!(2027 - 01 - 10), "5000.00"),
            (date!(2027 - 06 - 09), "5000.00"),
            (date!(2027 - 06 - 10), "10000.00"),
        ] {
            assert_eq!((inv.doc.totals_on(on).due, invoice_open(&inv, on)), (d(open), d(open)), "{on}");
        }
        // The cash-flow forecast has each half on its own day.
        assert_eq!(
            crate::forecast::asked(&inv, date!(2027 - 01 - 18)),
            [(Some(date!(2027 - 01 - 10)), d("5000.00")), (Some(date!(2027 - 06 - 10)), d("5000.00"))]
        );
        inv.doc.payments.push(Payment { date: "2027-03-01".into(), amount: d("5000"), ..Default::default() });
        assert_eq!((item(&inv, date!(2027 - 06 - 10)).open, item(&inv, date!(2027 - 06 - 10)).days), (d("5000.00"), 0));
        assert_eq!(inv.doc.totals_on(date!(2027 - 06 - 09)).due, d("0.00"), "paid between the releases");
        // Dated on the day of the second release, it leaves the first one open until then.
        inv.doc.payments.last_mut().unwrap().date = "2027-06-10".into();
        for on in [date!(2027 - 01 - 10), date!(2027 - 06 - 09), date!(2027 - 06 - 10)] {
            assert_eq!((inv.doc.totals_on(on).due, invoice_open(&inv, on)), (d("5000.00"), d("5000.00")), "{on}");
        }
        // While part of the invoice itself is unpaid, it is late since the invoice's own due date.
        inv.doc.payments.clear();
        assert_eq!(item(&inv, date!(2027 - 06 - 10)).due_date.as_deref(), Some("2026-02-09"));
    }

    /// Open items add up to the closing balance; credit applied counts on both documents; payments after the day do
    /// not count; an invoice due 45 days before the day is 31–60 days late.
    #[test]
    fn open_items_add_up_to_the_statement() {
        let inv = doc(
            "invoice",
            "INV-1",
            "2026-09-01",
            Some("2026-10-01"),
            "1000",
            vec![("2026-10-20", "300", false), ("2026-12-01", "100", false)],
        );
        let inv2 = doc("invoice", "INV-2", "2026-10-05", Some("2026-11-04"), "200", vec![("2026-10-10", "105", true)]);
        let cn = doc("credit_note", "CN-1", "2026-10-10", None, "400", vec![("2026-10-10", "105", true)]);
        let as_of = date!(2026 - 11 - 15);
        let docs = [&inv, &inv2, &cn];
        let entries = crate::portal::statement(&docs);
        let items: Vec<Item> = docs.iter().filter_map(|s| invoice_item(s, as_of, false, &BUCKETS)).collect();
        let accounts = accounts(&entries, items, date!(2026 - 10 - 01), as_of);
        let a = &accounts[0];
        assert_eq!(a.opening, d("1050.00"), "INV-1 before the period");
        assert_eq!(a.closing, d("1050.00") - d("300") + d("210.00") - d("420.00"));
        assert_eq!(
            a.items.iter().map(|i| i.open).sum::<Decimal>(),
            a.closing,
            "open items add up to the closing balance"
        );
        let open = |n: &str| a.items.iter().find(|i| i.number == n).unwrap();
        assert_eq!((open("INV-1").open, open("INV-1").days, open("INV-1").bucket), (d("750.00"), 45, 2));
        assert_eq!(
            (open("INV-2").open, open("INV-2").bucket),
            (d("105.00"), 1),
            "the applied credit settles part of it"
        );
        assert_eq!((open("CN-1").open, open("CN-1").bucket), (d("-315.00"), 0), "credit left, never past due");
        assert_eq!(a.aging.iter().copied().sum::<Decimal>(), a.closing);
        // By document date: INV-1 is 75 days old.
        let by_date = invoice_item(&inv, as_of, true, &BUCKETS).unwrap();
        assert_eq!((by_date.days, by_date.bucket), (75, 3));
    }

    /// A receipt recorded before its invoice is booked (one issued before the date-of-supply rule) is an advance; an
    /// invoice booked on its date of supply before the day is open from then, as 1100 holds it.
    #[test]
    fn a_receipt_before_the_invoice_is_booked_is_an_advance() {
        let as_of = date!(2026 - 03 - 31);
        let inv =
            || doc("invoice", "INV-7", "2026-04-02", Some("2026-05-01"), "1000", vec![("2026-03-31", "1050", false)]);
        let early = invoice_item(&inv(), as_of, false, &BUCKETS).unwrap();
        assert_eq!((early.kind, early.open), ("advance", d("-1050.00")));
        let mut supplied = inv();
        (supplied.doc.input.supply_date, supplied.doc.booked_on_supply) = (Some("2026-03-30".into()), true);
        assert!(invoice_item(&supplied, as_of, false, &BUCKETS).is_none(), "booked on 30 March and paid");
        supplied.doc.payments.clear();
        assert_eq!(invoice_item(&supplied, as_of, false, &BUCKETS).unwrap().open, d("1050.00"));
        // On the 31 March statement as 1100 books it, under the date it was issued: the line, the open item and the
        // printed table say 2 April; the balance, the cut-off and ageing by date count from 30 March.
        let aged = invoice_item(&supplied, as_of, true, &BUCKETS).unwrap();
        assert_eq!((aged.date.as_str(), aged.days), ("2026-04-02", 1), "aged by date from the day it was booked");
        let customer = supplied.doc.customer.clone().unwrap();
        let s = customer_statement(&[supplied], &customer, date!(2026 - 03 - 01), as_of, None);
        let a = &s.accounts[0];
        let l = &a.lines[0];
        assert_eq!(
            (l.date.as_str(), l.doc_date.as_deref(), a.closing),
            ("2026-03-30", Some("2026-04-02"), d("1050.00"))
        );
        assert_eq!((a.items[0].date.as_str(), a.items[0].open), ("2026-04-02", d("1050.00")));
        assert_eq!(sheets(&s, "activity")[0].rows[1][0], "2026-04-02");
    }

    #[test]
    fn written_off_debt_is_settled_until_recovered() {
        let mut inv =
            doc("invoice", "INV-9", "2026-01-10", Some("2026-02-09"), "100", vec![("2026-08-01", "52.50", false)]);
        inv.doc.write_offs.push(WriteOff {
            date: "2026-07-20".into(),
            amount: d("105"),
            account: "6950".into(),
            ..Default::default()
        });
        assert_eq!(invoice_open(&inv, date!(2026 - 07 - 19)), d("105.00"));
        assert_eq!(invoice_open(&inv, date!(2026 - 07 - 20)), d("0.00"), "written off: nothing asked");
        assert_eq!(invoice_open(&inv, date!(2026 - 08 - 01)), d("0.00"), "recovered and paid");
        assert!(invoice_item(&inv, date!(2026 - 07 - 25), false, &BUCKETS).is_none());
        assert_eq!(owed_aed(&[inv], Uuid::nil()), d("0.00"));
    }

    #[test]
    fn exposure_counts_invoices_dated_ahead_and_credits_from_their_date() {
        let ahead = (invoices::today() + time::Duration::days(1)).to_string();
        let today = invoices::today().to_string();
        let inv = |date: &str, payments: Vec<(&str, &str, bool)>| doc("invoice", "INV-1", date, None, "1000", payments);
        // 1,050 owed tomorrow is owed now; a receipt dated tomorrow frees nothing yet.
        assert_eq!(owed_aed(&[inv(&ahead, vec![]), inv(&ahead, vec![])], Uuid::nil()), d("2100.00"));
        assert_eq!(owed_aed(&[inv(&ahead, vec![(ahead.as_str(), "1050", false)])], Uuid::nil()), d("1050.00"));
        let credit = |date: &str| doc("credit_note", "CN-1", date, None, "1000", vec![]);
        assert_eq!(owed_aed(&[inv(&today, vec![]), credit(&ahead)], Uuid::nil()), d("1050.00"));
        assert_eq!(owed_aed(&[inv(&today, vec![]), credit(&today)], Uuid::nil()), d("0.00"));
    }

    #[test]
    fn supplier_account_and_open_bills() {
        use crate::expenses::{BillPayment, ExpenseData};
        let bill = |credit: bool, gross: &str, payments: Vec<(&str, &str, bool)>| StoredExpense {
            id: Uuid::new_v4(),
            data: ExpenseData {
                date: "2026-10-01".into(),
                supplier_name: "Gulf Paper".into(),
                document_number: Some(if credit { "SCN-1" } else { "B-1" }.into()),
                net_amount: d(gross),
                treatment: "out_of_scope".into(),
                credit_note: credit,
                due_date: Some("2026-10-31".into()),
                payments: Some(
                    payments
                        .into_iter()
                        .map(|(date, amount, applied)| BillPayment {
                            id: Uuid::new_v4(),
                            date: date.into(),
                            amount: d(amount),
                            applied_with: applied.then(Uuid::new_v4),
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            deferral: None,
        };
        let b = bill(false, "1000", vec![("2026-10-15", "200", true), ("2026-11-20", "300", false)]);
        let cn = bill(true, "200", vec![("2026-10-15", "200", true)]);
        let entries = sorted([&b, &cn].iter().flat_map(|e| supplier_entries(e)).collect());
        let kinds: Vec<(&str, Decimal)> = entries.iter().map(|e| (e.kind, e.amount)).collect();
        assert_eq!(kinds, [("bill", d("1000")), ("credit_note", d("-200")), ("payment", d("-300"))]);
        let at = date!(2026 - 11 - 15);
        assert_eq!((purchase_open(&b, at), purchase_open(&cn, at)), (d("800"), d("0")), "credit applied on both");
        assert_eq!(purchase_open(&b, date!(2026 - 11 - 20)), d("500"), "paid that day");
        let item = purchase_item(&b, None, at, false, &BUCKETS, false).unwrap();
        assert_eq!((item.kind, item.days, item.bucket, item.party.as_str()), ("bill", 15, 1, "Gulf Paper"));
        assert_eq!(purchase_open(&b, date!(2026 - 09 - 30)), Decimal::ZERO, "not yet received");
    }

    #[test]
    fn summary_rows_per_party_and_currency() {
        let item = |party: &str, currency: &str, open: &str, aed: &str, bucket: usize| Item {
            doc_id: Uuid::new_v4(),
            party_id: None,
            party: party.into(),
            kind: "invoice",
            number: String::new(),
            date: String::new(),
            due_date: None,
            currency: currency.into(),
            total: d(open),
            open: d(open),
            aed: d(aed),
            days: 0,
            bucket,
        };
        let items = [
            item("Oasis", "AED", "100", "100", 0),
            item("oasis", "AED", "50", "50", 2),
            item("Oasis", "USD", "10", "36.73", 4),
        ];
        let (rows, totals, total) = summarize(&items, &BUCKETS);
        assert_eq!(rows.len(), 2, "one row per currency");
        assert_eq!(rows[0].amounts, [d("100"), d("0"), d("50"), d("0"), d("0")]);
        assert_eq!((rows[1].total, rows[1].total_aed), (d("10"), d("36.73")));
        assert_eq!(totals[4], d("36.73"));
        assert_eq!(total, d("186.73"));
    }
}
