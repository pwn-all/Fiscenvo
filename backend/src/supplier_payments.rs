//! Paying suppliers (docs/SUPPLIERS.md "Paying suppliers"): approved bills that are due are put in a payment
//! batch for one bank account, which becomes a file for the bank: ISO 20022 `pain.001.001.03` (customer credit
//! transfer initiation) or a CSV in the column layout the bank asks for. Nothing is paid by the app: the member
//! uploads the file to their bank and marks the batch sent; its bills show "payment in progress" until the bank
//! line is reconciled (`bank.rs`: a line matched to the batch, or to its bills, records each bill as paid from
//! that account on the line's date). Above an amount the owner sets, a second member approves a batch before
//! its file can be made (maker-checker). Remittance advice goes to suppliers by email and in their portal.
//!
//! A bill is an approved purchase that is still owed: entered as "paid later" with a payment date today or
//! later, or an open bill brought over from another app. Cash, card and employee-paid purchases are paid
//! already. Open supplier credit notes of a supplier in a batch are set against its bills (`create_batch`): its
//! transfer pays the rest, and the bank match settles bills and credit notes on one date.
//!
//! Through the bank (docs/BANK-PAYMENTS.md): where the owner allows it and the paying account is mapped to a bank
//! connection whose bridge offers payments, an owner or admin sends an approved batch to the bank instead of a file
//! (`send_bank`), one instruction per transfer with its idempotency key; utility bills are paid the same way from a
//! batch of method `biller`. The bank's statuses come back on the batch and its bills (`check_bank`, also from
//! `automate`); a rejected payment takes its bills out of the batch, open again; the bank line still pays the bills.

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::bankfeeds::{self, Fail, PayRoute};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::mail::Outgoing;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::suppliers;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, invoices, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "payment_batches.data",
        aad: "payment_batches",
        select: "SELECT id, data FROM payment_batches WHERE company_id = $1",
        update: "UPDATE payment_batches SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "payment_batch_settings.data",
        aad: "payment_batch_settings",
        select: "SELECT company_id AS id, data FROM payment_batch_settings WHERE company_id = $1",
        update: "UPDATE payment_batch_settings SET data = $2 WHERE company_id = $1",
    },
];

/// Bills in one batch at most (one bank file).
const MAX_BILLS: usize = 500;

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// What a CSV column holds. `fixed` is a constant (`value`), e.g. a purpose code or a product code the bank
/// asks for on every line.
pub const CSV_FIELDS: [&str; 17] = [
    "creditor_name",
    "creditor_iban",
    "creditor_bic",
    "creditor_country",
    "supplier_trn",
    "amount",
    "currency",
    "execution_date",
    "end_to_end_id",
    "remittance",
    "bill_numbers",
    "debtor_name",
    "debtor_iban",
    "debtor_bic",
    "batch_number",
    "email",
    "fixed",
];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CsvColumn {
    pub header: String,
    pub field: String,
    pub value: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct CsvLayout {
    /// `,`, `;`, a tab or `|`.
    pub delimiter: String,
    pub header: bool,
    pub columns: Vec<CsvColumn>,
}

impl Default for CsvLayout {
    fn default() -> Self {
        let col = |header: &str, field: &str| CsvColumn { header: header.into(), field: field.into(), value: None };
        Self {
            delimiter: ",".into(),
            header: true,
            columns: vec![
                col("Beneficiary name", "creditor_name"),
                col("Beneficiary IBAN", "creditor_iban"),
                col("Beneficiary BIC", "creditor_bic"),
                col("Amount", "amount"),
                col("Currency", "currency"),
                col("Value date", "execution_date"),
                col("Reference", "end_to_end_id"),
                col("Payment details", "remittance"),
            ],
        }
    }
}

impl CsvLayout {
    fn validate(&self, e: &mut Errors) {
        if ![",", ";", "\t", "|"].contains(&self.delimiter.as_str()) {
            e.add("csv.delimiter", "invalid");
        }
        if self.columns.is_empty() || self.columns.len() > 30 {
            e.add("csv.columns", "out_of_range");
        }
        for (i, c) in self.columns.iter().enumerate() {
            e.text(&format!("csv.columns.{i}.header"), &c.header, 0, 60);
            if !CSV_FIELDS.contains(&c.field.as_str()) {
                e.add(format!("csv.columns.{i}.field"), "invalid");
            }
            if c.field == "fixed" {
                e.text(&format!("csv.columns.{i}.value"), c.value.as_deref().unwrap_or(""), 1, 100);
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Batches above this total (AED) need a second member's approval; `None`: never.
    pub approval_threshold_aed: Option<Decimal>,
    pub csv: CsvLayout,
    /// The owner lets owners and admins send approved batches through the company's bank connection.
    pub bank_payments: bool,
    /// Purpose of payment code sent with bank transfers (three capital letters), where the bank's scheme needs one.
    pub bank_purpose: Option<String>,
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM payment_batch_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map(|d| open_doc(&ctx.dek, "payment_batch_settings", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

// ---------------------------------------------------------------------------
// Bills
// ---------------------------------------------------------------------------

/// What a bill still owes the supplier in its currency: what its payments and applied credit left (a supplier credit
/// note: what is still to come back). A purchase paid when bought, its total less self-assessed VAT (owed to the FTA).
pub fn payable(e: &StoredExpense) -> Decimal {
    round2(if e.is_bill() { e.open_balance() } else { crate::bank::to_supplier(&e.data) })
}

/// When a bill is still owed by the books: `Some(due date)` (none for a bill brought over without one).
pub fn owed(e: &StoredExpense) -> Option<Option<String>> {
    if e.data.credit_note { None } else { open(e) }
}

/// When a purchase is still open in the books, a bill still owed or a supplier credit note whose money is still
/// to come back: approved, a bill (`StoredExpense::is_bill`) with something left, `Some(due date)`, that of retention
/// its release (`StoredExpense::due_on`). It stays open past its due date until a payment is recorded.
fn open(e: &StoredExpense) -> Option<Option<String>> {
    let left = e.open_balance();
    (e.booked() && e.is_bill() && left > Decimal::ZERO)
        .then(|| e.due_on(left, invoices::today()).map(|d| d.to_string()))
}

#[derive(Clone, Debug)]
pub struct BatchRef {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    /// The profile a sent or paid batch paid the bill to, while the bill is still that supplier's
    /// (`Item::same_supplier`); one not sent yet pins nothing (`unchanged` checks it).
    pub payee: Option<Uuid>,
    /// What the bank said of the bill's payment, when the batch went through the bank (`BankPayment::status`).
    pub bank: Option<String>,
}

/// A purchase as a bill to pay, with its payment state: `unpaid`, `on_hold` (unpaid, held by its purchase order's
/// matching until approved: `approvals::held`), `scheduled` (in a batch not sent yet), `in_progress` (sent to the bank,
/// not reconciled yet) or `paid`.
pub struct BillRow {
    pub e: StoredExpense,
    pub state: &'static str,
    pub due: Option<String>,
    pub amount: Decimal,
    pub batch: Option<BatchRef>,
}

impl BillRow {
    /// Historical supplier amount, including settled bills. Keep `amount` for batch selection.
    pub fn original_amount(&self) -> Decimal {
        round2(self.e.payable_amount())
    }

    pub fn outstanding(&self) -> Decimal {
        if self.e.is_bill() { self.amount } else { round2(Decimal::ZERO) }
    }

    pub fn to_json(&self) -> Value {
        let d = &self.e.data;
        json!({
            "id": self.e.id, "supplier_name": d.supplier_name, "supplier_trn": d.supplier_trn,
            "number": d.document_number, "date": d.date, "due_date": self.due, "currency": d.currency,
            "original_amount": self.original_amount(), "outstanding": self.outstanding(),
            "amount": self.amount, "state": self.state, "paid_at": (self.state == "paid").then(|| self.e.settled_on().map(|p| p.to_string())).flatten(),
            "overdue": matches!(self.state, "unpaid" | "on_hold") && self.due.as_deref().and_then(v::parse_date).is_some_and(|d| d < invoices::today()),
            "batch": self.batch.as_ref().map(|b| json!({ "id": b.id, "number": b.number, "status": b.status, "bank": b.bank })),
        })
    }
}

/// Approved purchases (not supplier credit notes, nor advances: money held, no bill) with their payment state,
/// newest first.
pub async fn bills(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<BillRow>> {
    let items = live_items(st, ctx).await?;
    let purchases = expenses::load_range(st, ctx, None, None).await?;
    let decisions = crate::approvals::latest(st, ctx, &["bill"]).await?;
    Ok(purchases
        .into_iter()
        .filter(|e| !e.data.credit_note && e.data.category != "supplier_advance")
        .map(|e| {
            let due = owed(&e);
            // Paid is the history of the instruction. A returned cheque can leave debt again.
            let batch = items.get(&e.id).filter(|i| i.status != "paid" || due.is_none()).map(|i| BatchRef {
                id: i.batch_id,
                number: i.number.clone(),
                status: i.status.clone(),
                payee: i
                    .item
                    .supplier_id
                    .filter(|_| matches!(i.status.as_str(), "sent" | "paid") && i.item.same_supplier(&e.data)),
                bank: i.bank.clone(),
            });
            let state = match batch.as_ref().map(|b| b.status.as_str()) {
                Some("paid") => "paid",
                Some("sent") => "in_progress",
                Some(_) => "scheduled",
                None if due.is_some() && crate::approvals::held(decisions.get(&e.id), &e) => "on_hold",
                None if due.is_some() => "unpaid",
                None => "paid",
            };
            BillRow { amount: payable(&e), due: due.flatten(), state, batch, e }
        })
        .collect())
}

/// `bills`, once open bills without a supplier profile were linked to theirs (`suppliers::link_bills`).
pub async fn linked_bills(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<BillRow>> {
    let rows = bills(st, ctx).await?;
    if suppliers::link_bills(st, ctx, &rows, false).await? { bills(st, ctx).await } else { Ok(rows) }
}

/// Open supplier credit notes no live batch holds and no bank line settled, oldest first, with the profile each
/// is set against: its link, else the one profile that fits it (`suppliers::payee`, as an older bill is linked).
async fn open_credits(
    st: &AppState,
    ctx: &CompanyCtx,
    profiles: &[suppliers::Profile],
) -> AppResult<Vec<(StoredExpense, Uuid)>> {
    let items = live_items(st, ctx).await?;
    let mut out: Vec<(StoredExpense, Uuid)> = expenses::load_range(st, ctx, None, None)
        .await?
        .into_iter()
        .filter(|e| e.data.credit_note && open(e).is_some() && !items.contains_key(&e.id))
        .filter_map(|e| {
            let d = &e.data;
            let p = d
                .supplier_id
                .or_else(|| suppliers::payee(profiles, d.supplier_trn.as_deref(), &d.supplier_name).map(|p| p.id))?;
            Some((e, p))
        })
        .collect();
    out.sort_by(|a, b| (&a.0.data.date, a.0.created_at).cmp(&(&b.0.data.date, b.0.created_at)));
    Ok(out)
}

/// The profile a bill is linked to.
fn profile_of<'a>(profiles: &'a [suppliers::Profile], e: &StoredExpense) -> Option<&'a suppliers::Profile> {
    profiles.iter().find(|p| Some(p.id) == e.data.supplier_id)
}

// ---------------------------------------------------------------------------
// Batches
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Item {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    pub expense_id: Uuid,
    pub supplier_id: Option<Uuid>,
    pub supplier_name: String,
    pub supplier_trn: Option<String>,
    pub country: String,
    pub iban: String,
    pub bic: Option<String>,
    pub email: Option<String>,
    pub bill_number: Option<String>,
    pub bill_date: String,
    /// What the batch pays for this bill, in the batch currency; negative for a supplier credit note set against
    /// the bills of its transfer.
    pub amount: Decimal,
    /// The transfer that pays it: one per supplier account, `{batch number}-{n}`.
    pub end_to_end: String,
    /// A batch sent before bills had payments: its payment before a transfer its credit notes cover was settled
    /// then, restored by a cancel. Now `set_off` applies the credit notes and a cancel takes that back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned: Option<expenses::Paid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BatchData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debtor_city: Option<String>,
    pub execution_date: String,
    pub currency: String,
    pub items: Vec<Item>,
    pub note: Option<String>,
    pub created_by_name: String,
    pub approved_by_name: Option<String>,
    pub approved_at: Option<String>,
    pub sent_at: Option<String>,
    pub remitted_at: Option<String>,
    /// When its bank file was first downloaded: from then on it is never sent through the bank as well.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_at: Option<String>,
    /// AED per unit of the batch currency when it was made (the approval threshold is in AED).
    pub rate: Decimal,
    /// `cheque`: paid by cheques, one per supplier, issued when the batch is marked sent (`cheques.rs`); empty: a
    /// transfer file.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    /// The cheques a batch paid by cheque issued.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cheques: Vec<Uuid>,
    /// Method `biller`: the utility bill paid through the bank.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub biller: Option<BillerData>,
    /// Sent through the company's bank connection: its instructions and what the bank said of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank: Option<BankSend>,
}

/// Who a utility bill batch pays: the bridge's biller and the company's account there.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BillerData {
    pub biller: String,
    pub name: String,
    pub consumer_number: String,
    pub bill_type: Option<String>,
    /// Some billers' PIN for the account: sent to the bank, never shown again.
    pub auth_code: Option<String>,
    /// What the biller said was due when it was checked.
    pub amount_due: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BankSend {
    /// The bank connection (`bank_feeds`) and provider it went through.
    pub feed: Uuid,
    pub provider: String,
    pub provider_name: String,
    /// The bridge said this provider is a bank's test environment when it was sent.
    pub sandbox: bool,
    pub purpose: Option<String>,
    pub sent_by_name: String,
    /// When it was sent, and sent again after an unanswered attempt.
    pub attempts: Vec<String>,
    pub checked_at: Option<String>,
    pub payments: Vec<BankPayment>,
}

/// One instruction: a transfer of the batch (`Item::end_to_end`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BankPayment {
    pub end_to_end: String,
    /// `{batch id}:{end_to_end}`: the bank's reference is derived from it, so sending it again never pays twice.
    pub key: String,
    pub amount: Decimal,
    /// `unknown` (no answer yet), `pending`, `completed`, `rejected` (final, nothing paid) or `not_sent` (the bank has
    /// nothing under the key a while after it was sent).
    pub status: String,
    pub reference: Option<String>,
    pub reason: Option<String>,
    /// The bills and credit notes a rejection took out of the batch: they can be paid again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub released: Vec<Item>,
}

impl BankPayment {
    fn outstanding(&self) -> bool {
        matches!(self.status.as_str(), "unknown" | "not_sent")
    }
}

impl BankSend {
    /// The bank may hold or have paid something of it: no cancelling.
    pub fn live(&self) -> bool {
        self.payments.iter().any(|p| matches!(p.status.as_str(), "unknown" | "pending" | "completed"))
    }

    /// Another attempt at `at`: what the bank did not receive (`not_sent`) goes again, so it is `unknown` until the
    /// bank answers, as on the first send (a lost answer must not leave it cancellable or unasked).
    fn resend(&mut self, at: String) {
        self.attempts.push(at);
        for p in self.payments.iter_mut().filter(|p| p.status == "not_sent") {
            p.status = "unknown".into();
        }
    }

    /// The batch key its instructions went under, from their keys: a restored backup gives the batch a new id but keeps
    /// the keys, and the bank knows the batch by the first.
    fn batch_key(&self) -> &str {
        self.payments.first().and_then(|p| p.key.split_once(':')).map_or("", |(batch, _)| batch)
    }
}

impl Item {
    /// Whether the bill is still what this item pays: approved, owing this amount in the batch currency, linked
    /// to this supplier profile. An edit since (another supplier or amount, sent back for approval, an admin's new
    /// link) would pay the wrong one.
    pub fn pays(&self, e: &StoredExpense, currency: &str) -> bool {
        let d = &e.data;
        // A credit note set against the bills is a negative item, of what was left of it or a part.
        let fits = if d.credit_note {
            self.amount < Decimal::ZERO && -self.amount <= payable(e)
        } else {
            self.amount == payable(e)
        };
        e.booked() && d.currency == currency && fits && self.same_supplier(d)
    }

    /// The bill is linked to this item's profile; one from before links (none yet) is still the supplier the batch
    /// froze (TRN, else name), as batches made then checked it.
    pub fn same_supplier(&self, d: &crate::expenses::ExpenseData) -> bool {
        match d.supplier_id {
            Some(id) => self.supplier_id == Some(id),
            None => suppliers::same(
                self.supplier_trn.as_deref(),
                &self.supplier_name,
                d.supplier_trn.as_deref(),
                &d.supplier_name,
            ),
        }
    }
}

impl BatchData {
    pub fn total(&self) -> Decimal {
        self.items.iter().map(|i| i.amount).sum()
    }

    pub fn total_aed(&self) -> Decimal {
        round2(self.total() * self.rate)
    }

    /// How many bills it pays (the other items are credit notes).
    pub fn bills(&self) -> usize {
        self.items.iter().filter(|i| i.amount > Decimal::ZERO).count()
    }
}

/// One transfer of the file: a supplier's bank account and the bills it pays.
#[derive(Debug)]
pub struct Transfer<'a> {
    pub items: Vec<&'a Item>,
    pub amount: Decimal,
}

impl Transfer<'_> {
    fn first(&self) -> &Item {
        self.items[0]
    }

    /// Unstructured remittance information: the supplier's invoice numbers (ISO 20022 Max140Text).
    fn remittance(&self) -> String {
        let numbers: Vec<String> = self
            .items
            .iter()
            .map(|i| i.bill_number.clone().unwrap_or_else(|| format!("Bill {}", i.bill_date)))
            .collect();
        numbers.join(", ").chars().take(140).collect()
    }
}

/// The transfers its credit notes cover (nothing to pay): left out of the bank files, settled when sent.
fn covered(items: &[Item]) -> HashSet<String> {
    transfers(items).iter().filter(|t| t.amount.is_zero()).map(|t| t.first().end_to_end.clone()).collect()
}

/// Sets the credit notes of covered transfers (nothing to pay) against their bills on the day the batch is sent (or
/// paid without being marked sent), inside the transaction that writes the batch: credit applied on both documents,
/// recorded by the batch, so no money moves and no bank line ever pays them. A cancel takes it back.
async fn set_off(st: &AppState, tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Batch) -> AppResult<()> {
    let covered = covered(&b.data.items);
    let mine = |i: &&Item| covered.contains(&i.end_to_end) && i.planned.is_none();
    let ids: Vec<Uuid> = b.data.items.iter().filter(mine).map(|i| i.expense_id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    // Settled today: never in closed books, as a cancel (`unset_off`) could not take it back there.
    let day = invoices::today();
    crate::filings::ensure_books_open(&st.db, ctx.id, [day]).await?;
    expenses::lock_rows(&mut *tx, ctx, &ids).await?;
    let today = day.to_string();
    for e2e in &covered {
        let of = |credit: bool| -> Vec<(Uuid, Decimal)> {
            let items = b.data.items.iter().filter(mine).filter(|i| i.end_to_end == *e2e);
            items.filter(|i| (i.amount < Decimal::ZERO) == credit).map(|i| (i.expense_id, i.amount.abs())).collect()
        };
        let mut credits = of(true);
        for (bill, mut need) in of(false) {
            for (credit, left) in credits.iter_mut().filter(|c| !c.1.is_zero()) {
                let amount = need.min(*left);
                if amount.is_zero() {
                    break;
                }
                let applied = expenses::BillPayment {
                    id: Uuid::now_v7(),
                    date: today.clone(),
                    amount,
                    method: "set_off".into(),
                    reference: Some(b.number.clone()),
                    account: None,
                    applied_with: Some(*credit),
                    by: Some(b.id),
                    rate: None,
                    rate_missing: None,
                    cheque: None,
                    cheque_date: None,
                    reverse_settlement: false,
                    cash_funded: false,
                    paid_on: None,
                    credited_vat: None,
                    cleared: None,
                    voucher: None,
                };
                let other = expenses::BillPayment { applied_with: Some(bill), ..applied.clone() };
                // The credit note first: at another exchange rate its rate goes on the bill's entry, and the bill books
                // the difference (B063, `ledger::applied_bill_fx`).
                let mut rate = None;
                let mut note = None;
                for (id, mut p) in [(*credit, other), (bill, applied)] {
                    expenses::change_payments(st, &mut *tx, ctx, id, false, |e, list| {
                        if p.amount > e.open_balance() || !e.booked() {
                            return Err(batch_changed());
                        }
                        expenses::ensure_payable_on(e, day)?;
                        if let Some(credit) = &note {
                            p.credited_vat = e.data.credited_vat(credit, p.amount);
                        } else {
                            note = Some(e.data.clone());
                        }
                        p.rate = rate.filter(|r| *r != e.data.fx());
                        rate = Some(e.data.fx());
                        list.push(p);
                        Ok(())
                    })
                    .await?;
                }
                (need, *left) = (need - amount, *left - amount);
            }
        }
    }
    Ok(())
}

/// Takes back what the batch recorded on its bills and credit notes (`set_off`), and restores the payments a batch
/// sent before bills had payments kept in `planned`; every day these reach must be open.
async fn unset_off(st: &AppState, tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Batch) -> AppResult<()> {
    let ids: Vec<Uuid> = b.data.items.iter().map(|i| i.expense_id).collect();
    expenses::lock_rows(&mut *tx, ctx, &ids).await?;
    for i in &b.data.items {
        if let Some(p) = &i.planned {
            let now = expenses::load_locked(&mut *tx, ctx, i.expense_id, true).await?;
            let days = [now.data.paid_date(), p.at.as_deref().and_then(v::parse_date)];
            crate::filings::ensure_books_open(&st.db, ctx.id, days.into_iter().flatten()).await?;
            expenses::set_paid_tx(&mut *tx, ctx, i.expense_id, p.clone(), true, false).await?;
            continue;
        }
        let now = expenses::load_locked(&mut *tx, ctx, i.expense_id, true).await?;
        let days: Vec<Date> =
            now.data.paid().iter().filter(|p| p.by == Some(b.id)).filter_map(|p| v::parse_date(&p.date)).collect();
        if days.is_empty() {
            continue;
        }
        crate::filings::ensure_books_open(&st.db, ctx.id, days).await?;
        expenses::change_payments(st, &mut *tx, ctx, i.expense_id, true, |_, list| {
            list.retain(|p| p.by != Some(b.id));
            Ok(())
        })
        .await?;
    }
    Ok(())
}

fn batch_changed() -> AppError {
    AppError::conflict("batch_changed", "This payment batch was changed meanwhile; reload it")
}

/// Bills of one supplier account travel as one transfer, in the order they were added.
pub fn transfers(items: &[Item]) -> Vec<Transfer<'_>> {
    group_items(items, false)
}

// A frozen transfer can name several suppliers using the same collection account.
// Keep its bank identity for settlement, but disclose only each supplier's share.
pub(crate) fn remittances(items: &[Item]) -> Vec<Transfer<'_>> {
    group_items(items, true)
}

fn group_items(items: &[Item], separate: bool) -> Vec<Transfer<'_>> {
    let mut out: Vec<Transfer> = Vec::new();
    for i in items {
        match out
            .iter_mut()
            .find(|t| t.first().end_to_end == i.end_to_end && (!separate || t.first().supplier_id == i.supplier_id))
        {
            Some(t) => {
                t.amount += i.amount;
                t.items.push(i);
            }
            None => out.push(Transfer { items: vec![i], amount: i.amount }),
        }
    }
    out
}

pub struct Batch {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub account_id: Uuid,
    pub created_by: Option<Uuid>,
    pub approved_by: Option<Uuid>,
    pub data: BatchData,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

const COLUMNS: &str = "id, number, status, account_id, created_by, approved_by, data, created_at, updated_at";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Batch> {
    let id: Uuid = r.get("id");
    Ok(Batch {
        id,
        number: r.get("number"),
        status: r.get("status"),
        account_id: r.get("account_id"),
        created_by: r.get("created_by"),
        approved_by: r.get("approved_by"),
        data: open_doc(&ctx.dek, "payment_batches", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

pub(crate) async fn sent_batches(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Batch>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM payment_batches WHERE company_id = $1 AND status = 'sent' ORDER BY created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

pub async fn load_batches(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Batch>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM payment_batches WHERE company_id = $1 ORDER BY created_at DESC LIMIT 500"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

async fn load_batch(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Batch> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM payment_batches WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// Moves a batch from one of `from` to `to` with its data, unless someone changed it since it was read.
async fn transition(st: &AppState, ctx: &CompanyCtx, b: &mut Batch, from: &[&str], to: &str) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, b).await?;
    transition_tx(&mut tx, ctx, b, from, to).await?;
    tx.commit().await?;
    b.status = to.into();
    Ok(())
}

/// The batch's row lock inside `tx`, taken before anything the batch decides is written: `409 batch_changed` unless it
/// is still the version `b` was read at.
async fn lock(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Batch) -> AppResult<()> {
    let at: Option<OffsetDateTime> =
        sqlx::query_scalar("SELECT updated_at FROM payment_batches WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(b.id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
    if at != Some(b.updated_at) {
        return Err(batch_changed());
    }
    Ok(())
}

/// `transition`'s write inside `tx`, the batch locked (`lock`); the caller commits and sets `b.status`.
async fn transition_tx(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    b: &mut Batch,
    from: &[&str],
    to: &str,
) -> AppResult<()> {
    if !from.contains(&b.status.as_str()) {
        return Err(AppError::conflict("batch_status", format!("Not possible for a batch that is {}", b.status)));
    }
    b.updated_at = sqlx::query_scalar(
        "UPDATE payment_batches SET status = $3, approved_by = $4, data = $5, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(b.id)
    .bind(ctx.id)
    .bind(to)
    .bind(b.approved_by)
    .bind(seal_doc(&ctx.dek, "payment_batches", b.id, &b.data))
    .bind(b.updated_at)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(batch_changed)?;
    if matches!(to, "cancelled" | "paid") {
        sqlx::query("UPDATE payment_batch_items SET live = false WHERE batch_id = $1")
            .bind(b.id)
            .execute(&mut *tx)
            .await?;
    } else if to == "sent" {
        // A reset reopens the transfers, but credit already set off stays applied.
        let covered = covered(&b.data.items);
        let reserved: Vec<_> =
            b.data.items.iter().filter(|i| reserves(i, to, &covered)).map(|i| i.expense_id).collect();
        sqlx::query("UPDATE payment_batch_items SET live = (expense_id = ANY($2)) WHERE batch_id = $1")
            .bind(b.id)
            .bind(&reserved)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Who may approve: an admin or the owner other than the member who made the batch.
fn can_approve(ctx: &CompanyCtx, b: &Batch) -> bool {
    ctx.role >= Role::Admin && b.created_by != Some(ctx.auth.user_id)
}

fn summary(ctx: &CompanyCtx, b: &Batch, accounts: &HashMap<Uuid, String>) -> Value {
    let suppliers: HashSet<String> = b
        .data
        .items
        .iter()
        .map(|i| if b.data.method.is_empty() { i.iban.clone() } else { format!("{:?}", i.supplier_id) })
        .collect();
    json!({
        "id": b.id, "number": b.number, "status": b.status, "account_id": b.account_id,
        "account_name": accounts.get(&b.account_id), "currency": b.data.currency, "total": b.data.total(),
        "total_aed": b.data.total_aed(), "bills": b.data.bills(), "credit_notes": b.data.items.len() - b.data.bills(),
        "suppliers": suppliers.len(),
        "execution_date": b.data.execution_date, "note": b.data.note, "created_by_name": b.data.created_by_name,
        "approved_by_name": b.data.approved_by_name, "approved_at": b.data.approved_at, "sent_at": b.data.sent_at,
        "remitted_at": b.data.remitted_at, "file_at": b.data.file_at, "created_at": rfc3339(b.created_at), "updated_at": rfc3339(b.updated_at),
        "can_approve": b.status == "pending" && can_approve(ctx, b),
        "method": if b.data.method.is_empty() { "transfer" } else { b.data.method.as_str() }, "cheques": b.data.cheques,
        "bank": b.data.bank.as_ref().map(|s| json!({
            "provider_name": s.provider_name, "sandbox": s.sandbox, "sent_by_name": s.sent_by_name, "attempts": s.attempts,
            "checked_at": s.checked_at, "purpose": s.purpose, "live": s.live(),
            "payments": s.payments.iter().map(|p| json!({ "end_to_end": p.end_to_end, "amount": p.amount, "status": p.status,
                "reference": p.reference, "reason": p.reason, "released": p.released })).collect::<Vec<_>>(),
        })),
        // The PIN some billers ask for is never shown again.
        "biller": b.data.biller.as_ref().map(|x| json!({ "biller": x.biller, "name": x.name, "consumer_number": x.consumer_number,
            "bill_type": x.bill_type, "has_auth_code": x.auth_code.is_some(), "amount_due": x.amount_due })),
    })
}

fn detail(ctx: &CompanyCtx, b: &Batch, accounts: &HashMap<Uuid, String>) -> Value {
    let mut out = summary(ctx, b, accounts);
    out["items"] = json!(b.data.items);
    out
}

async fn account_names(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    Ok(crate::bank::account_names(st, ctx).await?.into_iter().map(|(id, name, _)| (id, name)).collect())
}

// ---------------------------------------------------------------------------
// Bank reconciliation (bank.rs)
// ---------------------------------------------------------------------------

/// A bill's place in a live (not cancelled) batch.
pub struct LiveItem {
    pub batch_id: Uuid,
    pub number: String,
    pub status: String,
    pub account_id: Uuid,
    pub currency: String,
    pub item: Item,
    /// In a transfer its credit notes cover: settled when the batch is sent, never by a bank line.
    pub covered: bool,
    /// Its transfer's status at the bank, when the batch went through it.
    pub bank: Option<String>,
}

/// A credit already applied has its allocation on the documents. The remaining balance
/// can pay another batch even if another transfer in this one still awaits the bank.
fn reserves(i: &Item, status: &str, covered: &HashSet<String>) -> bool {
    status != "paid" && !(status == "sent" && i.amount < Decimal::ZERO && covered.contains(&i.end_to_end))
}

/// Active reservations, plus the last paid batch of a bill for its supplier history.
pub async fn live_items(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, LiveItem>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM payment_batches WHERE company_id = $1 AND status <> 'cancelled' ORDER BY (status = 'paid') DESC, created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = HashMap::new();
    for r in &rows {
        let b = decode(ctx, r)?;
        let covered = covered(&b.data.items);
        for i in &b.data.items {
            if i.amount < Decimal::ZERO && !reserves(i, &b.status, &covered) {
                continue;
            }
            out.insert(
                i.expense_id,
                LiveItem {
                    batch_id: b.id,
                    number: b.number.clone(),
                    status: b.status.clone(),
                    account_id: b.account_id,
                    currency: b.data.currency.clone(),
                    item: i.clone(),
                    covered: covered.contains(&i.end_to_end),
                    bank: b.data.bank.as_ref().and_then(|s| {
                        s.payments.iter().find(|p| p.end_to_end == i.end_to_end).map(|p| p.status.clone())
                    }),
                },
            );
        }
    }
    Ok(out)
}

/// A batch the bank may have paid (approved or sent), for the bank line suggestions.
pub struct Candidate {
    pub id: Uuid,
    pub number: String,
    pub account_id: Uuid,
    pub currency: String,
    pub total: Decimal,
    pub date: Date,
}

pub async fn payable_batches(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Candidate>> {
    Ok(load_batches(st, ctx)
        .await?
        .into_iter()
        // A batch paid by cheque leaves the bank cheque by cheque (`cheques.rs`), never as one debit.
        .filter(|b| matches!(b.status.as_str(), "approved" | "sent") && b.data.method != "cheque")
        .map(|b| Candidate {
            id: b.id,
            total: b.data.total(),
            date: v::parse_date(&b.data.execution_date).unwrap_or(Date::MIN),
            number: b.number,
            account_id: b.account_id,
            currency: b.data.currency,
        })
        .collect())
}

/// The bills a bank line of `account` pays when it is matched to the whole batch: `(expense, amount)`.
pub async fn batch_bills(st: &AppState, ctx: &CompanyCtx, id: Uuid, account: Uuid) -> AppResult<Vec<(Uuid, Decimal)>> {
    let b = load_batch(st, ctx, id).await.map_err(|_| AppError::field("links", "invalid"))?;
    if !matches!(b.status.as_str(), "approved" | "sent") {
        return Err(AppError::field("links", "batch_not_payable"));
    }
    if b.account_id != account {
        return Err(AppError::field("links", "wrong_account"));
    }
    let covered = covered(&b.data.items);
    Ok(b.data.items.iter().filter(|i| !covered.contains(&i.end_to_end)).map(|i| (i.expense_id, i.amount)).collect())
}

/// Whether batch `b` changes now that bank lines matched or released its bills: `Some(true)` it is paid (all its bills
/// matched), `Some(false)` sent again (one released), `None` it stays as it is.
async fn settlement(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Batch) -> AppResult<Option<bool>> {
    let covered = covered(&b.data.items);
    let links = crate::bank::batch_links(tx, ctx, b.id).await?;
    let all = b
        .data
        .items
        .iter()
        .filter(|i| !covered.contains(&i.end_to_end))
        .all(|i| links.get(&i.expense_id) == Some(&Some(i.amount)));
    let from: &[&str] = if all { &["approved", "sent"] } else { &["paid"] };
    Ok(from.contains(&b.status.as_str()).then_some(all))
}

/// Locks batches `ids` in `tx` and then their purchases with the caller's `bills`: a batch is always locked before its
/// purchases, each in id order.
pub(crate) async fn lock_batches(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
    bills: &[Uuid],
) -> AppResult<()> {
    let mut all = bills.to_vec();
    if !ids.is_empty() {
        sqlx::query("SELECT id FROM payment_batches WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .bind(ids)
            .fetch_all(&mut *tx)
            .await?;
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT expense_id FROM payment_batch_items WHERE company_id = $1 AND batch_id = ANY($2)",
        )
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        all.extend(held);
    }
    if !all.is_empty() {
        expenses::lock_rows(tx, ctx, &all).await?;
    }
    Ok(())
}

/// After a bank line matched or released bills of these batches, in the transaction that wrote them: a batch whose
/// bills are all matched is paid, one with a bill released is sent again. Decided under the batch's row lock, which a
/// reset holds too when it takes a bill's payment off (`reopen_in`), so what is read under it is what stands.
pub async fn settle_batches(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
) -> AppResult<()> {
    for id in ids {
        let mut b = load_for_update(&mut *tx, ctx, *id).await?;
        if let Some(all) = settlement(&mut *tx, ctx, &b).await? {
            let (from, to): (&[&str], &str) = if all { (&["approved", "sent"], "paid") } else { (&["paid"], "sent") };
            if all && b.status == "approved" {
                set_off(st, &mut *tx, ctx, &b).await?; // paid before it was marked sent
            }
            if b.data.sent_at.is_none() {
                b.data.sent_at = Some(rfc3339(OffsetDateTime::now_utc())); // the bank paid it: it was sent
            }
            transition_tx(&mut *tx, ctx, &mut b, from, to).await?;
            let action = if all { "payment_batch.paid" } else { "payment_batch.unpaid" };
            ctx.audit_tx(&mut *tx, action, json!({ "batch_id": b.id })).await?;
        }
    }
    Ok(())
}

/// Batches whose bills are all matched but that still wait for the bank (versions that settled the batch after its
/// bank line, cut off in between) become paid.
pub(crate) async fn settle_interrupted(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let mut done = 0;
    for b in load_batches(st, ctx).await?.iter().filter(|b| matches!(b.status.as_str(), "approved" | "sent")) {
        let settled: AppResult<bool> = async {
            let mut tx = ctx.begin(&st.db).await?;
            // An approved batch no line pays yet waits to be sent, also when its credit notes cover all of it.
            if (b.status == "approved" && crate::bank::batch_links(&mut tx, ctx, b.id).await?.is_empty())
                || settlement(&mut tx, ctx, b).await?.is_none()
            {
                return Ok(false);
            }
            lock_batches(&mut tx, ctx, &[b.id], &[]).await?;
            settle_batches(st, &mut tx, ctx, &[b.id]).await?;
            tx.commit().await?;
            Ok(true)
        }
        .await;
        match settled {
            Ok(settled) => done += usize::from(settled),
            Err(e) => tracing::warn!("payment batch {} not settled: {e:?}", b.id),
        }
    }
    Ok(done)
}

/// A bank line that paid batch `id` is undone (`bank::undo_links`): a paid batch is sent again and takes its bills
/// back inside `tx`, the transaction that takes a bill's payment off, so no other batch can take the bill in between.
pub(crate) async fn reopen_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let mut b = match load_for_update(tx, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Ok(()),
        other => other?,
    };
    if b.status != "paid" {
        return Ok(());
    }
    let covered = covered(&b.data.items);
    let bills: Vec<Uuid> =
        b.data.items.iter().filter(|i| reserves(i, "sent", &covered)).map(|i| i.expense_id).collect();
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM payment_batch_items WHERE company_id = $1 AND live AND batch_id <> $2 \
         AND expense_id = ANY($3))",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(&bills)
    .fetch_one(&mut *tx)
    .await?;
    if taken {
        return Err(AppError::conflict(
            "in_batch",
            "Another payment batch pays a bill this line paid: cancel that batch first, then undo the line",
        ));
    }
    transition_tx(tx, ctx, &mut b, &["paid"], "sent").await
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// The paying account (the debtor) as the files need it.
pub struct Debtor {
    pub name: String,
    pub iban: String,
    pub bic: Option<String>,
}

/// Text for a Max140Text/Max35Text element: one line, at most `max` characters, XML-escaped.
fn text(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::pint_ae::esc(&one.chars().take(max).collect::<String>())
}

fn postal(city: Option<&str>, country: &str) -> String {
    let town =
        city.filter(|s| !s.trim().is_empty()).map(|s| format!("<TwnNm>{}</TwnNm>", text(s, 35))).unwrap_or_default();
    format!("<PstlAdr>{town}<Ctry>{}</Ctry></PstlAdr>", crate::pint_ae::esc(country))
}

fn agent(bic: Option<&str>) -> String {
    match bic {
        Some(b) => format!("<FinInstnId><BIC>{}</BIC></FinInstnId>", crate::pint_ae::esc(b)),
        // pain.001.001.03 requires the debtor agent; without a BIC the usual marker is NOTPROVIDED.
        None => "<FinInstnId><Othr><Id>NOTPROVIDED</Id></Othr></FinInstnId>".into(),
    }
}

/// ISO 20022 `pain.001.001.03` (customer credit transfer initiation, the version UAE banks' host-to-host and
/// file upload channels commonly take): one payment information block with batch booking (one debit on the
/// statement for the whole batch), one transfer per supplier account, the supplier's invoice numbers as the
/// unstructured remittance information. Charges shared (`SHAR`): each side pays its own bank.
pub fn pain001(number: &str, created: OffsetDateTime, company: &str, d: &Debtor, b: &BatchData) -> String {
    let ts = created.to_offset(time::macros::offset!(+4));
    let created = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        ts.year(),
        u8::from(ts.month()),
        ts.day(),
        ts.hour(),
        ts.minute(),
        ts.second()
    );
    let ts = transfers(&b.items);
    let ts: Vec<&Transfer> = ts.iter().filter(|t| !t.amount.is_zero()).collect();
    let (count, sum) = (ts.len(), b.total());
    // Validated when saved; escaped anyway, so no stored value can restructure the bank file.
    let (esc, ccy) = (crate::pint_ae::esc, crate::pint_ae::esc(&b.currency));
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x += "<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:pain.001.001.03\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">";
    x += "<CstmrCdtTrfInitn><GrpHdr>";
    x += &format!("<MsgId>{}</MsgId><CreDtTm>{created}</CreDtTm>", text(number, 35));
    x += &format!("<NbOfTxs>{count}</NbOfTxs><CtrlSum>{sum:.2}</CtrlSum>");
    x += &format!("<InitgPty><Nm>{}</Nm></InitgPty></GrpHdr>", text(company, 140));
    x += &format!("<PmtInf><PmtInfId>{}</PmtInfId><PmtMtd>TRF</PmtMtd><BtchBookg>true</BtchBookg>", text(number, 35));
    x += &format!("<NbOfTxs>{count}</NbOfTxs><CtrlSum>{sum:.2}</CtrlSum>");
    x += &format!("<ReqdExctnDt>{}</ReqdExctnDt>", esc(&b.execution_date));
    x += &format!("<Dbtr><Nm>{}</Nm>{}</Dbtr>", text(company, 140), postal(b.debtor_city.as_deref(), "AE"));
    x += &format!("<DbtrAcct><Id><IBAN>{}</IBAN></Id><Ccy>{ccy}</Ccy></DbtrAcct>", esc(&d.iban));
    x += &format!("<DbtrAgt>{}</DbtrAgt><ChrgBr>SHAR</ChrgBr>", agent(d.bic.as_deref()));
    for t in &ts {
        let i = t.first();
        x += &format!("<CdtTrfTxInf><PmtId><EndToEndId>{}</EndToEndId></PmtId>", text(&i.end_to_end, 35));
        x += &format!("<Amt><InstdAmt Ccy=\"{ccy}\">{:.2}</InstdAmt></Amt>", t.amount);
        if let Some(bic) = &i.bic {
            x += &format!("<CdtrAgt>{}</CdtrAgt>", agent(Some(bic)));
        }
        x += &format!("<Cdtr><Nm>{}</Nm>{}</Cdtr>", text(&i.supplier_name, 140), postal(i.city.as_deref(), &i.country));
        x += &format!("<CdtrAcct><Id><IBAN>{}</IBAN></Id></CdtrAcct>", esc(&i.iban));
        x += &format!("<RmtInf><Ustrd>{}</Ustrd></RmtInf></CdtTrfTxInf>", text(&t.remittance(), 140));
    }
    x += "</PmtInf></CstmrCdtTrfInitn></Document>\n";
    x
}

/// The CSV file in the owner's column layout: one row per transfer. Cells are quoted and spreadsheet formulas
/// neutralised (`filings::csv_cell`); amounts have two decimals and a dot, dates are YYYY-MM-DD.
pub fn csv_file(layout: &CsvLayout, number: &str, company: &str, d: &Debtor, b: &BatchData) -> String {
    let cell = |s: &str| crate::filings::csv_cell(&json!(s));
    let mut out = String::new();
    let sep = layout.delimiter.as_str();
    if layout.header {
        out += &layout.columns.iter().map(|c| cell(&c.header)).collect::<Vec<_>>().join(sep);
        out += "\r\n";
    }
    for t in transfers(&b.items).iter().filter(|t| !t.amount.is_zero()) {
        let i = t.first();
        let numbers: Vec<&str> = t.items.iter().filter_map(|i| i.bill_number.as_deref()).collect();
        let row: Vec<String> = layout
            .columns
            .iter()
            .map(|c| {
                let value = match c.field.as_str() {
                    "creditor_name" => i.supplier_name.clone(),
                    "creditor_iban" => i.iban.clone(),
                    "creditor_bic" => i.bic.clone().unwrap_or_default(),
                    "creditor_country" => i.country.clone(),
                    "supplier_trn" => i.supplier_trn.clone().unwrap_or_default(),
                    "amount" => format!("{:.2}", t.amount),
                    "currency" => b.currency.clone(),
                    "execution_date" => b.execution_date.clone(),
                    "end_to_end_id" => i.end_to_end.clone(),
                    "remittance" => t.remittance(),
                    "bill_numbers" => numbers.join(" "),
                    "debtor_name" => company.to_string(),
                    "debtor_iban" => d.iban.clone(),
                    "debtor_bic" => d.bic.clone().unwrap_or_default(),
                    "batch_number" => number.to_string(),
                    "email" => i.email.clone().unwrap_or_default(),
                    _ => c.value.clone().unwrap_or_default(),
                };
                cell(&value)
            })
            .collect();
        out += &row.join(sep);
        out += "\r\n";
    }
    out
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payment-batches", get(list).post(create))
        .route("/api/companies/{cid}/payment-batches/bills", get(due_bills))
        .route("/api/companies/{cid}/payment-batches/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/payment-batches/bank", get(bank_options))
        .route("/api/companies/{cid}/payment-batches/bill-inquiry", post(bill_inquiry))
        .route("/api/companies/{cid}/payment-batches/{id}/bank-send", post(send_bank))
        .route("/api/companies/{cid}/payment-batches/{id}/bank-status", post(bank_status))
        .route("/api/companies/{cid}/payment-batches/{id}", get(read))
        .route("/api/companies/{cid}/payment-batches/{id}/approve", post(approve))
        .route("/api/companies/{cid}/payment-batches/{id}/file", get(file))
        .route("/api/companies/{cid}/payment-batches/{id}/mark-sent", post(mark_sent))
        .route("/api/companies/{cid}/payment-batches/{id}/email", post(email))
        .route("/api/companies/{cid}/payment-batches/{id}/cancel", post(cancel))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let names = account_names(&st, &ctx).await?;
    let batches: Vec<Value> = load_batches(&st, &ctx).await?.iter().map(|b| summary(&ctx, b, &names)).collect();
    Ok(Json(json!({ "batches": batches, "settings": settings(&st, &ctx).await? })))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let names = account_names(&st, &ctx).await?;
    let b = load_batch(&st, &ctx, id).await?;
    let mut out = detail(&ctx, &b, &names);
    // Whether "Send through your bank" applies (`sendable`) on a connection of its account offering it (a bridge call,
    // cached).
    if let (true, Ok(feature)) = (sendable(&b) && ctx.role >= Role::Admin, feature(&b)) {
        let route = bankfeeds::pay_route(&st, &ctx, b.account_id, feature).await.ok().flatten();
        let rules = settings(&st, &ctx).await?;
        let (warnings, downloaded) = match route {
            Some(_) => {
                (iban_warnings(&st, &ctx, &b).await?, b.data.bank.is_none() && file_downloaded(&st, &ctx, &b).await?)
            }
            None => (Vec::new(), false),
        };
        out["bank_route"] = json!(route.map(|r| json!({ "provider_name": r.provider_name, "sandbox": r.sandbox,
            "enabled": rules.bank_payments, "purpose": rules.bank_purpose, "iban_warnings": warnings,
            "file_downloaded": downloaded })));
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct BillsQuery {
    account_id: Uuid,
    due_by: Option<String>,
}

/// Bills a batch from this account can pay: in its currency, owed, due by `due_by` (default: all), with the
/// supplier's bank details; bills already in a live batch are listed with it (not selectable).
async fn due_bills(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<BillsQuery>) -> AppResult<Json<Value>> {
    let a = crate::bank::payer(&st, &ctx, q.account_id).await?;
    let due_by = q
        .due_by
        .as_deref()
        .map(|d| v::parse_date(d).ok_or_else(|| AppError::field("due_by", "invalid_date")))
        .transpose()?;
    let rows = linked_bills(&st, &ctx).await?;
    let profiles = suppliers::load_all(&st, &ctx).await?;
    let rows: Vec<Value> = rows
        .iter()
        .filter(|b| {
            b.e.data.currency == a.currency && matches!(b.state, "unpaid" | "on_hold" | "scheduled" | "in_progress")
        })
        .filter(|b| due_by.is_none_or(|by| b.due.as_deref().and_then(v::parse_date).is_none_or(|d| d <= by)))
        .map(|b| {
            let p = profile_of(&profiles, &b.e);
            let mut o = b.to_json();
            o["supplier_id"] = json!(b.e.data.supplier_id);
            o["iban"] = json!(p.and_then(|p| p.data.iban.clone()));
            o["ready"] =
                json!(b.state == "unpaid" && p.is_some_and(|p| p.data.iban.is_some()) && b.amount > Decimal::ZERO);
            // Paid by cheque the supplier needs no bank details, only its profile (the payee).
            o["cheque_ready"] = json!(b.state == "unpaid" && p.is_some() && b.amount > Decimal::ZERO);
            o
        })
        .collect();
    Ok(Json(
        json!({ "account": { "id": q.account_id, "currency": a.currency, "iban": a.iban, "ready": a.iban.is_some() }, "bills": rows }),
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CreateIn {
    pub account_id: Option<Uuid>,
    pub execution_date: Option<String>,
    pub expense_ids: Vec<Uuid>,
    pub note: Option<String>,
    /// `transfer` (default: a bank file), `cheque` (a cheque per supplier, no IBAN needed) or `biller` (a utility
    /// bill paid through the bank connection: `biller` says who).
    pub method: Option<String>,
    pub biller: Option<BillerIn>,
    /// Worked out and checked, nothing saved (`?preview=true`): what the review step shows.
    #[serde(skip)]
    pub preview: bool,
    /// The total the review showed: the batch is made only while it still works out to it (`409 batch_changed`, a bill
    /// paid in part or a credit note added since).
    pub total: Option<Decimal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BillerIn {
    pub biller: String,
    pub name: Option<String>,
    pub consumer_number: String,
    pub bill_type: Option<String>,
    pub auth_code: Option<String>,
    pub amount_due: Option<Decimal>,
}

/// A biller, a consumer number of letters, digits and dashes, and the optional bill type and code (as the bridge takes
/// them: docs/BANK-CONNECTORS.md).
fn check_biller(e: &mut Errors, biller: &str, consumer: &str, bill_type: &Option<String>, auth: &Option<String>) {
    e.text("biller.biller", biller, 1, 40);
    e.text("biller.consumer_number", consumer, 1, 40);
    if !consumer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        e.add("biller.consumer_number", "invalid");
    }
    e.opt_text("biller.bill_type", bill_type, 40);
    e.opt_text("biller.auth_code", auth, 40);
}

pub async fn create_batch(st: &AppState, ctx: &CompanyCtx, req: CreateIn) -> AppResult<Batch> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let today = invoices::today();
    let execution = req.execution_date.clone().unwrap_or_else(|| today.to_string());
    match v::parse_date(&execution) {
        None => e.add("execution_date", "invalid_date"),
        Some(d) if d < today || (d - today).whole_days() > 365 => e.add("execution_date", "out_of_range"),
        _ => {}
    }
    let note = req.note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    e.opt_text("note", &note, 500);
    let unique: HashSet<Uuid> = req.expense_ids.iter().copied().collect();
    if req.expense_ids.is_empty() || req.expense_ids.len() > MAX_BILLS || unique.len() != req.expense_ids.len() {
        e.add("expense_ids", "invalid");
    }
    let Some(account_id) = req.account_id else {
        e.add("account_id", "required");
        return Err(e.finish().expect_err("an error was added"));
    };
    let a = crate::bank::payer(st, ctx, account_id).await?;
    let (by_cheque, by_biller) = match req.method.as_deref() {
        None | Some("transfer") => (false, false),
        Some("cheque") => (true, false),
        Some("biller") => (false, true),
        Some(_) => {
            e.add("method", "invalid");
            (false, false)
        }
    };
    if a.iban.is_none() && !by_cheque && !by_biller {
        e.add("account_id", "no_iban"); // the debtor account of the file
    }
    let rules = settings(st, ctx).await?;
    // A utility bill is paid through the account's bank connection, where the owner allows it.
    let biller = match (by_biller, req.biller) {
        (false, _) => None,
        (true, None) => {
            e.add("biller.biller", "required");
            None
        }
        (true, Some(x)) => {
            let clean = |v: Option<String>| v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
            let x = BillerIn {
                biller: x.biller.trim().to_string(),
                consumer_number: x.consumer_number.trim().to_string(),
                name: clean(x.name),
                bill_type: clean(x.bill_type),
                auth_code: clean(x.auth_code),
                amount_due: x.amount_due,
            };
            check_biller(&mut e, &x.biller, &x.consumer_number, &x.bill_type, &x.auth_code);
            e.opt_text("biller.name", &x.name, 140);
            if let Some(d) = x.amount_due {
                e.decimal("biller.amount_due", d, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
            }
            if !rules.bank_payments {
                e.add("method", "bank_payments_off");
            } else if bankfeeds::pay_route(st, ctx, account_id, "bill_payments").await?.is_none() {
                e.add("method", "bank_unavailable");
            }
            Some(BillerData {
                name: x.name.unwrap_or_else(|| x.biller.clone()),
                biller: x.biller,
                consumer_number: x.consumer_number,
                bill_type: x.bill_type,
                auth_code: x.auth_code,
                amount_due: x.amount_due,
            })
        }
    };
    let rows: HashMap<Uuid, BillRow> = linked_bills(st, ctx).await?.into_iter().map(|b| (b.e.id, b)).collect();
    let profiles = suppliers::load_all(st, ctx).await?;
    let foreign = match by_cheque || by_biller {
        true => HashSet::new(),
        false => {
            let asked: Vec<&StoredExpense> =
                req.expense_ids.iter().filter_map(|id| rows.get(id)).map(|b| &b.e).collect();
            crate::verification::unexplained_foreign(st, ctx, &asked).await?
        }
    };
    let mut items = Vec::new();
    // One transfer per supplier account, numbered in the order of the request.
    let mut transfer_of: BTreeMap<String, usize> = BTreeMap::new();
    let number_hint = "{number}";
    // The bills at the rates they were booked at: the account's rate alone is a field any accountant edits.
    let mut booked_aed = Decimal::ZERO;
    for (n, id) in req.expense_ids.iter().enumerate() {
        let f = format!("expense_ids.{n}");
        let Some(b) = rows.get(id) else {
            e.add(f, "not_payable");
            continue;
        };
        let p = profile_of(&profiles, &b.e);
        let code = match (b.state, p.and_then(|p| p.data.iban.clone())) {
            ("unpaid", _) if b.e.data.currency != a.currency => Some("currency"),
            ("unpaid", _) if b.amount <= Decimal::ZERO => Some("not_payable"),
            ("unpaid", None) if !by_cheque && !by_biller => Some("no_iban"),
            // To an account outside the supplier's country: its supply check explains why first (FTA Decision
            // 13/2026 Art. 4(2)(a)).
            ("unpaid", Some(_)) if foreign.contains(id) => Some("foreign_account"),
            ("unpaid", _) if by_cheque && p.is_none() => Some("no_supplier"),
            ("unpaid", _) => None,
            ("scheduled" | "in_progress", _) => Some("in_batch"),
            // Its purchase order's matching found a difference: an admin approves it first.
            ("on_hold", _) => Some("on_hold"),
            _ => Some("not_payable"),
        };
        if let Some(code) = code {
            e.add(f, code);
            continue;
        }
        if by_biller {
            // One payment to the biller for all its bills: no supplier bank details.
            booked_aed += round2(b.amount * b.e.data.fx());
            let d = &b.e.data;
            items.push(Item {
                expense_id: *id,
                supplier_id: d.supplier_id,
                supplier_name: d.supplier_name.clone(),
                supplier_trn: d.supplier_trn.clone(),
                country: "AE".into(),
                bill_number: d.document_number.clone(),
                bill_date: d.date.clone(),
                amount: b.amount,
                end_to_end: format!("{number_hint}-1"),
                ..Default::default()
            });
            continue;
        }
        let p = p.expect("checked above");
        let iban = p.data.iban.clone().unwrap_or_default();
        booked_aed += round2(b.amount * b.e.data.fx());
        let next = transfer_of.len() + 1;
        // A cheque per supplier; a transfer per supplier account.
        let key = format!("{}:{iban}", p.id);
        let t = *transfer_of.entry(key).or_insert(next);
        items.push(Item {
            expense_id: *id,
            supplier_id: Some(p.id),
            supplier_name: p.data.name.clone(),
            city: p.data.address.as_ref().map(|a| a.city.clone()).filter(|s| !s.trim().is_empty()),
            supplier_trn: p.data.trn.clone(),
            country: p.data.country.clone(),
            iban,
            bic: p.data.bic.clone(),
            email: p.data.email.clone(),
            bill_number: b.e.data.document_number.clone(),
            bill_date: b.e.data.date.clone(),
            amount: b.amount,
            end_to_end: format!("{number_hint}-{t}"),
            planned: None,
        });
    }
    e.finish()?;
    if by_cheque && transfers(&items).iter().any(|t| t.items.len() > crate::cheques::MAX_LINKS) {
        return Err(AppError::field("expense_ids", "too_many"));
    }
    // Open credit notes of these suppliers, oldest first, set against their bills up to what is left to pay (a
    // transfer they cover pays nothing: `set_off`); a larger one is set off in part and keeps the rest.
    let mut left: HashMap<Uuid, Decimal> = HashMap::new();
    for i in items.iter().filter(|_| !by_biller) {
        *left.entry(i.supplier_id.expect("a profile")).or_default() += i.amount;
    }
    // shortcut: a batch paid by cheque leaves supplier credit notes out (apply them on the bills by hand); set them off
    // as for transfers if cheque batches with credit notes show up.
    for (c, p) in open_credits(st, ctx, &profiles).await?.into_iter().filter(|_| !by_cheque && !by_biller) {
        let open = payable(&c);
        let fits =
            |rest: &&mut Decimal| c.data.currency == a.currency && open > Decimal::ZERO && **rest > Decimal::ZERO;
        let Some(rest) = left.get_mut(&p).filter(fits) else { continue };
        let amount = open.min(*rest);
        *rest -= amount;
        booked_aed -= round2(amount * c.data.fx());
        let bill = items.iter().find(|i| i.supplier_id == Some(p)).expect("a bill of that profile");
        items.push(Item {
            expense_id: c.id,
            bill_number: c.data.document_number.clone(),
            bill_date: c.data.date.clone(),
            amount: -amount,
            ..bill.clone()
        });
    }
    let threshold = rules.approval_threshold_aed;
    let mut data = BatchData {
        debtor_city: Some(ctx.profile(&st.db).await?.address.city.clone()).filter(|s| !s.trim().is_empty()),
        execution_date: execution,
        currency: a.currency.clone(),
        items,
        note,
        created_by_name: ctx.auth.name.clone(),
        rate: a.rate,
        method: if by_cheque {
            "cheque".into()
        } else if by_biller {
            "biller".into()
        } else {
            String::new()
        },
        biller,
        ..Default::default()
    };
    let aed = data.total_aed().max(booked_aed);
    let status = if threshold.is_some_and(|t| aed > t) { "pending" } else { "approved" };
    if req.total.is_some_and(|t| t != data.total()) {
        return Err(AppError::conflict(
            "batch_changed",
            "The bills or credit notes changed since the review: review again",
        ));
    }
    if req.preview {
        let now = OffsetDateTime::now_utc();
        let (id, number, created_by, approved_by) = (Uuid::nil(), String::new(), None, None);
        return Ok(Batch {
            id,
            number,
            status: status.into(),
            account_id,
            created_by,
            approved_by,
            data,
            created_at: now,
            updated_at: now,
        });
    }
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let ids: Vec<_> = data.items.iter().map(|i| i.expense_id).collect();
    expenses::lock_unbatched(&mut tx, ctx, &ids).await?;
    for item in &data.items {
        let current = expenses::load_locked(&mut tx, ctx, item.expense_id, false).await?;
        let approval = crate::approvals::latest_of(&mut *tx, ctx, "bill", current.id).await?;
        if crate::approvals::held(approval.as_ref(), &current)
            || open(&current).is_none()
            || !item.pays(&current, &data.currency)
        {
            return Err(batch_changed());
        }
    }
    let seq: i64 = sqlx::query_scalar(
        "UPDATE companies SET payment_batch_seq = payment_batch_seq + 1 WHERE id = $1 RETURNING payment_batch_seq",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let number = format!("PAY-{seq:05}");
    for i in &mut data.items {
        i.end_to_end = i.end_to_end.replace(number_hint, &number);
    }
    let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "INSERT INTO payment_batches (id, company_id, number, status, account_id, created_by, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(status)
    .bind(account_id)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, "payment_batches", id, &data))
    .fetch_one(&mut *tx)
    .await?;
    // Older paid batches retained their unique reservation. Release only these rows,
    // leaving the sealed batch and its actual allocations intact.
    sqlx::query(
        "UPDATE payment_batch_items i SET live = false FROM payment_batches b
         WHERE b.id = i.batch_id AND b.status = 'paid' AND i.company_id = $1 AND i.live AND i.expense_id = ANY($2)",
    )
    .bind(ctx.id)
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    for i in &data.items {
        let added =
            sqlx::query("INSERT INTO payment_batch_items (batch_id, company_id, expense_id) VALUES ($1, $2, $3)")
                .bind(id)
                .bind(ctx.id)
                .bind(i.expense_id)
                .execute(&mut *tx)
                .await;
        match added {
            // Another batch took the bill meanwhile: nothing of this one is saved.
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => {
                return Err(AppError::conflict("in_batch", "A bill was just put in another payment batch; reload"));
            }
            r => r?,
        };
    }
    ctx.audit_tx(
        &mut tx,
        "payment_batch.created",
        json!({ "batch_id": id, "bills": data.items.len(), "needs_approval": status == "pending" }),
    )
    .await?;
    tx.commit().await?;
    // Below the owner's amount a batch is approved when made.
    if status == "approved" {
        crate::rules::emit(st, ctx.id, "payment_batch", id, "approved", &[], &[]).await;
    }
    Ok(Batch {
        id,
        number,
        status: status.into(),
        account_id,
        created_by: Some(ctx.auth.user_id),
        approved_by: None,
        data,
        created_at,
        updated_at,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PreviewQuery {
    preview: bool,
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<PreviewQuery>,
    Input(mut req): Input<CreateIn>,
) -> AppResult<Response> {
    req.preview = q.preview;
    let b = create_batch(&st, &ctx, req).await?;
    if q.preview {
        // The credit notes set off and whether another member approves it, as the batch would be made now.
        let credits: Decimal = b.data.items.iter().filter(|i| i.amount < Decimal::ZERO).map(|i| -i.amount).sum();
        return Ok(Json(json!({ "status": b.status, "currency": b.data.currency, "total": b.data.total(),
                               "credits": credits, "bills": b.data.bills() }))
        .into_response());
    }
    let names = account_names(&st, &ctx).await?;
    Ok((StatusCode::CREATED, Json(detail(&ctx, &b, &names))).into_response())
}

/// The second member's approval of a batch above the owner's amount (maker-checker).
async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut b = load_batch(&st, &ctx, id).await?;
    for supplier in b.data.items.iter().filter_map(|i| i.supplier_id) {
        crate::sanctions::hold_supplier_confirmed(&st, &ctx, supplier).await?;
    }
    if b.status == "pending" && !can_approve(&ctx, &b) {
        return Err(AppError::conflict("own_batch", "Another admin or the owner must approve a batch you made"));
    }
    b.approved_by = Some(ctx.auth.user_id);
    b.data.approved_by_name = Some(ctx.auth.name.clone());
    b.data.approved_at = Some(rfc3339(OffsetDateTime::now_utc()));
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, &ctx, &b).await?;
    transition_tx(&mut tx, &ctx, &mut b, &["pending"], "approved").await?;
    ctx.audit_tx(&mut tx, "payment_batch.approved", json!({ "batch_id": id })).await?;
    tx.commit().await?;
    b.status = "approved".into();
    crate::rules::emit(&st, ctx.id, "payment_batch", id, "approved", &[], &[]).await;
    let names = account_names(&st, &ctx).await?;
    Ok(Json(detail(&ctx, &b, &names)))
}

/// The bank's paying account, checked again when a file is made (it may have changed since).
async fn debtor(st: &AppState, ctx: &CompanyCtx, b: &Batch) -> AppResult<Debtor> {
    let a = crate::bank::payer(st, ctx, b.account_id).await?;
    let iban = a.iban.ok_or_else(|| AppError::conflict("no_iban", "The paying bank account has no IBAN"))?;
    if a.currency != b.data.currency {
        return Err(AppError::conflict("batch_changed", "The paying account's currency changed; cancel this batch"));
    }
    Ok(Debtor { name: a.name, iban, bic: a.bic })
}

/// Before the first file: every bill (and credit note) is still what the batch pays (`Item::pays`) and the batch's
/// profile still has the bank details the batch pays to; a bill without a link (from before links, or edited to
/// fit several profiles) only while the batch's profile is the one that fits it. An edit since would pay the wrong amount
/// or payee: cancel the batch and make a new one.
async fn unchanged(st: &AppState, ctx: &CompanyCtx, b: &Batch) -> AppResult<()> {
    check_items(st, ctx, b, &b.data.items.iter().collect::<Vec<_>>()).await
}

async fn check_items(st: &AppState, ctx: &CompanyCtx, b: &Batch, items: &[&Item]) -> AppResult<()> {
    if b.data.method.is_empty()
        && b.data.bank.is_none()
        && transfers(&b.data.items).iter().any(|t| t.items.iter().any(|i| i.supplier_id != t.first().supplier_id))
    {
        return Err(AppError::conflict(
            "batch_changed",
            "Separate suppliers sharing a bank account by recreating this batch",
        ));
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.expense_id).collect();
    let rows: HashMap<Uuid, StoredExpense> =
        expenses::load_ids(st, ctx, &ids).await?.into_iter().map(|e| (e.id, e)).collect();
    let profiles = suppliers::load_all(st, ctx).await?;
    let decisions = crate::approvals::latest(st, ctx, &["bill"]).await?;
    // A utility bill is paid to its biller: only the bill itself must be unchanged.
    let by_biller = b.data.method == "biller";
    let stale = items.iter().any(|i| {
        rows.get(&i.expense_id).is_none_or(|r| {
            let d = &r.data;
            crate::approvals::held(decisions.get(&r.id), r)
                || open(r).is_none()
                || !i.pays(r, &b.data.currency)
                || (!by_biller
                    && d.supplier_id.is_none()
                    && suppliers::payee(&profiles, d.supplier_trn.as_deref(), &d.supplier_name).map(|p| p.id)
                        != i.supplier_id)
                || (!by_biller
                    && profiles.iter().find(|p| Some(p.id) == i.supplier_id).is_none_or(|p| {
                        // A cheque names its payee, not an account.
                        b.data.method.is_empty() && (p.data.iban.as_ref() != Some(&i.iban) || p.data.bic != i.bic)
                    }))
        })
    });
    if stale {
        return Err(AppError::conflict(
            "batch_changed",
            "A bill of this batch was changed or deleted since; cancel the batch and make a new one",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct FileQuery {
    format: String,
}

async fn file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<FileQuery>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut b = load_batch(&st, &ctx, id).await?;
    if !matches!(b.status.as_str(), "approved" | "sent" | "paid") {
        return Err(AppError::conflict("batch_status", "The batch needs its approval before the bank file"));
    }
    if b.data.method == "cheque" {
        return Err(AppError::conflict("cheque_batch", "This batch pays by cheque: print its cheques instead"));
    }
    through_bank(&b)?;
    if b.status == "approved" {
        unchanged(&st, &ctx, &b).await?;
    }
    if b.data.total().is_zero() {
        return Err(AppError::conflict("nothing_to_pay", "Its credit notes cover every bill: mark it sent, no file"));
    }
    if !matches!(q.format.as_str(), "pain001" | "csv") {
        return Err(AppError::field("format", "invalid"));
    }
    let d = debtor(&st, &ctx, &b).await?;
    let company = ctx.profile(&st.db).await?;
    let company = company.legal_name.clone();
    let (body, kind, ext) = match q.format.as_str() {
        "pain001" => (pain001(&b.number, OffsetDateTime::now_utc(), &company, &d, &b.data), "application/xml", "xml"),
        "csv" => (
            csv_file(&settings(&st, &ctx).await?.csv, &b.number, &company, &d, &b.data),
            "text/csv; charset=utf-8",
            "csv",
        ),
        _ => return Err(AppError::field("format", "invalid")),
    };
    // The exact file that leaves, kept (Tax archive → Bank files) before it does, and only then recorded: a download
    // that failed bars nothing (its archived copy is one more version that never left).
    let (name, mime) = (format!("{}.{ext}", b.number), kind.split(';').next().unwrap_or(kind));
    crate::files::archive_bank_file(&st, &ctx, &name, body.as_bytes(), mime, ("payment_batch", id)).await?;
    if b.data.file_at.is_none() {
        // Recorded before the file leaves, on the version read: a send through the bank racing it fails one of the two.
        b.data.file_at = Some(rfc3339(OffsetDateTime::now_utc()));
        let status = b.status.clone();
        transition(&st, &ctx, &mut b, &[status.as_str()], &status).await?;
    }
    ctx.audit(&st.db, "payment_batch.exported", json!({ "batch_id": id, "format": q.format })).await;
    let mut res = crate::io::download(kind, name, body);
    res.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    Ok(res)
}

/// The file went to the bank: its bills show "payment in progress" until the bank line is matched; those of
/// transfers their credit notes cover are settled now (`set_off`).
async fn mark_sent(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut b = load_batch(&st, &ctx, id).await?;
    through_bank(&b)?;
    if b.status == "approved" {
        unchanged(&st, &ctx, &b).await?;
    }
    b.data.sent_at = Some(rfc3339(OffsetDateTime::now_utc()));
    // The set-off and the new status commit together, under the batch's row lock: a second tab or a cancel at once
    // waits, then finds the batch changed.
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, &ctx, &b).await?;
    if b.status == "approved" {
        set_off(&st, &mut tx, &ctx, &b).await?;
    }
    // Paid by cheque: a cheque per supplier for its bills, issued now; the bills are paid by them (B088).
    let to = if b.data.method == "cheque" && b.status == "approved" {
        let payees: Vec<crate::cheques::Payee> = transfers(&b.data.items)
            .iter()
            .map(|t| {
                let first = t.items[0];
                let bills = t.items.iter().map(|i| (i.expense_id, i.amount)).collect();
                (first.supplier_id, first.supplier_name.clone(), bills)
            })
            .collect();
        let day = invoices::today().max(v::parse_date(&b.data.execution_date).unwrap_or(Date::MIN));
        b.data.cheques =
            crate::cheques::issue_for_batch(&st, &mut tx, &ctx, b.account_id, day, Some(b.id), payees).await?;
        "paid"
    } else {
        "sent"
    };
    transition_tx(&mut tx, &ctx, &mut b, &["approved"], to).await?;
    ctx.audit_tx(&mut tx, "payment_batch.sent", json!({ "batch_id": id, "cheques": b.data.cheques.len() })).await?;
    let settle = !covered(&b.data.items).is_empty();
    if settle {
        // Covered transfers alone leave nothing for a bank line: the batch is paid now.
        settle_batches(&st, &mut tx, &ctx, &[id]).await?;
    }
    tx.commit().await?;
    b.status = to.into();
    if settle {
        b = load_batch(&st, &ctx, id).await?;
    }
    crate::rules::emit(&st, ctx.id, "payment_batch", id, "sent", &[], &[]).await;
    touch_portals(&st, &ctx, &b).await;
    let names = account_names(&st, &ctx).await?;
    Ok(Json(detail(&ctx, &b, &names)))
}

/// Cancels a batch the bank has not paid (none of its bills is matched to a bank line): its bills can be paid
/// again. It holds its bills' match leases (`bank::match_locked` takes the same) so a bank line matched at once
/// cannot pay a batch this cancels.
async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut b = load_batch(&st, &ctx, id).await?;
    if b.data.bank.as_ref().is_some_and(BankSend::live) {
        return Err(AppError::conflict(
            "bank_batch",
            "The bank has (or may have) this batch's payments: it cannot be cancelled",
        ));
    }
    let mut held = Vec::with_capacity(b.data.items.len());
    let done = async {
        for i in &b.data.items {
            held.push(crate::try_lock(&st.db, &format!("bank-doc:{}", i.expense_id)).await?.ok_or_else(|| {
                AppError::conflict("already_reconciled", "A bill of this batch is being matched right now; reload it")
            })?);
        }
        if !crate::bank::batch_links(&mut *st.db.acquire().await?, &ctx, b.id).await?.is_empty() {
            return Err(AppError::conflict(
                "batch_paid",
                "A bank line paid bills of this batch; undo that match first",
            ));
        }
        // The set-off is taken back and the batch cancelled together, under its row lock.
        let mut tx = ctx.begin(&st.db).await?;
        lock(&mut tx, &ctx, &b).await?;
        if !["pending", "approved", "sent"].contains(&b.status.as_str()) {
            return Err(AppError::conflict("batch_status", format!("Not possible for a batch that is {}", b.status)));
        }
        unset_off(&st, &mut tx, &ctx, &b).await?;
        transition_tx(&mut tx, &ctx, &mut b, &["pending", "approved", "sent"], "cancelled").await?;
        ctx.audit_tx(&mut tx, "payment_batch.cancelled", json!({ "batch_id": id })).await?;
        tx.commit().await?;
        b.status = "cancelled".into();
        Ok(())
    }
    .await;
    for lease in held {
        lease.release().await;
    }
    done?;
    touch_portals(&st, &ctx, &b).await;
    let names = account_names(&st, &ctx).await?;
    Ok(Json(detail(&ctx, &b, &names)))
}

/// Refreshes the portals of the batch's suppliers (their remittance advice and bill states).
async fn touch_portals(st: &AppState, ctx: &CompanyCtx, b: &Batch) {
    let ids: HashSet<Uuid> = b.data.items.iter().filter_map(|i| i.supplier_id).collect();
    for id in ids {
        crate::supplier_portal::touch(st, ctx, id).await;
    }
}

/// Remittance advice: what a batch pays one supplier, bill by bill, less its credit notes (`lang`: "en", "ar" or
/// both).
pub fn remittance_text(company: &str, b: &Batch, items: &[&Item], lang: &str) -> (String, String) {
    let total: Decimal = items.iter().map(|i| i.amount).sum();
    let lines = |credit: &str| {
        let lines: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "  {} ({}) {} {}{}",
                    i.bill_number.as_deref().unwrap_or("-"),
                    i.bill_date,
                    b.data.currency,
                    crate::purchasing::grouped(i.amount),
                    if i.amount < Decimal::ZERO { credit } else { "" }
                )
            })
            .collect();
        lines.join("\n")
    };
    let (lines, lines_ar) = (lines(", credit note"), lines("، إشعار دائن"));
    let reference = items.first().map(|i| i.end_to_end.as_str()).unwrap_or_default();
    let when = &b.data.execution_date;
    let total = format!("{} {}", b.data.currency, crate::purchasing::grouped(total));
    let en = format!(
        "{company} has sent a payment of {total} to your account, requested for {when} (reference {reference}).\n\n\
         It pays these invoices:\n{lines}\n\nThe money may take a few business days to arrive."
    );
    let ar = format!(
        "أرسلت {company} دفعة بقيمة {total} إلى حسابكم، بتاريخ تنفيذ مطلوب {when} (المرجع {reference}).\n\n\
         وتسدد هذه الفواتير:\n{lines_ar}\n\nقد يستغرق وصول المبلغ بضعة أيام عمل."
    );
    let (se, sa) = (format!("Remittance advice {}", b.number), format!("إشعار دفع {}", b.number));
    match lang {
        "en" => (se, format!("{en}\n\n{company}")),
        "ar" => (sa, format!("{ar}\n\n{company}")),
        _ => (format!("{se} / {sa}"), format!("{en}\n\n———\n\n{ar}\n\n{company}")),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EmailIn {
    language: Option<String>,
}

/// Emails each supplier of a sent (or paid) batch its remittance advice, to the email on its profile.
async fn email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EmailIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("supplier-email:{}", ctx.id), 200, 3600).await?;
    let lang = req.language.unwrap_or_else(|| "both".into());
    if !["both", "en", "ar"].contains(&lang.as_str()) {
        return Err(AppError::field("language", "invalid"));
    }
    let mut b = load_batch(&st, &ctx, id).await?;
    if !matches!(b.status.as_str(), "sent" | "paid") {
        return Err(AppError::conflict("batch_status", "Remittance advice goes out once the batch is sent"));
    }
    let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(|| {
        AppError::conflict("email_disabled", "No SMTP server is configured for this company or this server")
    })?;
    let seller = ctx.profile(&st.db).await?;
    let company = seller.display_name().to_string();
    let (mut sent, mut skipped, mut failed) = (0, 0, 0);
    // A transfer its credit notes cover sends no money.
    for t in remittances(&b.data.items).into_iter().filter(|t| !t.amount.is_zero()) {
        let Some(to) = t.first().email.clone() else {
            skipped += 1;
            continue;
        };
        let (subject, body) = remittance_text(&company, &b, &t.items, &lang);
        let out = Outgoing {
            to: vec![to],
            cc: Vec::new(),
            reply_to: seller.email.clone().or_else(|| Some(ctx.auth.email.clone())),
            from_name: Some(company.clone()),
            subject,
            body,
            attachments: Vec::new(),
        };
        match mailer.send_full(&out).await {
            Ok(()) => sent += 1,
            Err(e) => {
                tracing::warn!("remittance advice of batch {id} failed: {e}");
                failed += 1;
            }
        }
    }
    if sent > 0 {
        b.data.remitted_at = Some(rfc3339(OffsetDateTime::now_utc()));
        let status = b.status.clone();
        transition(&st, &ctx, &mut b, &[status.as_str()], &status).await?;
    }
    ctx.audit(
        &st.db,
        "payment_batch.remittance_emailed",
        json!({ "batch_id": id, "sent": sent, "skipped": skipped, "failed": failed }),
    )
    .await;
    Ok(Json(json!({ "sent": sent, "skipped": skipped, "failed": failed })))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    Ok(Json(settings(&st, &ctx).await?))
}

/// Admins set the CSV layout; only the owner sets or changes the approval amount. Plain `Json`: `Input` would trim
/// a tab delimiter away; the texts are trimmed here instead.
async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Json(mut req): Json<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    for c in &mut req.csv.columns {
        c.header = c.header.trim().to_string();
        c.value = c.value.take().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    }
    let current = settings(&st, &ctx).await?;
    // Money leaving through the bank connection is the owner's decision, as the approval amount is.
    if req.approval_threshold_aed != current.approval_threshold_aed || req.bank_payments != current.bank_payments {
        ctx.require(Role::Owner)?;
    }
    req.bank_purpose = req.bank_purpose.take().map(|p| p.trim().to_ascii_uppercase()).filter(|p| !p.is_empty());
    let mut e = Errors::default();
    if let Some(t) = req.approval_threshold_aed {
        e.decimal("approval_threshold_aed", t, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
    }
    if req.bank_purpose.as_ref().is_some_and(|p| p.len() != 3 || !p.bytes().all(|b| b.is_ascii_uppercase())) {
        e.add("bank_purpose", "invalid");
    }
    req.csv.validate(&mut e);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "payment_batch_settings", ctx.id, &req).await?;
    sqlx::query(
        "INSERT INTO payment_batch_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "payment_batch_settings", ctx.id, &req))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "payment_batch.settings_changed",
        json!({ "threshold_changed": req.approval_threshold_aed != current.approval_threshold_aed,
                "bank_payments": req.bank_payments, "bank_payments_changed": req.bank_payments != current.bank_payments }),
    )
    .await;
    Ok(Json(req))
}

// ---------------------------------------------------------------------------
// Through the bank (docs/BANK-PAYMENTS.md)
// ---------------------------------------------------------------------------

/// An unanswered instruction the bank still has nothing of this long after it was sent never arrived.
const NOT_SENT_AFTER: i64 = 15 * 60;
/// Automation asks the bank about a batch's open instructions at most this often.
const CHECK_EVERY: i64 = 15 * 60;

/// A batch sent through the bank refuses what would pay it another way: its file, "mark sent" (it could be paid twice).
/// An instruction the bank did not receive (`not_sent`) is sent again or the batch cancelled; one the bank rejected
/// went back to the bills to pay.
fn through_bank(b: &Batch) -> AppResult<()> {
    if b.data.method == "biller" || b.data.bank.is_some() {
        return Err(AppError::conflict(
            "bank_batch",
            "This batch was sent through the bank connection: no bank file or \"mark sent\" for it (it could be paid twice)",
        ));
    }
    Ok(())
}

/// Whether the batch's bank file was downloaded (it may be paid with it): recorded on the batch; for one downloaded
/// before that record existed, the audit log's `payment_batch.exported`; a batch restored from a backup without the
/// record counts as downloaded (its audit log stayed behind).
async fn file_downloaded(st: &AppState, ctx: &CompanyCtx, b: &Batch) -> AppResult<bool> {
    if b.data.file_at.is_some() {
        return Ok(true);
    }
    crate::backup::logged_or_restored(st, ctx, "payment_batch.exported", "batch_id", b.id, b.created_at).await
}

fn file_downloaded_error() -> AppError {
    AppError::conflict(
        "batch_file_downloaded",
        "This batch's bank file was downloaded, so it may be paid with that file: it cannot be sent through the bank as \
         well. Mark it sent once the file is uploaded, or cancel it and make a new batch to pay through the bank",
    )
}

/// The bridge capability that pays a batch.
fn feature(b: &Batch) -> AppResult<&'static str> {
    match b.data.method.as_str() {
        "" => Ok("payments"),
        "biller" => Ok("bill_payments"),
        _ => Err(AppError::conflict("cheque_batch", "This batch pays by cheque")),
    }
}

fn no_route() -> AppError {
    AppError::conflict("bank_payments_unavailable", "No bank connection of this account offers this payment")
}

fn mode_changed() -> AppError {
    AppError::conflict("bank_mode_changed", "The connection's mode changed: review and confirm again")
}

/// What "Send through your bank" applies to: an approved batch not sent yet, or what the bank did not answer of a batch
/// still in force (never of a cancelled or paid one, whose bills may be paid another way by now).
fn sendable(b: &Batch) -> bool {
    match &b.data.bank {
        None => b.status == "approved",
        Some(s) => matches!(b.status.as_str(), "approved" | "sent") && s.payments.iter().any(BankPayment::outstanding),
    }
}

/// The batch as stored now, under its row lock.
async fn load_for_update(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Batch> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM payment_batches WHERE id = $1 AND company_id = $2 FOR UPDATE"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// The instructions not answered yet, as the bridge takes them (docs/BANK-CONNECTORS.md "Payments").
fn instructions(b: &BatchData, s: &BankSend) -> Vec<Value> {
    let ts = transfers(&b.items);
    s.payments
        .iter()
        .filter(|p| p.outstanding())
        .filter_map(|p| {
            let t = ts.iter().find(|t| t.first().end_to_end == p.end_to_end)?;
            let (i, amount) = (t.first(), format!("{:.2}", p.amount));
            Some(match &b.biller {
                Some(x) => json!({ "idempotency_key": p.key, "biller": x.biller, "consumer_number": x.consumer_number,
                    "bill_type": x.bill_type, "auth_code": x.auth_code, "amount": amount, "currency": b.currency,
                    "amount_due": x.amount_due.filter(|d| *d > Decimal::ZERO).map(|d| format!("{d:.2}")) }),
                // The name as the file has it: one line, at most 140 characters.
                None => json!({ "idempotency_key": p.key, "amount": amount, "currency": b.currency,
                    "creditor_name": i.supplier_name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(140).collect::<String>(),
                    "creditor_iban": i.iban, "creditor_bic": i.bic,
                    "creditor_country": i.country, "remittance": t.remittance() }),
            })
        })
        .collect()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SendIn {
    /// What the confirmation showed: `true` for a live connection, `false` for a sandbox. It must still be so.
    live: Option<bool>,
    purpose: Option<String>,
    /// The owner or admin checked the suppliers whose IBAN the bank did not confirm as theirs (`iban_warnings`).
    ibans_confirmed: bool,
}

/// Suppliers of a transfer batch whose latest bank check of the IBAN it pays warns (another holder, no such account):
/// shown in the confirmation step of "Send through your bank", where the owner or admin confirms them.
async fn iban_warnings(st: &AppState, ctx: &CompanyCtx, b: &Batch) -> AppResult<Vec<Value>> {
    if !b.data.method.is_empty() {
        return Ok(Vec::new());
    }
    let lines: Vec<(Uuid, &str)> =
        b.data.items.iter().filter_map(|i| Some((i.supplier_id?, i.iban.as_str()))).collect();
    let mut out = crate::verification::iban_warnings(st, ctx, "supplier", &lines).await?;
    for w in &mut out {
        let item = b.data.items.iter().find(|i| i.supplier_id.is_some_and(|s| w["supplier_id"] == json!(s)));
        w["name"] = json!(item.map(|i| &i.supplier_name));
    }
    Ok(out)
}

/// Sends an approved batch through the company's bank connection (owner or admin, after the batch's approval, never
/// from automation or the assistant): one instruction per transfer with its idempotency key. Also sends again what
/// got no answer, with the same keys: the bank never pays an instruction twice.
async fn send_bank(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    crate::integrations::require_full_scope(&ctx.auth)?;
    let b = load_batch(&st, &ctx, id).await?;
    let live = req.live.ok_or_else(|| AppError::field("live", "required"))?;
    let rules = settings(&st, &ctx).await?;
    if !rules.bank_payments {
        return Err(AppError::conflict("bank_payments_off", "The owner has not allowed payments through the bank"));
    }
    let purpose = req.purpose.map(|p| p.trim().to_ascii_uppercase()).filter(|p| !p.is_empty()).or(rules.bank_purpose);
    if purpose.as_ref().is_some_and(|p| p.len() != 3 || !p.bytes().all(|b| b.is_ascii_uppercase())) {
        return Err(AppError::field("purpose", "invalid"));
    }
    st.guard.hit(&format!("bank-pay:{}", ctx.id), 30, 3600).await?;
    let feature = feature(&b)?;
    let route = bankfeeds::pay_route(&st, &ctx, b.account_id, feature).await?.ok_or_else(no_route)?;
    if route.sandbox == live {
        return Err(mode_changed());
    }
    let warned = iban_warnings(&st, &ctx, &b).await?;
    if !warned.is_empty() {
        if !req.ibans_confirmed {
            return Err(AppError::conflict(
                "iban_unconfirmed",
                "The bank did not confirm the IBAN of some suppliers as theirs: check them with the suppliers, then confirm",
            ));
        }
        let suppliers: Vec<&Value> = warned.iter().map(|w| &w["supplier_id"]).collect();
        ctx.audit(&st.db, "payment_batch.iban_warnings_confirmed", json!({ "batch_id": id, "suppliers": suppliers }))
            .await;
    }
    let lease = bankfeeds::lease(&st, route.feed).await?;
    let res = send_locked(&st, &ctx, id, &route, feature, purpose).await;
    lease.release().await; // on errors too
    let b = res?;
    let names = account_names(&st, &ctx).await?;
    Ok(Json(detail(&ctx, &b, &names)))
}

/// `send_bank` under the connection's lease. The instructions are recorded (`unknown`) before the bank is called, so
/// nothing else pays the batch meanwhile (`BankSend::live`); an answer that never came leaves them so.
async fn send_locked(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    route: &PayRoute,
    feature: &str,
    purpose: Option<String>,
) -> AppResult<Batch> {
    let mut b = load_batch(st, ctx, id).await?;
    let now = rfc3339(OffsetDateTime::now_utc());
    let before = b.data.bank.clone();
    if !sendable(&b) {
        return Err(AppError::conflict("batch_status", "Nothing of this batch is left to send"));
    }
    if b.data.bank.is_none() && file_downloaded(st, ctx, &b).await? {
        return Err(file_downloaded_error());
    }
    // Hold the submitted amounts and beneficiaries through the write that
    // records this attempt. Earlier transfers may already be settled.
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &b).await?;
    let items = match &b.data.bank {
        Some(s) if s.provider != route.provider => return Err(no_route()),
        Some(s) if s.sandbox != route.sandbox => return Err(mode_changed()),
        Some(s) => {
            let transfers = transfers(&b.data.items);
            let mut items = Vec::new();
            for payment in s.payments.iter().filter(|p| p.outstanding()) {
                let t = transfers
                    .iter()
                    .find(|t| t.first().end_to_end == payment.end_to_end && t.amount == payment.amount)
                    .ok_or_else(batch_changed)?;
                items.extend_from_slice(&t.items);
            }
            items
        }
        None => b.data.items.iter().collect(),
    };
    let suppliers: Vec<Uuid> = items.iter().filter_map(|i| i.supplier_id).collect::<HashSet<_>>().into_iter().collect();
    sqlx::query("SELECT id FROM suppliers WHERE company_id=$1 AND id=ANY($2) ORDER BY id FOR SHARE")
        .bind(ctx.id)
        .bind(&suppliers)
        .fetch_all(&mut *tx)
        .await?;
    expenses::lock_rows(&mut tx, ctx, &items.iter().map(|i| i.expense_id).collect::<Vec<_>>()).await?;
    check_items(st, ctx, &b, &items).await?;
    for supplier in suppliers {
        crate::sanctions::hold_supplier_confirmed(st, ctx, supplier).await?;
    }
    if crate::bank::payer_locked(&mut tx, ctx, b.account_id).await?.currency != b.data.currency {
        return Err(AppError::conflict("batch_changed", "The paying account's currency changed"));
    }
    match &mut b.data.bank {
        None => {
            let payments: Vec<BankPayment> = transfers(&b.data.items)
                .iter()
                .filter(|t| !t.amount.is_zero())
                .map(|t| BankPayment {
                    end_to_end: t.first().end_to_end.clone(),
                    key: format!("{}:{}", b.id, t.first().end_to_end),
                    amount: t.amount,
                    status: "unknown".into(),
                    ..Default::default()
                })
                .collect();
            if payments.is_empty() {
                return Err(AppError::conflict("nothing_to_pay", "Its credit notes cover every bill: mark it sent"));
            }
            b.data.bank = Some(BankSend {
                feed: route.feed,
                provider: route.provider.clone(),
                provider_name: route.provider_name.clone(),
                sandbox: route.sandbox,
                purpose: purpose.filter(|_| feature == "payments"),
                sent_by_name: ctx.auth.name.clone(),
                attempts: vec![now],
                checked_at: None,
                payments,
            });
        }
        Some(s) => s.resend(now),
    }
    let status = b.status.clone();
    transition_tx(&mut tx, ctx, &mut b, &[status.as_str()], &status).await?;
    tx.commit().await?;
    let s = b.data.bank.as_ref().expect("recorded above");
    ctx.audit(
        &st.db,
        "payment_batch.bank_sent",
        json!({ "batch_id": id, "payments": s.payments.len(), "attempt": s.attempts.len() }),
    )
    .await;
    let execution = v::parse_date(&b.data.execution_date).unwrap_or(Date::MIN).max(invoices::today());
    let mut body = json!({ "account": route.account, "batch_key": s.batch_key(), "execution_date": execution.to_string(),
                           "payments": instructions(&b.data, s) });
    if feature == "payments" {
        body["purpose"] = json!(s.purpose);
    }
    let path = if feature == "payments" { "payments" } else { "bill_payments" };
    match bankfeeds::call_locked(st, ctx, route.feed, feature, path, body).await {
        Ok(v) => apply(st, ctx, id, &v["payments"]).await,
        // No answer: the bank may have it. It stays `unknown` until the bank says (`check_bank`) or it is sent again.
        Err(Fail::Bridge("provider_unavailable")) => Err(Fail::Bridge("provider_unavailable").into()),
        // Refused before reaching the bank: this attempt is undone.
        Err(e) => {
            let mut tx = ctx.begin(&st.db).await?;
            let mut now = load_for_update(&mut tx, ctx, id).await?;
            now.data.bank = before;
            let status = now.status.clone();
            transition_tx(&mut tx, ctx, &mut now, &[status.as_str()], &status).await?;
            tx.commit().await?;
            Err(e.into())
        }
    }
}

/// The bank's answer (`payments` of the bridge, untrusted) on the batch's instructions: a final status stays; a
/// rejection takes its transfer's items out of `items` (returned, open again); `not_found` counts as `not_sent` only
/// once `waited`. Keys the batch did not send are ignored; references and codes are cut to one short line.
pub(crate) fn take_answer(s: &mut BankSend, items: &mut Vec<Item>, answer: &Value, waited: bool) -> Vec<Uuid> {
    let mut released: Vec<Uuid> = Vec::new();
    for a in answer.as_array().into_iter().flatten() {
        let Some(p) = s.payments.iter_mut().find(|p| a["idempotency_key"].as_str() == Some(p.key.as_str())) else {
            continue;
        };
        if matches!(p.status.as_str(), "completed" | "rejected") {
            continue;
        }
        let text = |k: &str| {
            a[k].as_str()
                .map(|v| v.chars().filter(|c| !c.is_control()).take(64).collect::<String>())
                .filter(|v| !v.is_empty())
        };
        match a["status"].as_str() {
            Some(new @ ("pending" | "completed")) => p.status = new.into(),
            Some("rejected") => {
                p.status = "rejected".into();
                let (gone, kept) = std::mem::take(items).into_iter().partition(|i| i.end_to_end == p.end_to_end);
                *items = kept;
                p.released = gone;
                released.extend(p.released.iter().map(|i| i.expense_id));
            }
            // Nothing at the bank a while after it was sent: it never arrived (sending it again stays safe).
            Some("not_found") if p.status == "unknown" && waited => p.status = "not_sent".into(),
            _ => {}
        }
        p.reference = text("reference").or(p.reference.take());
        p.reason = text("reason").or(p.reason.take());
    }
    released
}

/// What the bank said, applied under the batch's row lock: statuses recorded (a final one stays); a rejected payment's
/// bills and credit notes leave the batch, open again; the batch is sent once the bank has any of it, and cancelled
/// when it refused all of it, unless transfers its credit notes cover are left: those are set off, and the batch paid.
/// Bills are paid only by the bank line, as for a file.
async fn apply(st: &AppState, ctx: &CompanyCtx, id: Uuid, answer: &Value) -> AppResult<Batch> {
    let now = OffsetDateTime::now_utc();
    let mut tx = ctx.begin(&st.db).await?;
    let mut b = load_for_update(&mut tx, ctx, id).await?;
    let mut s = b.data.bank.take().ok_or_else(batch_changed)?;
    let waited = s
        .attempts
        .last()
        .and_then(|a| OffsetDateTime::parse(a, &Rfc3339).ok())
        .is_none_or(|t| (now - t).whole_seconds() >= NOT_SENT_AFTER);
    // A batch the bank line already paid (or a cancelled one) keeps its bills: the books are the truth there.
    let mut settled = Vec::new();
    let items = if matches!(b.status.as_str(), "approved" | "sent") { &mut b.data.items } else { &mut settled };
    let released = take_answer(&mut s, items, answer, waited);
    s.checked_at = Some(rfc3339(now));
    let count = |w: &str| s.payments.iter().filter(|p| p.status == w).count();
    let summary = json!({ "batch_id": id, "pending": count("pending"), "completed": count("completed"),
                          "rejected": count("rejected"), "not_sent": count("not_sent"), "unknown": count("unknown") });
    let accepted = count("pending") + count("completed") > 0;
    b.data.bank = Some(s);
    if !released.is_empty() {
        sqlx::query("UPDATE payment_batch_items SET live = false WHERE batch_id = $1 AND expense_id = ANY($2)")
            .bind(id)
            .bind(&released)
            .execute(&mut *tx)
            .await?;
    }
    let from = b.status.clone();
    let to = if b.data.items.is_empty() {
        "cancelled" // the bank refused every payment
    } else if from == "approved" && accepted {
        "sent"
    } else {
        from.as_str()
    };
    let to = to.to_string();
    if to == "sent" && from == "approved" {
        set_off(st, &mut tx, ctx, &b).await?;
        b.data.sent_at.get_or_insert_with(|| rfc3339(now));
    }
    transition_tx(&mut tx, ctx, &mut b, &[from.as_str()], &to).await?;
    ctx.audit_tx(&mut tx, "payment_batch.bank_status", summary).await?;
    if to != from {
        ctx.audit_tx(&mut tx, &format!("payment_batch.{to}"), json!({ "batch_id": id, "by": "bank" })).await?;
    }
    let settle = !released.is_empty() && matches!(to.as_str(), "approved" | "sent");
    if settle {
        // What is left may be only transfers its credit notes cover: nothing for a bank line, nor for the bank (every
        // payment of a batch still approved was rejected), so they are set off and the batch is paid.
        settle_batches(st, &mut tx, ctx, &[id]).await?;
    }
    tx.commit().await?;
    b.status = to.clone();
    if to == "sent" && to != from {
        crate::rules::emit(st, ctx.id, "payment_batch", id, "sent", &[], &[]).await;
    }
    if !released.is_empty() || to != from {
        touch_portals(st, ctx, &b).await;
    }
    if settle {
        b = load_batch(st, ctx, id).await?;
    }
    Ok(b)
}

/// Asks the bank about the batch's open instructions (`unknown` or `pending`) and applies its answer.
pub async fn check_bank(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Batch> {
    let b = load_batch(st, ctx, id).await?;
    let s = b
        .data
        .bank
        .as_ref()
        .ok_or_else(|| AppError::conflict("not_bank_batch", "This batch was not sent through the bank"))?;
    let open: Vec<Value> = s
        .payments
        .iter()
        .filter(|p| matches!(p.status.as_str(), "unknown" | "pending"))
        .map(|p| json!({ "idempotency_key": p.key, "reference": p.reference }))
        .collect();
    if open.is_empty() {
        return Ok(b);
    }
    let feature = feature(&b)?;
    // A live batch is never asked of a sandbox, whose "nothing here" would free bills the bank may still pay.
    let route = bankfeeds::pay_route(st, ctx, b.account_id, feature)
        .await?
        .filter(|r| r.provider == s.provider && (s.sandbox || !r.sandbox))
        .ok_or_else(no_route)?;
    let path = if feature == "payments" { "payments/status" } else { "bill_payments/status" };
    let lease = bankfeeds::lease(st, route.feed).await?;
    let res = bankfeeds::call_locked(
        st,
        ctx,
        route.feed,
        feature,
        path,
        json!({ "batch_key": s.batch_key(), "payments": open }),
    )
    .await;
    lease.release().await;
    apply(st, ctx, id, &res?["payments"]).await
}

async fn bank_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("bank-pay-status:{id}"), 60, 3600).await?;
    let b = check_bank(&st, &ctx, id).await?;
    let names = account_names(&st, &ctx).await?;
    Ok(Json(detail(&ctx, &b, &names)))
}

/// When a member opens the company: the bank's statuses of batches with open instructions not asked for a while, a few
/// per run. Statuses only: nothing is ever sent from here.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let now = OffsetDateTime::now_utc();
    let due: Vec<Uuid> = load_batches(st, ctx)
        .await?
        .into_iter()
        .filter(|b| matches!(b.status.as_str(), "approved" | "sent"))
        .filter(|b| {
            b.data.bank.as_ref().is_some_and(|s| {
                s.payments.iter().any(|p| matches!(p.status.as_str(), "unknown" | "pending"))
                    && s.checked_at
                        .as_deref()
                        .and_then(|c| OffsetDateTime::parse(c, &Rfc3339).ok())
                        .is_none_or(|c| (now - c).whole_seconds() >= CHECK_EVERY)
            })
        })
        .map(|b| b.id)
        .take(5)
        .collect();
    let mut checked = 0;
    for id in due {
        // A bank that does not answer is asked again later, a few times an hour at most.
        if st.guard.hit(&format!("bank-pay-auto:{id}"), 4, 3600).await.is_ok() && check_bank(st, ctx, id).await.is_ok()
        {
            checked += 1;
        }
    }
    Ok(json!({ "checked": checked }))
}

#[derive(Deserialize)]
struct AccountQuery {
    account_id: Uuid,
}

/// What the account's bank connection offers: payments, bill payments with its billers, and whether the owner allows
/// them; `null` where there is none.
async fn bank_options(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AccountQuery>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let rules = settings(&st, &ctx).await?;
    let route_json = |r: &PayRoute| json!({ "provider_name": r.provider_name, "sandbox": r.sandbox });
    let payments = bankfeeds::pay_route(&st, &ctx, q.account_id, "payments").await?;
    let bills = bankfeeds::pay_route(&st, &ctx, q.account_id, "bill_payments").await?;
    let mut bill_json = bills.as_ref().map(route_json);
    if let (Some(r), Some(out), true) = (&bills, &mut bill_json, rules.bank_payments) {
        let lease = bankfeeds::lease(&st, r.feed).await?;
        let res = bankfeeds::call_locked(&st, &ctx, r.feed, "bill_payments", "bill_payments/billers", json!({})).await;
        lease.release().await;
        let text = |v: &Value, max: usize| v.as_str().map(|s| s.chars().take(max).collect::<String>());
        let list: Vec<Value> = res?["billers"]
            .as_array()
            .into_iter()
            .flatten()
            .take(200)
            .filter_map(|b| {
                Some(json!({ "id": text(&b["id"], 40)?, "name": text(&b["name"], 140)?,
                             "needs_type": b["needs_type"] == true, "needs_auth_code": b["needs_auth_code"] == true }))
            })
            .collect();
        out["billers"] = json!(list);
    }
    Ok(Json(json!({ "enabled": rules.bank_payments, "purpose": rules.bank_purpose,
                    "payments": payments.as_ref().map(route_json), "bill_payments": bill_json })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InquiryIn {
    account_id: Option<Uuid>,
    biller: String,
    consumer_number: String,
    bill_type: Option<String>,
    auth_code: Option<String>,
}

/// What a biller says is due on a consumer account, through the account's bank connection.
async fn bill_inquiry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<InquiryIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    check_biller(&mut e, &req.biller, &req.consumer_number, &req.bill_type, &req.auth_code);
    if req.account_id.is_none() {
        e.add("account_id", "required");
    }
    e.finish()?;
    st.guard.hit(&format!("bill-inquiry:{}", ctx.id), 60, 3600).await?;
    let account = req.account_id.expect("checked above");
    let route = bankfeeds::pay_route(&st, &ctx, account, "bill_payments").await?.ok_or_else(no_route)?;
    let lease = bankfeeds::lease(&st, route.feed).await?;
    let body = json!({ "biller": req.biller, "consumer_number": req.consumer_number, "bill_type": req.bill_type,
                       "auth_code": req.auth_code });
    let res = bankfeeds::call_locked(&st, &ctx, route.feed, "bill_payments", "bill_payments/inquiry", body).await;
    lease.release().await;
    let v = res?;
    let bad =
        || AppError::new(StatusCode::BAD_GATEWAY, "bank_unavailable", "The bank bridge sent an unreadable answer");
    let due = v["amount_due"]
        .as_str()
        .and_then(|a| a.parse::<Decimal>().ok())
        .filter(|d| *d >= Decimal::ZERO)
        .ok_or_else(bad)?;
    let currency =
        v["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase())).ok_or_else(bad)?;
    let text = |k: &str, max: usize| {
        v[k].as_str().map(|s| s.chars().filter(|c| !c.is_control()).take(max).collect::<String>())
    };
    Ok(Json(json!({ "amount_due": round2(due), "currency": currency, "bill_reference": text("bill_reference", 64),
                    "customer_name": text("customer_name", 140) })))
}

// ---------------------------------------------------------------------------
// AI tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_bills_to_pay",
        description: "Approved supplier bills that are still owed (state unpaid), or in a payment batch (scheduled, in_progress), with due dates and amounts. Optional due_by (YYYY-MM-DD) and currency filters.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "due_by": { "type": "string" }, "currency": { "type": "string" } }), &[]),
    },
    Tool {
        name: "list_payment_batches",
        description: "Supplier payment batches (newest first) with status (pending approval, approved, sent, paid, cancelled), bank account and total.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "create_payment_batch",
        description: "Put owed supplier bills (expense ids from list_bills_to_pay) in a payment batch for one bank account (account_id from list_bank_accounts). Nothing is paid: a member downloads the bank file, uploads it to the bank and marks it sent; batches above the owner's amount wait for a second member's approval. Open credit notes of the same suppliers are set against their bills (oldest first, whole notes, while something is left to pay).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "account_id": { "type": "string" }, "expense_ids": { "type": "array", "items": { "type": "string" } },
                        "execution_date": { "type": "string", "description": "YYYY-MM-DD, default today" }, "note": { "type": "string" },
                        "method": { "type": "string", "enum": ["transfer", "cheque"], "description": "cheque: one cheque per supplier, issued when the batch is marked sent" } }),
                &["account_id", "expense_ids"],
            )
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_bills_to_pay" => {
                let by = s("due_by").and_then(|d| v::parse_date(&d));
                let list: Vec<Value> = bills(st, ctx)
                    .await?
                    .iter()
                    .filter(|b| matches!(b.state, "unpaid" | "on_hold" | "scheduled" | "in_progress"))
                    .filter(|b| s("currency").is_none_or(|c| c.eq_ignore_ascii_case(&b.e.data.currency)))
                    .filter(|b| by.is_none_or(|by| b.due.as_deref().and_then(v::parse_date).is_none_or(|d| d <= by)))
                    .take(200)
                    .map(BillRow::to_json)
                    .collect();
                Ok((json!({ "bills": list }), None))
            }
            "list_payment_batches" => {
                let names = account_names(st, ctx).await?;
                let list: Vec<Value> =
                    load_batches(st, ctx).await?.iter().take(50).map(|b| summary(ctx, b, &names)).collect();
                Ok((json!({ "batches": list }), None))
            }
            _ => {
                let ids = input["expense_ids"].as_array().into_iter().flatten();
                let ids: Option<Vec<Uuid>> = ids.map(|x| x.as_str()?.trim().parse().ok()).collect();
                let req = CreateIn {
                    account_id: crate::agent::tool_id(input, "account_id", "account_id")?,
                    execution_date: s("execution_date"),
                    expense_ids: ids.ok_or_else(|| AppError::field("expense_ids", "invalid"))?,
                    note: s("note"),
                    method: s("method"),
                    biller: None,
                    ..Default::default()
                };
                let b = create_batch(st, ctx, req).await?;
                let summary_text = format!(
                    "Payment batch {} ({}): {} {} for {} bills, less {} credit notes",
                    b.number,
                    b.status,
                    b.data.currency,
                    crate::purchasing::grouped(b.data.total()),
                    b.data.bills(),
                    b.data.items.len() - b.data.bills()
                );
                let card = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: summary_text,
                    link: Some(format!("/c/{}/supplier-payments/{}", ctx.id, b.id)),
                };
                let names = account_names(st, ctx).await?;
                Ok((detail(ctx, &b, &names), Some(card)))
            }
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn item(name: &str, iban: &str, number: &str, amount: &str, e2e: &str) -> Item {
        Item {
            expense_id: Uuid::new_v4(),
            supplier_name: name.into(),
            country: "AE".into(),
            iban: iban.into(),
            bic: (name == "Gulf Paper").then(|| "NBADAEAA".into()),
            bill_number: Some(number.into()),
            bill_date: "2026-12-01".into(),
            amount: d(amount),
            end_to_end: e2e.into(),
            ..Default::default()
        }
    }

    fn batch() -> BatchData {
        BatchData {
            execution_date: "2026-12-14".into(),
            currency: "AED".into(),
            items: vec![
                item("Gulf Paper", "AE070331234567890123456", "GP-1", "1050.00", "PAY-00001-1"),
                item("Desert <Ink> & Co", "AE580260001015333439201", "DI-7", "210.50", "PAY-00001-2"),
                item("Gulf Paper", "AE070331234567890123456", "GP-2", "99.50", "PAY-00001-1"),
            ],
            rate: Decimal::ONE,
            ..Default::default()
        }
    }

    fn debtor() -> Debtor {
        Debtor { name: "Ops".into(), iban: "AE950210000000693123456".into(), bic: None }
    }

    #[test]
    fn shared_collection_advice() {
        let mut b = batch();
        for (i, item) in b.items.iter_mut().enumerate() {
            item.supplier_id = Some(Uuid::from_u128(if i == 1 { 2 } else { 1 }));
            item.end_to_end = "PAY-1".into();
        }
        let advice = remittances(&b.items);
        assert_eq!(advice.len(), 2);
        assert_eq!(advice[0].amount.to_string(), "1149.50");
        assert_eq!(advice[1].amount.to_string(), "210.50");
        assert_eq!(transfers(&b.items).len(), 1);
    }

    #[test]
    fn pain001_has_the_iso_structure_and_sums() {
        let created = OffsetDateTime::from_unix_timestamp(1_797_000_000).unwrap();
        let mut data = batch();
        data.debtor_city = Some("Dubai".into());
        data.items[0].city = Some("Al Ain & City".into());
        let x = pain001("PAY-00001", created, "Falcon Trading LLC", &debtor(), &data);
        assert!(x.contains("<TwnNm>Dubai</TwnNm><Ctry>AE</Ctry></PstlAdr></Dbtr>"));
        assert!(x.contains("<TwnNm>Al Ain &amp; City</TwnNm><Ctry>AE</Ctry></PstlAdr></Cdtr>"));
        assert!(x.contains("<PstlAdr><Ctry>AE</Ctry></PstlAdr></Cdtr>"));
        let doc = roxmltree::Document::parse(&x).expect("well-formed XML");
        let root = doc.root_element();
        assert_eq!(root.tag_name().namespace(), Some("urn:iso:std:iso:20022:tech:xsd:pain.001.001.03"));
        let find = |n: roxmltree::Node<'_, '_>, name: &str| n.descendants().filter(|c| c.has_tag_name(name)).count();
        let first =
            |name: &str| root.descendants().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).unwrap().to_string();
        // Element order of the schema: GrpHdr, then PmtInf with its children in sequence.
        let grp: Vec<&str> = root
            .descendants()
            .find(|c| c.has_tag_name("GrpHdr"))
            .unwrap()
            .children()
            .filter(|c| c.is_element())
            .map(|c| c.tag_name().name())
            .collect();
        assert_eq!(grp, ["MsgId", "CreDtTm", "NbOfTxs", "CtrlSum", "InitgPty"]);
        let pmt: Vec<&str> = root
            .descendants()
            .find(|c| c.has_tag_name("PmtInf"))
            .unwrap()
            .children()
            .filter(|c| c.is_element())
            .map(|c| c.tag_name().name())
            .collect();
        assert_eq!(
            pmt,
            [
                "PmtInfId",
                "PmtMtd",
                "BtchBookg",
                "NbOfTxs",
                "CtrlSum",
                "ReqdExctnDt",
                "Dbtr",
                "DbtrAcct",
                "DbtrAgt",
                "ChrgBr",
                "CdtTrfTxInf",
                "CdtTrfTxInf"
            ]
        );
        assert_eq!(first("NbOfTxs"), "2", "one transfer per supplier account");
        assert_eq!(first("CtrlSum"), "1360.00");
        assert_eq!(first("CreDtTm"), "2026-12-11T18:40:00", "Gulf time, no offset (ISODateTime)");
        let amounts: Vec<&str> =
            root.descendants().filter(|c| c.has_tag_name("InstdAmt")).filter_map(|c| c.text()).collect();
        assert_eq!(amounts, ["1149.50", "210.50"]);
        assert_eq!(find(root, "CdtrAgt"), 1, "a creditor agent only where the BIC is known");
        let othr = root.descendants().find(|c| c.has_tag_name("Othr")).and_then(|o| o.first_element_child());
        assert_eq!(othr.and_then(|c| c.text()), Some("NOTPROVIDED"), "debtor agent without a BIC");
        let ustrd: Vec<&str> =
            root.descendants().filter(|c| c.has_tag_name("Ustrd")).filter_map(|c| c.text()).collect();
        assert_eq!(ustrd, ["GP-1, GP-2", "DI-7"]);
        assert!(x.contains("Desert &lt;Ink&gt; &amp; Co"), "names are escaped");
        // Optional: validate against the official XSD where a copy is available offline.
        if let Ok(xsd) = std::env::var("PAIN001_XSD") {
            let path = std::env::temp_dir().join(format!("pain-{}.xml", Uuid::new_v4()));
            std::fs::write(&path, &x).unwrap();
            let out =
                std::process::Command::new("xmllint").args(["--noout", "--schema", &xsd]).arg(&path).output().unwrap();
            let _ = std::fs::remove_file(&path);
            assert!(out.status.success(), "XSD: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    #[test]
    fn csv_follows_the_layout() {
        let mut layout = CsvLayout { delimiter: ";".into(), ..Default::default() };
        layout.columns.push(CsvColumn { header: "Purpose".into(), field: "fixed".into(), value: Some("SUP".into()) });
        let csv = csv_file(&layout, "PAY-00001", "Falcon", &debtor(), &batch());
        let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 3, "a header and one row per transfer");
        assert!(lines[0].starts_with("\"Beneficiary name\";\"Beneficiary IBAN\""));
        assert_eq!(
            lines[1],
            "\"Gulf Paper\";\"AE070331234567890123456\";\"NBADAEAA\";\"1149.50\";\"AED\";\"2026-12-14\";\"PAY-00001-1\";\"GP-1, GP-2\";\"SUP\""
        );
        let mut bad = CsvLayout { delimiter: "x".into(), ..Default::default() };
        bad.columns[0].field = "salary".into();
        bad.columns.push(CsvColumn { header: "Fixed".into(), field: "fixed".into(), value: None });
        let mut e = Errors::default();
        bad.validate(&mut e);
        let AppError::Validation(fields) = e.finish().unwrap_err() else { panic!("field errors") };
        for f in ["csv.delimiter", "csv.columns.0.field", "csv.columns.8.value"] {
            assert!(fields.iter().any(|(k, _)| k == f), "{f}: {fields:?}");
        }
        // A formula in a supplier's name never reaches a spreadsheet as one.
        let mut b = batch();
        b.items[0].supplier_name = "=HYPERLINK(\"x\")".into();
        assert!(csv_file(&CsvLayout::default(), "PAY-1", "F", &debtor(), &b).contains("\"'=HYPERLINK(\"\"x\"\")\""));
    }

    /// A batch sent through the bank with two transfers (one with a credit note), statuses as given.
    pub(crate) fn bank_batch(first: &str, second: &str) -> (BankSend, Vec<Item>) {
        let items = vec![
            item("Gulf Paper", "AE580260001015333439201", "GP-1", "105.00", "PAY-00001-1"),
            item("Desert Ink", "AE070331234567890123456", "DI-1", "210.00", "PAY-00001-2"),
            item("Desert Ink", "AE070331234567890123456", "DI-CN", "-10.00", "PAY-00001-2"),
        ];
        let pay = |e2e: &str, status: &str, amount: &str| BankPayment {
            end_to_end: e2e.into(),
            key: format!("b:{e2e}"),
            amount: d(amount),
            status: status.into(),
            ..Default::default()
        };
        let s = BankSend {
            payments: vec![pay("PAY-00001-1", first, "105.00"), pay("PAY-00001-2", second, "200.00")],
            ..Default::default()
        };
        (s, items)
    }

    #[test]
    fn bank_answers() {
        let (mut s, mut items) = bank_batch("unknown", "pending");
        let answer = json!([
            { "idempotency_key": "b:PAY-00001-1", "status": "completed", "reference": "REF\u{7}-1" },
            { "idempotency_key": "b:PAY-00001-2", "status": "rejected", "reason": "ACCOUNT_CLOSED" },
            { "idempotency_key": "b:PAY-99999-9", "status": "rejected" }
        ]);
        assert_eq!(s.batch_key(), "b", "the keys' batch, whatever the batch's id is now");
        let released = take_answer(&mut s, &mut items, &answer, false);
        assert_eq!((s.payments[0].status.as_str(), s.payments[0].reference.as_deref()), ("completed", Some("REF-1")));
        assert_eq!(s.payments[1].status, "rejected");
        assert_eq!(released.len(), 2, "the bill and its credit note leave together");
        assert_eq!(items.len(), 1);
        assert!(s.live(), "the completed one keeps the batch from other ways of paying");
        // Final statuses stay whatever comes later.
        let again = json!([{ "idempotency_key": "b:PAY-00001-1", "status": "rejected" }, { "idempotency_key": "b:PAY-00001-2", "status": "completed" }]);
        assert!(take_answer(&mut s, &mut items, &again, true).is_empty());
        assert_eq!((s.payments[0].status.as_str(), s.payments[1].status.as_str()), ("completed", "rejected"));
        // Nothing at the bank: "not sent" only once the wait is over, and only for what got no answer.
        let (mut s, mut items) = bank_batch("unknown", "pending");
        let none = json!([{ "idempotency_key": "b:PAY-00001-1", "status": "not_found" }, { "idempotency_key": "b:PAY-00001-2", "status": "not_found" }]);
        take_answer(&mut s, &mut items, &none, false);
        assert_eq!(s.payments[0].status, "unknown");
        take_answer(&mut s, &mut items, &none, true);
        assert_eq!((s.payments[0].status.as_str(), s.payments[1].status.as_str()), ("not_sent", "pending"));
        assert!(s.live(), "pending at the bank");
        assert!(take_answer(&mut s, &mut items, &json!({ "payments": "x" }), true).is_empty(), "not a list");
    }

    #[test]
    fn not_received_is_sent_again_or_cancelled() {
        let (s, items) = bank_batch("not_sent", "rejected");
        let mut b = Batch {
            id: Uuid::nil(),
            number: "PAY-00001".into(),
            status: "approved".into(),
            account_id: Uuid::nil(),
            created_by: None,
            approved_by: None,
            data: BatchData { items, bank: Some(s), ..Default::default() },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        assert!(sendable(&b) && !b.data.bank.as_ref().unwrap().live(), "sent again, or cancelled");
        assert!(through_bank(&b).is_err(), "no file or \"mark sent\": the instruction could then go twice");
        // Sent again: unknown until the bank answers, so never cancelled meanwhile; a rejection stays.
        let mut again = b.data.bank.clone().unwrap();
        again.resend("2026-12-15T10:00:00Z".into());
        assert_eq!((again.payments[0].status.as_str(), again.payments[1].status.as_str()), ("unknown", "rejected"));
        assert!(again.live() && again.attempts.len() == 1);
        b.status = "cancelled".into();
        assert!(!sendable(&b), "a cancelled batch's bills may be paid another way by now");
        b.data.bank.as_mut().unwrap().payments[0].status = "rejected".into();
        b.status = "approved".into();
        // All rejected (the batch is cancelled then): still never a file, as for any batch sent through the bank.
        assert!(through_bank(&b).is_err() && !sendable(&b));
    }

    #[test]
    fn owed_bills() {
        // A bill is owed until its payments settle it, past its due date too; a purchase paid when bought never is.
        let bill = |due: Option<&str>, paid: &[&str]| StoredExpense {
            id: Uuid::new_v4(),
            data: expenses::ExpenseData {
                date: "2026-12-01".into(),
                net_amount: d("100"),
                vat_amount: d("5"),
                due_date: due.map(str::to_string),
                payments: Some(
                    paid.iter()
                        .map(|a| expenses::BillPayment {
                            amount: d(a),
                            date: "2026-12-05".into(),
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
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
            deferral: None,
            rules_from: None,
        };
        assert_eq!(owed(&bill(Some("2026-12-20"), &[])), Some(Some("2026-12-20".into())));
        assert_eq!(owed(&bill(Some("2026-12-10"), &[])), Some(Some("2026-12-10".into())), "overdue: still owed");
        let part = bill(Some("2026-12-10"), &["40"]);
        assert_eq!((owed(&part).is_some(), payable(&part)), (true, d("65.00")), "a part payment leaves the rest");
        assert_eq!(owed(&bill(Some("2026-12-10"), &["40", "65"])), None, "paid in two parts");
        assert_eq!(owed(&bill(None, &[])), None, "paid when bought");
        let mut pending = bill(Some("2026-12-20"), &[]);
        pending.approval = Some("pending".into());
        assert_eq!(owed(&pending), None, "approved bills only");
        let mut imported = bill(None, &[]);
        imported.imported = Some(Date::from_calendar_date(2026, time::Month::December, 1).unwrap());
        assert_eq!(owed(&imported), Some(None), "an open bill brought over");
    }
}
