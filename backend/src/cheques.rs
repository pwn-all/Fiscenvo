//! Cheques received and issued (B085) and cheque books with printed leaves (B088): docs/BANK.md "Cheques".
//!
//! A received cheque settles the invoices it is allocated to through payments the register records on them into the
//! PDC receivable account (1120, a role account): the receivable leaves on the day the cheque is received, the bank
//! gets the money when the cheque clears, by a bank line or marked by hand, never before the cheque's date (Federal
//! Decree-Law 50/2022 Art. 648: a cheque is not presented before the date written on it). An issued cheque settles
//! bills the same way through 2060 PDC payable. A bounce, a partial payment by the drawee (Art. 648(2): the bank pays
//! what the account holds), a return or a cancel reverses the cheque's payments with negative ones on its own day: the
//! documents reopen, nothing is deleted and the cheque keeps its history. Security cheques and cheques not allocated
//! yet post nothing. The cash basis and Corporate Tax count a cheque on the day it clears (`ledger::cash_receipt`,
//! `BillPayment::money_day`). Six months after its date a cheque held is stale (Art. 649).
use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::access::Area;
use crate::agent::{ChatAction, tool_decimal, tool_id};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, BillPayment};
use crate::invoices::{self, Deposit, Payment};
use crate::ledger::{self, acct};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "cheques.data",
        aad: "cheques",
        select: "SELECT id, data FROM cheques WHERE company_id = $1",
        update: "UPDATE cheques SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "cheque_books.data",
        aad: "cheque_books",
        select: "SELECT id, data FROM cheque_books WHERE company_id = $1",
        update: "UPDATE cheque_books SET data = $2 WHERE id = $1",
    },
];

/// Cheques of one schedule at most (five years of monthly rent).
const MAX_SCHEDULE: u32 = 60;
/// Documents one cheque settles at most.
pub(crate) const MAX_LINKS: usize = 50;
/// Days before its date a cheque is reminded of (to deposit it, or to fund the account it is drawn on).
pub const REMIND_DAYS: i64 = 7;
/// Months after its date a cheque is presented within (Decree-Law 50/2022 Art. 649): later it is stale.
const STALE_MONTHS: i32 = 6;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// What a cheque settles: an issued invoice (received cheques) or a bill (issued ones), and how much of it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Link {
    /// `invoice` or `expense`.
    pub kind: String,
    pub id: Uuid,
    pub amount: Decimal,
    /// The document's number (or supplier and date) when allocated, for the register's list.
    pub label: String,
}

/// One step of a cheque's life, kept for good.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Event {
    pub status: String,
    /// The day it happened (what the books date it on).
    pub date: String,
    /// When it was recorded, and by whom.
    pub at: String,
    pub by: String,
    /// The bank's reason for a bounce, why a cheque was returned, cancelled or reprinted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<Decimal>,
}

/// How a cheque cleared: the bank account (its ledger code) and day, and the statement line that showed it (`None`:
/// marked by hand). A line that later shows a cheque marked by hand keeps that marking to restore on its undo.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Clearing {
    pub date: String,
    pub account: String,
    pub line: Option<Uuid>,
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_hand: Option<Box<Clearing>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ChequeData {
    /// Earlier collections of this instrument. The last collection remains independently matchable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior: Vec<Collection>,
    pub number: String,
    /// The bank the cheque is drawn on.
    pub bank: String,
    /// Who signed it (received) or who it is payable to (issued), as written on it.
    pub party: String,
    /// The customer (received) or supplier (issued).
    pub contact_id: Option<Uuid>,
    pub amount: Decimal,
    pub currency: String,
    /// The day it was received or handed over.
    pub date: String,
    /// Held as a guarantee (a tenant's, an employee's): it settles nothing and posts nothing.
    pub security: bool,
    pub memo: Option<String>,
    pub links: Vec<Link>,
    /// Our bank account: the one an issued cheque is drawn on, the one a received cheque was deposited to.
    pub account_id: Option<Uuid>,
    pub deposited_on: Option<String>,
    pub cleared: Option<Clearing>,
    /// What the drawee paid of a partly funded cheque (Decree-Law 50/2022 Art. 648(2)).
    pub paid: Option<Decimal>,
    pub replaces: Option<Uuid>,
    pub replaced_by: Option<Uuid>,
    /// Crossed "A/C Payee Only" when printed.
    pub payee_only: bool,
    /// The supplier payment batch that issued it (`supplier_payments.rs`).
    pub batch: Option<Uuid>,
    pub history: Vec<Event>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Collection {
    pub clearing: Clearing,
    pub payments: Vec<Uuid>,
    pub account_id: Option<Uuid>,
}

impl ChequeData {
    pub(crate) fn collected(&self, id: Uuid) -> bool {
        self.prior.iter().any(|a| a.payments.contains(&id))
    }
    fn previous(&self) -> Decimal {
        self.prior.iter().map(|a| a.clearing.amount).sum()
    }
}

pub struct Cheque {
    pub id: Uuid,
    pub direction: String,
    pub status: String,
    pub cheque_date: Date,
    pub book_id: Option<Uuid>,
    pub data: ChequeData,
    pub updated_at: OffsetDateTime,
}

impl Cheque {
    fn incoming(&self) -> bool {
        self.direction == "in"
    }

    /// A later allocation, re-presentation or partial payment starts a new holding. A bank
    /// clearance or return before that point would reverse money before it entered the register.
    fn held_from(&self) -> Date {
        let mut start = v::parse_date(&self.data.date).unwrap_or(Date::MIN);
        let mut partials = Vec::new();
        for e in &self.data.history {
            let Some(day) = v::parse_date(&e.date) else { continue };
            match e.status.as_str() {
                "allocated" | "deposited" | "bounced" => start = start.max(day),
                "partly_paid" => partials.push(day),
                "undo_partial" => {
                    partials.pop();
                }
                _ => {}
            }
        }
        partials.last().copied().unwrap_or(start).max(start)
    }

    /// The day it came back (bounced, returned or cancelled) since it was last held: its documents were open again then.
    fn back_on(&self) -> Option<Date> {
        self.data.history.iter().fold(None, |back, e| match e.status.as_str() {
            "bounced" | "returned" | "cancelled" => back.or(v::parse_date(&e.date)),
            "held" | "in_hand" | "issued" | "deposited" | "allocated" | "partly_paid" | "undo_partial" | "cleared" => {
                None
            }
            _ => back,
        })
    }

    /// The area whose documents it settles.
    fn area(&self) -> Area {
        if self.incoming() { Area::Sales } else { Area::Purchases }
    }

    /// Past its presentment period and still held or outstanding (Art. 649).
    fn stale(&self, today: Date) -> bool {
        ["in_hand", "issued", "deposited"].contains(&self.status.as_str()) && stale_on(self.cheque_date) < today
    }

    fn to_json(&self, today: Date) -> Value {
        let mut out = serde_json::to_value(&self.data).expect("cheque serialises");
        let o = out.as_object_mut().expect("object");
        o.insert("id".into(), json!(self.id));
        o.insert("direction".into(), json!(self.direction));
        o.insert("status".into(), json!(self.status));
        o.insert("cheque_date".into(), json!(self.cheque_date.to_string()));
        o.insert("book_id".into(), json!(self.book_id));
        o.insert("updated_at".into(), json!(crate::rfc3339(self.updated_at)));
        o.insert("days".into(), json!((self.cheque_date - today).whole_days()));
        o.insert("stale".into(), json!(self.stale(today)));
        if let Some(paid) = self.data.paid {
            o.insert("residual".into(), json!(self.data.amount - self.data.previous() - paid));
        }
        o.insert("printed".into(), json!(self.data.history.iter().filter(|e| e.status == "printed").count()));
        out
    }
}

const COLUMNS: &str = "id, direction, status, cheque_date, book_id, data, updated_at";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Cheque> {
    let id: Uuid = r.get("id");
    Ok(Cheque {
        id,
        direction: r.get("direction"),
        status: r.get("status"),
        cheque_date: r.get("cheque_date"),
        book_id: r.get("book_id"),
        data: open_doc(&ctx.dek, "cheques", id, &r.get::<Vec<u8>, _>("data"))?,
        updated_at: r.get("updated_at"),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Cheque>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cheques WHERE company_id = $1 ORDER BY cheque_date, created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

pub(crate) async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Cheque> {
    let r =
        sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {COLUMNS} FROM cheques WHERE id = $1 AND company_id = $2")))
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// The cheque under its row lock inside `tx`: every change of one cheque runs one at a time.
async fn lock(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Cheque> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cheques WHERE id = $1 AND company_id = $2 FOR UPDATE"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

async fn insert(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, c: &Cheque) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO cheques (id, company_id, direction, status, cheque_date, book_id, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(c.id)
    .bind(ctx.id)
    .bind(&c.direction)
    .bind(&c.status)
    .bind(c.cheque_date)
    .bind(c.book_id)
    .bind(seal_doc(&ctx.dek, "cheques", c.id, &c.data))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn update(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, c: &mut Cheque) -> AppResult<()> {
    c.updated_at = sqlx::query_scalar(
        "UPDATE cheques SET status = $3, cheque_date = $4, data = $5, updated_at = now() WHERE id = $1 AND company_id = $2 \
         RETURNING updated_at",
    )
    .bind(c.id)
    .bind(ctx.id)
    .bind(&c.status)
    .bind(c.cheque_date)
    .bind(seal_doc(&ctx.dek, "cheques", c.id, &c.data))
    .fetch_one(&mut *tx)
    .await?;
    Ok(())
}

fn event(ctx: &CompanyCtx, status: &str, date: Date, reason: Option<String>, amount: Option<Decimal>) -> Event {
    Event {
        status: status.into(),
        date: date.to_string(),
        at: rfc3339(OffsetDateTime::now_utc()),
        by: ctx.auth.name.clone(),
        reason,
        amount,
    }
}

// ---------------------------------------------------------------------------
// The documents a cheque settles
// ---------------------------------------------------------------------------

/// What a change of several documents (the register's, a bank line's match or its undo) leaves to do once it is
/// committed: the invoices whose customers' portals change, and the Stripe payment links it retired.
#[derive(Default)]
pub(crate) struct Touched {
    pub(crate) invoices: Vec<invoices::Stored>,
    pub(crate) stale_links: Vec<String>,
}

impl Touched {
    pub(crate) async fn finish(self, st: &AppState, ctx: &CompanyCtx) {
        let mut invoices = self.invoices;
        invoices::touch_portals(st, ctx, &invoices.iter_mut().collect::<Vec<_>>()).await;
        for link in self.stale_links {
            crate::payments::switch_off(st, ctx, Some(link)).await;
        }
    }
}

/// The ledger code of the role account a cheque's payments sit in until it clears.
async fn held_code(st: &AppState, ctx: &CompanyCtx, incoming: bool) -> AppResult<String> {
    let custom = ledger::settings(st, ctx).await?.accounts;
    ledger::role_code_for(&custom, if incoming { acct::PDC_RECEIVABLE } else { acct::PDC_PAYABLE })
}

/// The cheque's payments on one document since its last return: what it holds there now (their total) and their ids.
fn live<'a>(payments: impl Iterator<Item = (Uuid, Decimal, Option<Uuid>)> + 'a, cheque: Uuid) -> (Decimal, Vec<Uuid>) {
    let mine: Vec<(Uuid, Decimal)> = payments.filter(|p| p.2 == Some(cheque)).map(|p| (p.0, p.1)).collect();
    let after = mine.iter().rposition(|p| p.1 < Decimal::ZERO).map_or(0, |i| i + 1);
    let total: Decimal = mine.iter().map(|p| p.1).sum();
    (total, mine[after..].iter().filter(|p| p.1 > Decimal::ZERO).map(|p| p.0).collect())
}

/// Something done to a cheque's payments on one document.
enum Op<'a> {
    /// Records a payment of `amount` (negative: a return of what it holds there) on `date`, into the role account
    /// `code`.
    Pay { amount: Decimal, date: Date, reference: &'a str, code: &'a str },
    /// Corrects the agreed payment date on the bills the cheque holds.
    Redate,
    /// Removes only the latest unconfirmed collection when it was recorded in error.
    Withdraw,
    /// Marks what it holds there as cleared into a bank account (`None` undoes the clearing of that line).
    Clear(Option<&'a Deposit>, Option<Uuid>),
}

/// Applies `op` to one document of cheque `c` inside `tx`, checking what a payment may settle.
// shortcut: a cheque settles documents of its own currency at the document's rate (no realised exchange difference on a
// foreign-currency cheque); record the payment by hand with its rate if such cheques show up, or add a rate here.
async fn on_document(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    c: &Cheque,
    link: &Link,
    op: &Op<'_>,
    touched: &mut Touched,
) -> AppResult<()> {
    let invalid = |code: &'static str| AppError::field("links", code);
    if link.kind == "invoice" {
        let mut s = match invoices::load_in(tx, ctx, link.id).await {
            Err(AppError::Api { code: "not_found", .. }) => return Err(invalid("invalid")),
            other => other?,
        };
        if !s.issued() || s.kind != "invoice" || s.doc.input.currency != c.data.currency {
            return Err(invalid("invoice_not_payable"));
        }
        let (held, ids) =
            live(s.doc.payments.iter().filter(|p| !c.data.collected(p.id)).map(|p| (p.id, p.amount, p.cheque)), c.id);
        let mut receipt = None;
        match op {
            Op::Pay { amount, date, reference, code } => {
                // A return gives back what the cheque holds there (nothing: nothing to do).
                let amount = if *amount < Decimal::ZERO { -held } else { *amount };
                if amount.is_zero() {
                    return Ok(());
                }
                if amount > s.doc.due_by(*date) {
                    return Err(invalid("amount_exceeds_due"));
                }
                if amount > Decimal::ZERO {
                    invoices::check_receipt_date(st, ctx, &s, *date, amount).await?;
                } else if s.imported.is_some_and(|cut| *date <= cut) {
                    return Err(AppError::field("date", "before_cutover"));
                }
                let id = Uuid::now_v7();
                receipt = (amount > Decimal::ZERO).then_some(id);
                let payment = Payment {
                    id,
                    date: date.to_string(),
                    amount,
                    method: "20".into(), // UNTDID 4461: cheque
                    reference: Some(reference.to_string()),
                    account: Some(code.to_string()),
                    cheque: Some(c.id),
                    reverse_settlement: amount < Decimal::ZERO,
                    ..Default::default()
                };
                // As a cheque entered on the invoice itself (docs/COMPLIANCE.md "AML"): a returned one was received too.
                if amount > Decimal::ZERO {
                    let movement = invoices::payment_movement(&s.doc, &payment);
                    crate::aml::before_save(st, ctx, &movement).await?;
                    crate::aml::after_save(&mut *tx, ctx, &movement).await?;
                }
                s.doc.payments.push(payment);
                // A payment after a bad debt's write-off recovers it: a cheque dated before it cannot.
                if !s.doc.bad_debts().consistent {
                    return Err(AppError::field("date", "before_write_off"));
                }
            }
            Op::Redate => return Ok(()),
            Op::Withdraw => {
                s.doc.payments.retain(|p| !ids.contains(&p.id));
                for id in &ids {
                    crate::aml::forget(&mut *tx, ctx, *id).await?;
                }
                if !s.doc.bad_debts().consistent {
                    return Err(AppError::field("date", "before_write_off"));
                }
            }
            Op::Clear(to, line) => {
                for p in s.doc.payments.iter_mut().filter(|p| ids.contains(&p.id)) {
                    match to {
                        Some(d) => p.deposit = Some((*d).clone()),
                        None if p.deposit.as_ref().is_some_and(|d| Some(d.line) == *line) => p.deposit = None,
                        None => {}
                    }
                }
            }
        }
        touched.stale_links.extend(crate::payments::retire_stale_link(&mut s));
        invoices::save_in(&mut *tx, ctx, &mut [&mut s]).await?;
        invoices::queue_payments(st, tx, ctx, &s, receipt.as_slice(), false).await?;
        touched.invoices.push(s);
        return Ok(());
    }
    if link.kind != "expense" {
        return Err(invalid("invalid"));
    }
    let currency = c.data.currency.clone();
    let id = c.id;
    expenses::change_payments(st, tx, ctx, link.id, false, |b, list| {
        if b.data.currency != currency {
            return Err(invalid("bill_amount_mismatch"));
        }
        let (held, ids) = live(list.iter().filter(|p| !c.data.collected(p.id)).map(|p| (p.id, p.amount, p.cheque)), id);
        match op {
            Op::Pay { amount, date, reference, code } => {
                let amount = if *amount < Decimal::ZERO { -held } else { *amount };
                if amount.is_zero() {
                    return Ok(());
                }
                if amount > Decimal::ZERO {
                    expenses::ensure_payable(b)?;
                    if amount > b.open_balance() {
                        return Err(invalid("amount_exceeds_due"));
                    }
                }
                if b.imported.is_some_and(|cut| *date <= cut) {
                    return Err(AppError::field("date", "before_cutover"));
                }
                list.push(BillPayment {
                    id: Uuid::now_v7(),
                    date: date.to_string(),
                    amount,
                    method: "cheque".into(),
                    reference: Some(reference.to_string()),
                    account: Some(code.to_string()),
                    // Recorded by the register: changed only there (`expenses::delete_payment`).
                    by: Some(id),
                    cheque: Some(id),
                    cheque_date: Some(c.cheque_date.to_string()),
                    reverse_settlement: amount < Decimal::ZERO,
                    ..Default::default()
                });
            }
            Op::Redate => {
                for p in list.iter_mut().filter(|p| ids.contains(&p.id)) {
                    p.cheque_date = Some(c.cheque_date.to_string());
                }
            }
            Op::Withdraw => list.retain(|p| !ids.contains(&p.id)),
            Op::Clear(to, line) => {
                for p in list.iter_mut().filter(|p| ids.contains(&p.id)) {
                    match to {
                        Some(d) => p.cleared = Some((*d).clone()),
                        None if p.cleared.as_ref().is_some_and(|d| Some(d.line) == *line) => p.cleared = None,
                        None => {}
                    }
                }
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Takes the row locks of the cheque's documents in one order, as a bank line's match of several takes them.
async fn lock_documents(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, c: &Cheque) -> AppResult<()> {
    let ids = |kind: &str| c.data.links.iter().filter(|l| l.kind == kind).map(|l| l.id).collect::<Vec<_>>();
    crate::orders::lock_invoices(&mut *tx, ctx, &ids("invoice")).await?;
    expenses::lock_rows(tx, ctx, &ids("expense")).await
}

/// What the cheque holds on its documents now, in total (after returns, re-presentations and partial payments), read
/// inside `tx`.
async fn held(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, c: &Cheque) -> AppResult<(Decimal, Vec<Uuid>)> {
    lock_documents(tx, ctx, c).await?;
    let mut ids = Vec::new();
    let mut total = Decimal::ZERO;
    for l in &c.data.links {
        let (amount, mut active) = if l.kind == "invoice" {
            let s = invoices::load_in(tx, ctx, l.id).await?;
            live(s.doc.payments.iter().filter(|p| !c.data.collected(p.id)).map(|p| (p.id, p.amount, p.cheque)), c.id)
        } else {
            let e = expenses::load_locked(tx, ctx, l.id, true).await?;
            live(e.data.paid().iter().filter(|p| !c.data.collected(p.id)).map(|p| (p.id, p.amount, p.cheque)), c.id)
        };
        total += amount;
        ids.append(&mut active);
    }
    Ok((total, ids))
}

/// Records payments of `amounts` (one per link, positive: received or handed over again) or returns what the cheque
/// holds on every document (`None`), on `date`.
async fn pay_all(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    c: &Cheque,
    date: Date,
    amounts: Option<&[Decimal]>,
    touched: &mut Touched,
) -> AppResult<()> {
    if c.data.links.is_empty() {
        return Ok(());
    }
    crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?; // its payments post on that day
    let code = held_code(st, ctx, c.incoming()).await?;
    let returned = amounts.is_none();
    if !c.incoming() && !returned && c.data.batch.is_none() {
        let bills: Vec<_> = c.data.links.iter().map(|l| l.id).collect();
        expenses::lock_unbatched(tx, ctx, &bills).await?;
    }
    let reference = format!("Cheque {}{}", c.data.number, if returned { " returned" } else { "" });
    lock_documents(tx, ctx, c).await?;
    for (i, l) in c.data.links.iter().enumerate() {
        let amount = amounts.map_or(Decimal::NEGATIVE_ONE, |a| a.get(i).copied().unwrap_or_default());
        if amount.is_zero() {
            continue;
        }
        let op = Op::Pay { amount, date, reference: &reference, code: &code };
        on_document(st, tx, ctx, c, l, &op, touched).await?;
    }
    Ok(())
}

/// Marks what cheque `c` holds on its documents as cleared into `to` (or, with `None`, undoes line `line`'s clearing).
async fn clear_all(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    c: &Cheque,
    to: Option<&Deposit>,
    line: Option<Uuid>,
    touched: &mut Touched,
) -> AppResult<()> {
    lock_documents(tx, ctx, c).await?;
    for l in &c.data.links {
        on_document(st, tx, ctx, c, l, &Op::Clear(to, line), touched).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Recording cheques
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct LinkIn {
    pub kind: Option<String>,
    pub id: Uuid,
    pub amount: Option<Decimal>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct ChequeIn {
    /// `in` (received) or `out` (issued).
    pub direction: String,
    /// Written on the cheque; an issued cheque printed from a cheque book takes the book's next leaf instead.
    pub number: Option<String>,
    pub bank: Option<String>,
    pub party: Option<String>,
    pub contact_id: Option<Uuid>,
    pub amount: Decimal,
    pub currency: Option<String>,
    /// Received or handed over (default today).
    pub date: Option<String>,
    pub cheque_date: String,
    pub security: bool,
    pub memo: Option<String>,
    pub links: Vec<LinkIn>,
    /// The bank account an issued cheque is drawn on.
    pub account_id: Option<Uuid>,
    /// The cheque book an issued cheque's leaf comes from (its account's).
    pub book_id: Option<Uuid>,
    /// Crossed "A/C Payee Only" (issued cheques; default yes).
    pub payee_only: Option<bool>,
    /// Issued by this payment batch (its bills are the batch's own).
    #[serde(skip)]
    pub batch: Option<Uuid>,
    /// The user confirmed that a cheque like one still open is another one.
    pub allow_duplicate: bool,
}

fn clean(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The day a cheque is stale on, in words a member reads: six months after its date.
fn stale_on(cheque_date: Date) -> Date {
    expenses::add_months(cheque_date, STALE_MONTHS)
}

/// A security cheque is `held`: it settles nothing and is never reminded of (it is not to be deposited) until it is
/// allocated to documents (a guarantee called on) or returned.
fn first_status(incoming: bool, security: bool) -> &'static str {
    match (security, incoming) {
        (true, _) => "held",
        (false, true) => "in_hand",
        (false, false) => "issued",
    }
}

/// A new cheque checked and ready to insert (its documents are written by `record`), with what each link allocates.
async fn prepare(st: &AppState, ctx: &CompanyCtx, req: &ChequeIn) -> AppResult<(Cheque, Vec<Decimal>)> {
    let mut e = Errors::default();
    let incoming = match req.direction.as_str() {
        "in" => true,
        "out" => false,
        _ => {
            e.add("direction", "invalid");
            return Err(e.finish().expect_err("an error was added"));
        }
    };
    ctx.need(if incoming { Area::Sales } else { Area::Purchases }, true)?;
    let today = invoices::today();
    let date = req.date.clone().unwrap_or_else(|| today.to_string());
    let day = v::parse_date(&date);
    if day.is_none() {
        e.add("date", "invalid_date");
    }
    let cheque_date = v::parse_date(&req.cheque_date);
    match (cheque_date, day) {
        (None, _) => e.add("cheque_date", if req.cheque_date.is_empty() { "required" } else { "invalid_date" }),
        // The drawee can still pay after the six-month period (Art. 651(1)).
        (Some(c), Some(d)) if (c - d).whole_days() > 3 * 366 => e.add("cheque_date", "out_of_range"),
        _ => {}
    }
    let number = clean(&req.number);
    if req.book_id.is_none() || incoming {
        e.text("number", number.as_deref().unwrap_or(""), 1, 30);
    }
    let bank = clean(&req.bank);
    e.opt_text("bank", &bank, 100);
    let memo = clean(&req.memo);
    e.opt_text("memo", &memo, 500);
    e.decimal("amount", req.amount, Decimal::new(1, 2), Decimal::from(1_000_000_000_000u64), 2);
    let mut currency = req.currency.clone().unwrap_or_else(|| "AED".into()).to_ascii_uppercase();
    if !v::is_currency(&currency) {
        e.add("currency", "invalid");
    }
    if req.links.len() > MAX_LINKS || (req.security && !req.links.is_empty()) {
        e.add("links", "invalid");
    }
    // The party: the customer or supplier named, else what the cheque says.
    let mut party = clean(&req.party);
    match req.contact_id {
        Some(id) if incoming => match crate::customers::load(&st.db, ctx, id).await {
            Ok(c) => party = party.or(Some(c.data.legal_name().to_string())),
            Err(_) => e.add("contact_id", "invalid"),
        },
        Some(id) => match crate::suppliers::load(st, ctx, id).await {
            Ok(p) => party = party.or(Some(p.data.name.clone())),
            Err(_) => e.add("contact_id", "invalid"),
        },
        None => {}
    }
    e.text("party", party.as_deref().unwrap_or(""), 1, 200);
    // An issued cheque is drawn on one of our bank accounts, in its currency.
    let (mut account_bank, mut book) = (None, None);
    if !incoming {
        match req.account_id {
            None => e.add("account_id", "required"),
            Some(a) => match crate::bank::payer(st, ctx, a).await {
                Ok(p) if req.currency.is_none() || p.currency == currency => {
                    currency = p.currency;
                    account_bank = p.bank.or(Some(p.name));
                }
                _ => e.add("account_id", "invalid"),
            },
        }
        if let Some(b) = req.book_id {
            match load_book(st, ctx, b).await {
                Ok(bk) if Some(bk.account_id) == req.account_id => book = Some(bk),
                _ => e.add("book_id", "invalid"),
            }
        }
    }
    // Allocations: invoices of a received cheque, bills of an issued one, in its currency, adding up to its amount.
    let kind = if incoming { "invoice" } else { "expense" };
    let mut links = Vec::new();
    let mut amounts = Vec::new();
    let mut left = req.amount;
    // A security cheque settles nothing (refused above).
    for (i, l) in req.links.iter().enumerate().filter(|_| !req.security) {
        let f = format!("links.{i}");
        if l.kind.as_deref().is_some_and(|k| k != kind) || links.iter().any(|x: &Link| x.id == l.id) {
            e.add(f, "invalid");
            continue;
        }
        // `later`: what it asks for on the cheque's own date, its released retention included. A received cheque posts on
        // the day it is received, before a later release leaves 1105, so it settles only what is due by then.
        let (label, open, later, contact) = if incoming {
            match invoices::load(st, ctx, l.id).await {
                Ok(s) if s.issued() && s.kind == "invoice" && s.doc.input.currency == currency => {
                    let due = |day: Option<Date>| s.doc.due_by(day.unwrap_or(Date::MIN));
                    (s.number.clone().unwrap_or_default(), due(day), due(cheque_date), s.doc.input.customer_id)
                }
                _ => {
                    e.add(f, "invoice_not_payable");
                    continue;
                }
            }
        } else {
            match expenses::load_one(st, ctx, l.id).await {
                Ok(b) if b.is_bill() && b.data.currency == currency && expenses::ensure_payable(&b).is_ok() => {
                    let label = b.data.document_number.clone().unwrap_or_else(|| b.data.date.clone());
                    let open = b.open_balance();
                    (format!("{} · {label}", b.data.supplier_name), open, open, b.data.supplier_id)
                }
                _ => {
                    e.add(f, "bill_not_payable");
                    continue;
                }
            }
        };
        if req.contact_id.is_some() && contact.is_some() && contact != req.contact_id {
            e.add(format!("links.{i}"), "other_party");
            continue;
        }
        let amount = round2(l.amount.unwrap_or(left.min(open)));
        if amount <= Decimal::ZERO || amount > open {
            let released_later = later > open && l.amount.unwrap_or(left) <= later;
            e.add(format!("links.{i}.amount"), if released_later { "released_later" } else { "amount_exceeds_due" });
            continue;
        }
        left -= amount;
        amounts.push(amount);
        links.push(Link { kind: kind.into(), id: l.id, amount, label });
    }
    if !links.is_empty() && !left.is_zero() {
        e.add("links", "allocations_must_equal_amount");
    }
    e.finish()?;
    let date = day.expect("validated");
    if !links.is_empty() {
        crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
    }
    let data = ChequeData {
        number: number.unwrap_or_default(),
        bank: bank.or(account_bank).unwrap_or_default(),
        party: party.unwrap_or_default(),
        contact_id: req.contact_id,
        amount: req.amount,
        currency,
        date: date.to_string(),
        security: req.security,
        memo,
        links,
        account_id: if incoming { None } else { req.account_id },
        payee_only: !incoming && req.payee_only.unwrap_or(true),
        batch: req.batch,
        history: vec![event(ctx, first_status(incoming, req.security), date, None, Some(req.amount))],
        ..Default::default()
    };
    let c = Cheque {
        id: Uuid::now_v7(),
        direction: req.direction.clone(),
        status: first_status(incoming, req.security).into(),
        cheque_date: cheque_date.expect("validated"),
        book_id: book.map(|b| b.id),
        data,
        updated_at: OffsetDateTime::now_utc(),
    };
    Ok((c, amounts))
}

/// Taking a cheque of a customer on hold (`sanctions::hold_customer`), settling its invoices with it or presenting it to the
/// bank is refused: `contact` is the customer named, `links` its documents. What the bank paid of one is recorded.
async fn ask_hold(st: &AppState, ctx: &CompanyCtx, contact: Option<Uuid>, links: &[Uuid]) -> AppResult<()> {
    let mut customers: Vec<Uuid> = contact.into_iter().collect();
    for id in links {
        match invoices::load(st, ctx, *id).await {
            Ok(s) => customers.extend(s.doc.input.customer_id),
            Err(AppError::Api { code: "not_found", .. }) => {} // `prepare` says which one
            Err(e) => return Err(e),
        }
    }
    customers.sort();
    customers.dedup();
    for c in customers {
        crate::sanctions::hold_customer(st, ctx, c).await?;
    }
    Ok(())
}

/// The documents a request names.
fn named(links: &[LinkIn]) -> Vec<Uuid> {
    links.iter().map(|l| l.id).collect()
}

/// Inserts a prepared cheque inside `tx`: its leaf from its cheque book, and its payments on the documents it settles.
async fn record(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    c: &mut Cheque,
    amounts: &[Decimal],
    touched: &mut Touched,
) -> AppResult<()> {
    if let Some(b) = c.book_id {
        let account = c.data.account_id.ok_or_else(|| AppError::field("account_id", "required"))?;
        crate::bank::payer_locked(tx, ctx, account).await?;
        c.data.number = next_leaf(tx, ctx, b).await?;
    }
    insert(tx, ctx, c).await?;
    let date = v::parse_date(&c.data.date).expect("validated");
    pay_all(st, tx, ctx, c, date, Some(amounts), touched).await
}

/// `409 duplicate` when a cheque typed again is still open: the same number, bank (or our account), party, currency and
/// amount. One paper is expected money, and settles its documents, once.
async fn refuse_repeated(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, new: &[&Cheque]) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("cheque_identity:{}", ctx.id))
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM cheques WHERE company_id = $1 \
         AND status IN ('held', 'in_hand', 'issued', 'deposited', 'bounced', 'partly_paid')"
    )))
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    let open = rows.iter().map(|r| decode(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    let text = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let same = |a: &Cheque, b: &Cheque| {
        let (x, y) = (&a.data, &b.data);
        let party = x.contact_id.is_some() && x.contact_id == y.contact_id || text(&x.party, &y.party);
        // Taken from a cheque book, a leaf has no number yet (`record`) and is never one used before.
        !x.number.is_empty()
            && (&a.direction, x.amount, &x.currency) == (&b.direction, y.amount, &y.currency)
            && (a.incoming() || x.account_id == y.account_id)
            && text(&x.number, &y.number)
            && text(&x.bank, &y.bank)
            && party
    };
    if new.iter().any(|n| open.iter().any(|c| same(n, c))) {
        return Err(AppError::conflict(
            "duplicate",
            "A cheque with this number, bank, party and amount is already open",
        ));
    }
    Ok(())
}

pub async fn create_cheque(st: &AppState, ctx: &CompanyCtx, req: ChequeIn) -> AppResult<Cheque> {
    ctx.require(Role::Accountant)?;
    let (mut c, amounts) = prepare(st, ctx, &req).await?;
    if c.incoming() {
        ask_hold(st, ctx, req.contact_id, &named(&req.links)).await?;
    }
    let mut touched = Touched::default();
    let mut tx = ctx.begin(&st.db).await?;
    if !req.allow_duplicate {
        refuse_repeated(&mut tx, ctx, &[&c]).await?;
    }
    record(st, &mut tx, ctx, &mut c, &amounts, &mut touched).await?;
    ctx.audit_tx(&mut tx, "cheque.recorded", json!({ "cheque_id": c.id, "direction": c.direction })).await?;
    tx.commit().await?;
    touched.finish(st, ctx).await;
    Ok(c)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ChequeIn>) -> AppResult<Response> {
    let c = create_cheque(&st, &ctx, req).await?;
    Ok((StatusCode::CREATED, Json(c.to_json(invoices::today()))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ScheduleIn {
    #[serde(flatten)]
    cheque: ChequeIn,
    /// How many cheques, their first date and the months between them (rent, instalments).
    count: u32,
    every_months: u32,
}

/// A schedule of cheques (rent, instalments): `count` cheques of `amount` each, numbered on from `number` (or from
/// the cheque book), dated every `every_months` from `cheque_date`. Allocated to one document, they share it in
/// order (each settles its own amount); all or none are recorded.
async fn schedule(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ScheduleIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    if !(2..=MAX_SCHEDULE).contains(&req.count) {
        e.add("count", "out_of_range");
    }
    if !(1..=12).contains(&req.every_months) {
        e.add("every_months", "out_of_range");
    }
    if req.cheque.links.len() > 1 {
        e.add("links", "invalid");
    }
    let first = v::parse_date(&req.cheque.cheque_date);
    let number = clean(&req.cheque.number);
    // The numbers keep their width: 000101, 000102…
    let start: Option<u64> = number.as_deref().and_then(|n| n.parse().ok());
    if req.cheque.book_id.is_none() && start.is_none() {
        e.add("number", "invalid");
    }
    e.finish()?;
    let first = first.ok_or_else(|| AppError::field("cheque_date", "invalid_date"))?;
    let width = number.as_deref().map_or(0, str::len);
    let mut prepared = Vec::new();
    for k in 0..req.count {
        let mut one = req.cheque.clone();
        one.cheque_date = expenses::add_months(first, (k * req.every_months) as i32).to_string();
        one.number = start.map(|s| format!("{:0width$}", s + u64::from(k)));
        // One document shared by the schedule: each cheque settles its own amount of it, in date order.
        if let Some(l) = one.links.first_mut() {
            l.amount = Some(req.cheque.amount);
        }
        prepared.push(prepare(&st, &ctx, &one).await.map_err(|err| match err {
            AppError::Validation(mut f) => {
                f.iter_mut().for_each(|x| x.0 = format!("cheques.{k}.{}", x.0));
                AppError::Validation(f)
            }
            other => other,
        })?);
    }
    if req.cheque.direction == "in" {
        ask_hold(&st, &ctx, req.cheque.contact_id, &named(&req.cheque.links)).await?;
    }
    // Together they may not settle more than the document asks.
    if let Some(l) = req.cheque.links.first() {
        let open = if req.cheque.direction == "in" {
            let received = v::parse_date(&prepared[0].0.data.date).unwrap_or(Date::MIN);
            invoices::load(&st, &ctx, l.id).await?.doc.due_by(received)
        } else {
            expenses::load_one(&st, &ctx, l.id).await?.open_balance()
        };
        if req.cheque.amount * Decimal::from(req.count) > open {
            return Err(AppError::field("links.0.amount", "amount_exceeds_due"));
        }
    }
    let mut touched = Touched::default();
    let mut tx = ctx.begin(&st.db).await?;
    if !req.cheque.allow_duplicate {
        refuse_repeated(&mut tx, &ctx, &prepared.iter().map(|(c, _)| c).collect::<Vec<_>>()).await?;
    }
    for (c, amounts) in &mut prepared {
        record(&st, &mut tx, &ctx, c, amounts, &mut touched).await?;
    }
    ctx.audit_tx(&mut tx, "cheque.scheduled", json!({ "cheques": prepared.len(), "direction": req.cheque.direction }))
        .await?;
    tx.commit().await?;
    touched.finish(&st, &ctx).await;
    let today = invoices::today();
    Ok((StatusCode::CREATED, Json(json!(prepared.iter().map(|(c, _)| c.to_json(today)).collect::<Vec<_>>())))
        .into_response())
}

// ---------------------------------------------------------------------------
// Its life
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct ActIn {
    date: Option<String>,
    /// The bank account it was deposited to or cleared into (received cheques).
    account_id: Option<Uuid>,
    /// The bank's reason for a bounce; why it was returned or cancelled.
    reason: Option<String>,
    /// What the drawee paid of it (partly paid).
    amount: Option<Decimal>,
    /// Allocating a cheque recorded without documents.
    links: Vec<LinkIn>,
    /// `updated_at` of the cheque the page showed.
    updated_at: Option<String>,
}

/// Statuses each action takes a cheque from, by direction.
fn allowed_from(action: &str, incoming: bool) -> &'static [&'static str] {
    match (action, incoming) {
        ("deposit", true) => &["in_hand", "bounced"],
        ("clear", true) => &["in_hand", "deposited", "partly_paid"],
        ("clear", false) => &["issued", "partly_paid"],
        ("bounce", true) => &["in_hand", "deposited"],
        ("bounce", false) => &["issued"],
        ("undo_partial", _) => &["partly_paid"],
        ("partial", true) => &["in_hand", "deposited"],
        ("partial", false) => &["issued"],
        ("return", true) => &["held", "in_hand", "deposited", "bounced"],
        ("return", false) => &["held", "issued", "bounced"],
        ("cancel", false) => &["held", "issued"],
        ("replace", _) => &["bounced", "returned", "cancelled"],
        ("allocate", true) => &["held", "in_hand", "deposited"],
        ("allocate", false) => &["held", "issued"],
        _ => &[],
    }
}

fn wrong_status(status: &str) -> AppError {
    AppError::conflict("cheque_status", format!("Not possible for a cheque that is {}", status.replace('_', " ")))
}

async fn act(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, action)): Path<(Uuid, Uuid, String)>,
    Input(req): Input<ActIn>,
) -> AppResult<Json<Value>> {
    let c = change(&st, &ctx, id, &action, req).await?;
    Ok(Json(c.to_json(invoices::today())))
}

/// One step of a cheque's life (`deposit`, `clear`, `bounce`, `partial`, `return`, `cancel`, `allocate`), in one
/// transaction with the documents it changes.
async fn change(st: &AppState, ctx: &CompanyCtx, id: Uuid, action: &str, req: ActIn) -> AppResult<Cheque> {
    ctx.require(Role::Accountant)?;
    let peek = load(st, ctx, id).await?;
    ctx.need(peek.area(), true)?;
    let from = allowed_from(action, peek.incoming());
    if from.is_empty() || action == "replace" {
        return Err(AppError::not_found());
    }
    let mut e = Errors::default();
    let date = match req.date.as_deref() {
        None => Some(invoices::today()),
        Some(d) => v::parse_date(d),
    };
    if date.is_none() {
        e.add("date", "invalid_date");
    }
    let reason = clean(&req.reason);
    e.opt_text("reason", &reason, 200);
    e.finish()?;
    let date = date.expect("validated");
    if peek.incoming() && ["deposit", "allocate"].contains(&action) {
        let links: Vec<Uuid> = peek.data.links.iter().map(|l| l.id).chain(named(&req.links)).collect();
        ask_hold(st, ctx, peek.data.contact_id, &links).await?;
    }
    let mut touched = Touched::default();
    let mut tx = ctx.begin(&st.db).await?;
    let mut c = lock(&mut tx, ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, c.updated_at)?;
    // Marked cleared by hand, no bank line shows it: the bank may still return it (the bounce takes the marking back).
    let by_hand =
        action == "bounce" && c.status == "cleared" && c.data.cleared.as_ref().is_some_and(|x| x.line.is_none());
    let more = action == "partial" && c.status == "cleared" && c.data.paid.is_some() && c.data.cleared.is_some();
    let withdraw = !c.data.prior.is_empty() && ((action == "undo_partial" && c.status == "partly_paid") || by_hand);
    if (action == "undo_partial" && !withdraw) || (!from.contains(&c.status.as_str()) && !by_hand && !more) {
        return Err(wrong_status(&c.status));
    }
    // Nothing happens to a cheque before it was received or handed over; it is presented, paid, bounced or partly
    // paid on or after its date (Art. 648).
    let received = v::parse_date(&c.data.date).unwrap_or(Date::MIN);
    let presented = ["deposit", "clear", "bounce", "partial"].contains(&action);
    if date < received || (presented && date < c.cheque_date) {
        return Err(AppError::field("date", if presented { "before_cheque_date" } else { "before_received" }));
    }
    let unallocated = c.data.links.is_empty();
    if !unallocated && date < c.held_from() {
        return Err(AppError::field("date", "before_allocation"));
    }
    if unallocated && ["clear", "partial"].contains(&action) {
        return Err(AppError::conflict(
            "cheque_unallocated",
            "Allocate the cheque to the documents it pays first: money received or paid without a document would have no VAT treatment",
        ));
    }
    let mut status = match action {
        "deposit" => "deposited",
        "clear" => "cleared",
        "bounce" => "bounced",
        "partial" => "partly_paid",
        "return" => "returned",
        "cancel" => "cancelled",
        _ => c.status.as_str(),
    }
    .to_string();
    let mut amount = None;
    match action {
        "deposit" => {
            let a = req.account_id.ok_or_else(|| AppError::field("account_id", "required"))?;
            let p = crate::bank::payer(st, ctx, a).await?;
            if p.currency != c.data.currency {
                return Err(AppError::field("account_id", "invalid"));
            }
            // Presented again after a bounce: it settles its documents again from today.
            if c.status == "bounced" {
                let amounts: Vec<Decimal> = c.data.links.iter().map(|l| l.amount).collect();
                pay_all(st, &mut tx, ctx, &c, date, Some(&amounts), &mut touched).await?;
                c.data.paid = None;
            }
            (c.data.account_id, c.data.deposited_on) = (Some(a), Some(date.to_string()));
        }
        "clear" => {
            let a = req.account_id.or(c.data.account_id).ok_or_else(|| AppError::field("account_id", "required"))?;
            if !c.incoming() && c.data.account_id != Some(a) {
                return Err(AppError::field("account_id", "wrong_account"));
            }
            let p = crate::bank::payer(st, ctx, a).await?;
            if p.currency != c.data.currency {
                return Err(AppError::field("account_id", "invalid"));
            }
            crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
            let (held, _) = held(&mut tx, ctx, &c).await?;
            let to = Deposit { line: Uuid::nil(), account: p.code.clone(), date: date.to_string() };
            clear_all(st, &mut tx, ctx, &c, Some(&to), None, &mut touched).await?;
            c.data.account_id = Some(a);
            c.data.cleared =
                Some(Clearing { date: date.to_string(), account: p.code, line: None, amount: held, by_hand: None });
            amount = Some(held);
        }
        "bounce" | "return" | "cancel" | "undo_partial" => {
            if by_hand {
                // Its clearing entry leaves the day it was marked on.
                let day = c.data.cleared.take().and_then(|x| v::parse_date(&x.date));
                crate::filings::ensure_books_open(&st.db, ctx.id, day).await?;
                clear_all(st, &mut tx, ctx, &c, None, Some(Uuid::nil()), &mut touched).await?;
            }
            if withdraw {
                // Undo only the latest, unmatched collection, never a closed receipt.
                crate::filings::ensure_books_open(&st.db, ctx.id, [c.held_from()]).await?;
                for l in &c.data.links {
                    on_document(st, &mut tx, ctx, &c, l, &Op::Withdraw, &mut touched).await?;
                }
                let last = c.data.prior.pop().expect("prior collection");
                c.data.account_id = last.account_id;
                c.data.paid = Some(last.clearing.amount);
                c.data.cleared = Some(last.clearing);
                status = "cleared".into();
            } else {
                pay_all(st, &mut tx, ctx, &c, date, None, &mut touched).await?;
                c.data.paid = None; // a part marked cleared by hand went back too
            }
        }
        "partial" => {
            let paid = round2(req.amount.unwrap_or_default());
            let (held, payments) = held(&mut tx, ctx, &c).await?;
            if more {
                let clearing = c.data.cleared.take().expect("cleared");
                if v::parse_date(&clearing.date).is_some_and(|d| d > date) {
                    return Err(AppError::field("date", "before_allocation"));
                }
                c.data.prior.push(Collection { clearing, payments, account_id: c.data.account_id });
            }
            let mut skip = c.data.previous();
            if paid <= Decimal::ZERO || (!more && paid >= held) || paid > c.data.amount - skip {
                return Err(AppError::field("amount", "out_of_range"));
            }
            if !more {
                // Return the unpaid balance once. Subsequent collections only settle the residual face.
                pay_all(st, &mut tx, ctx, &c, date, None, &mut touched).await?;
            }
            let mut rest = paid;
            let amounts: Vec<Decimal> = c
                .data
                .links
                .iter()
                .map(|l| {
                    let used = skip.min(l.amount);
                    skip -= used;
                    let x = (l.amount - used).min(rest);
                    rest -= x;
                    x
                })
                .collect();
            pay_all(st, &mut tx, ctx, &c, date, Some(&amounts), &mut touched).await?;
            c.data.paid = Some(paid);
            amount = Some(paid);
        }
        "allocate" => {
            if !unallocated {
                return Err(AppError::conflict("cheque_allocated", "This cheque is already allocated"));
            }
            let probe = ChequeIn {
                direction: c.direction.clone(),
                number: Some(c.data.number.clone()),
                party: Some(c.data.party.clone()),
                contact_id: c.data.contact_id,
                amount: c.data.amount,
                currency: Some(c.data.currency.clone()),
                date: Some(date.to_string()),
                cheque_date: c.cheque_date.to_string(),
                links: req.links,
                account_id: c.data.account_id,
                ..Default::default()
            };
            let (checked, amounts) = prepare(st, ctx, &probe).await?;
            if checked.data.links.is_empty() {
                return Err(AppError::field("links", "required"));
            }
            c.data.links = checked.data.links;
            pay_all(st, &mut tx, ctx, &c, date, Some(&amounts), &mut touched).await?;
            // A guarantee called on settles its documents like any cheque from now on.
            status = match c.status.as_str() {
                "held" => first_status(c.incoming(), false).to_string(),
                other => other.to_string(),
            };
            c.data.security = false;
        }
        _ => return Err(AppError::not_found()),
    }
    c.data.history.push(event(
        ctx,
        if withdraw {
            "undo_partial"
        } else if action == "allocate" {
            "allocated"
        } else {
            &status
        },
        date,
        reason,
        amount,
    ));
    c.status = status;
    update(&mut tx, ctx, &mut c).await?;
    ctx.audit_tx(&mut tx, &format!("cheque.{action}"), json!({ "cheque_id": c.id })).await?;
    tx.commit().await?;
    touched.finish(st, ctx).await;
    if !c.incoming()
        && matches!(action, "bounce" | "cancel" | "return" | "partial" | "undo_partial")
        && let Some(supplier) = c.data.contact_id
    {
        crate::supplier_portal::touch(st, ctx, supplier).await;
    }
    if action == "bounce" && !withdraw {
        let data = json!({ "id": c.id, "direction": c.direction, "status": c.status });
        crate::webhooks::emit(st, ctx.id, "cheque.bounced", data).await;
        crate::rules::emit(st, ctx.id, "cheque", c.id, "bounced", &[], &[]).await;
    }
    Ok(c)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditIn {
    number: Option<String>,
    bank: Option<String>,
    party: Option<String>,
    memo: Option<String>,
    cheque_date: Option<String>,
    updated_at: Option<String>,
}

/// A date correction on an issued cheque can move the input tax on its bills. A printed leaf
/// keeps its number and a deposited cheque cannot be dated after its deposit.
async fn edit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EditIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut c = lock(&mut tx, &ctx, id).await?;
    ctx.need(c.area(), true)?;
    v::check_seen(v::version(&req.updated_at)?, c.updated_at)?;
    if !["held", "in_hand", "deposited", "issued"].contains(&c.status.as_str()) {
        return Err(wrong_status(&c.status));
    }
    let mut e = Errors::default();
    if let Some(n) = clean(&req.number).filter(|n| *n != c.data.number) {
        e.text("number", &n, 1, 30);
        if c.book_id.is_some() {
            e.add("number", "printed_leaf");
        }
        c.data.number = n;
    }
    if let Some(b) = clean(&req.bank) {
        e.text("bank", &b, 1, 100);
        c.data.bank = b;
    }
    if let Some(p) = clean(&req.party) {
        e.text("party", &p, 1, 200);
        c.data.party = p;
    }
    if req.memo.is_some() {
        c.data.memo = clean(&req.memo);
        e.opt_text("memo", &c.data.memo, 500);
    }
    let original = c.cheque_date;
    if let Some(d) = req.cheque_date.as_deref() {
        match v::parse_date(d) {
            None => e.add("cheque_date", "invalid_date"),
            Some(d) if c.data.deposited_on.as_deref().and_then(v::parse_date).is_some_and(|x| x < d) => {
                e.add("cheque_date", "after_deposit")
            }
            Some(d) => c.cheque_date = d,
        }
    }
    e.finish()?;
    if !c.incoming() && original != c.cheque_date {
        lock_documents(&mut tx, &ctx, &c).await?;
        let mut touched = Touched::default();
        for l in &c.data.links {
            on_document(&st, &mut tx, &ctx, &c, l, &Op::Redate, &mut touched).await?;
        }
    }
    c.data.history.push(event(&ctx, "edited", invoices::today(), None, None));
    update(&mut tx, &ctx, &mut c).await?;
    ctx.audit_tx(&mut tx, "cheque.edited", json!({ "cheque_id": c.id })).await?;
    tx.commit().await?;
    Ok(Json(c.to_json(invoices::today())))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReplaceIn {
    number: Option<String>,
    bank: Option<String>,
    cheque_date: String,
    date: Option<String>,
    book_id: Option<Uuid>,
    /// The user confirmed that a cheque like one still open is another one.
    allow_duplicate: bool,
    /// `updated_at` of the cheque the page showed.
    updated_at: Option<String>,
}

/// A new cheque in place of one that bounced, was returned or cancelled: the same party, amount and documents,
/// linked both ways; the old one keeps its history. Received or handed over once the old one came back, else both
/// would settle the documents in between.
async fn replace(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ReplaceIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let old = load(&st, &ctx, id).await?;
    if !allowed_from("replace", old.incoming()).contains(&old.status.as_str()) {
        return Err(wrong_status(&old.status));
    }
    let probe = ChequeIn {
        direction: old.direction.clone(),
        number: req.number,
        bank: req.bank.or(Some(old.data.bank.clone())),
        party: Some(old.data.party.clone()),
        contact_id: old.data.contact_id,
        amount: old.data.amount,
        currency: Some(old.data.currency.clone()),
        date: req.date,
        cheque_date: req.cheque_date,
        security: old.data.security,
        memo: old.data.memo.clone(),
        links: old
            .data
            .links
            .iter()
            .map(|l| LinkIn { kind: Some(l.kind.clone()), id: l.id, amount: Some(l.amount) })
            .collect(),
        account_id: old.data.account_id,
        book_id: req.book_id,
        payee_only: Some(old.data.payee_only),
        ..Default::default()
    };
    let (mut c, amounts) = prepare(&st, &ctx, &probe).await?;
    if c.incoming() {
        ask_hold(&st, &ctx, probe.contact_id, &named(&probe.links)).await?;
    }
    c.data.replaces = Some(old.id);
    let mut touched = Touched::default();
    let mut tx = ctx.begin(&st.db).await?;
    let mut old = lock(&mut tx, &ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, old.updated_at)?;
    if !allowed_from("replace", old.incoming()).contains(&old.status.as_str()) {
        return Err(wrong_status(&old.status));
    }
    let day = v::parse_date(&c.data.date).unwrap_or_else(invoices::today);
    if old.back_on().is_some_and(|back| day < back) {
        return Err(AppError::field("date", "before_bounce"));
    }
    old.data.replaced_by = Some(c.id);
    old.data.history.push(event(&ctx, "replaced", day, None, None));
    old.status = "replaced".into();
    update(&mut tx, &ctx, &mut old).await?;
    // The old one no longer counts: another cheque still open is the paper that settles once.
    if !req.allow_duplicate {
        refuse_repeated(&mut tx, &ctx, &[&c]).await?;
    }
    record(&st, &mut tx, &ctx, &mut c, &amounts, &mut touched).await?;
    ctx.audit_tx(&mut tx, "cheque.replaced", json!({ "cheque_id": old.id, "replacement_id": c.id })).await?;
    tx.commit().await?;
    touched.finish(&st, &ctx).await;
    Ok((StatusCode::CREATED, Json(c.to_json(invoices::today()))).into_response())
}

// ---------------------------------------------------------------------------
// Bank reconciliation (bank.rs)
// ---------------------------------------------------------------------------

/// A cheque a bank line can be: received ones deposited or in hand, issued ones outstanding, not before their date.
pub struct Open {
    pub id: Uuid,
    pub incoming: bool,
    pub number: String,
    pub party: String,
    pub contact_id: Option<Uuid>,
    /// Holds no document yet (`open_for_forecast` only).
    pub unallocated: bool,
    pub currency: String,
    /// What the line must show: what it holds on its documents.
    pub amount: Decimal,
    pub cheque_date: Date,
    pub held_from: Date,
    pub account_id: Option<Uuid>,
    /// Marked cleared by hand: a line may take that over.
    pub by_hand: bool,
}

pub async fn open_for_bank(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Open>> {
    open_cheques(st, ctx, false).await
}

pub(crate) async fn open_for_forecast(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Open>> {
    open_cheques(st, ctx, true).await
}

async fn open_cheques(st: &AppState, ctx: &CompanyCtx, forecast: bool) -> AppResult<Vec<Open>> {
    let mut out = Vec::new();
    for c in load_all(st, ctx).await? {
        let by_hand = c.status == "cleared" && c.data.cleared.as_ref().is_some_and(|x| x.line.is_none());
        let waiting = ["in_hand", "deposited", "partly_paid", "issued"].contains(&c.status.as_str());
        if (!waiting && !by_hand) || (!forecast && c.data.links.is_empty()) || c.data.security {
            continue;
        }
        let amount = match &c.data.cleared {
            Some(x) if by_hand => x.amount,
            _ => c.data.paid.unwrap_or(c.data.amount),
        };
        out.push(Open {
            id: c.id,
            incoming: c.incoming(),
            number: c.data.number.clone(),
            party: c.data.party.clone(),
            contact_id: c.data.contact_id,
            unallocated: c.data.links.is_empty(),
            currency: c.data.currency.clone(),
            amount,
            cheque_date: c.cheque_date,
            held_from: c.held_from(),
            account_id: c.data.account_id,
            by_hand,
        });
    }
    Ok(out)
}

/// A bank line (`line`, on the account with ledger code `code`, dated `date`, `amount` signed: money in positive) is
/// cheque `id` paid: inside the caller's transaction, which also saves the line. Refused before the cheque's date,
/// for another amount or direction, or once cleared by another line. Returns its label for the line's link.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn clear_by_line(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    line: Uuid,
    (account_id, code, currency): (Uuid, &str, &str),
    date: Date,
    amount: Decimal,
) -> AppResult<(String, Touched)> {
    let invalid = |code: &'static str| AppError::field("links", code);
    let mut c = match lock(tx, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(invalid("invalid")),
        other => other?,
    };
    ctx.need(c.area(), true)?;
    let by_hand = c.status == "cleared" && c.data.cleared.as_ref().is_some_and(|x| x.line.is_none());
    if !(by_hand || allowed_from("clear", c.incoming()).contains(&c.status.as_str())) || c.data.links.is_empty() {
        return Err(AppError::conflict("already_reconciled", "This cheque is not waiting for the bank"));
    }
    if !c.incoming() && c.data.account_id != Some(account_id) {
        return Err(invalid("wrong_account"));
    }
    if c.data.currency != currency || (amount > Decimal::ZERO) != c.incoming() {
        return Err(invalid("payment_not_matchable"));
    }
    if date < c.cheque_date {
        return Err(invalid("before_cheque_date"));
    }
    if date < c.held_from() {
        return Err(invalid("before_allocation"));
    }
    let (held, _) = held(tx, ctx, &c).await?;
    if held != amount.abs() {
        return Err(invalid("allocations_must_equal_amount"));
    }
    // Taking over a marking by hand moves its entry off that day.
    if let Some(d) = c.data.cleared.as_ref().filter(|x| x.line.is_none()).and_then(|x| v::parse_date(&x.date)) {
        crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?;
    }
    let mut touched = Touched::default();
    let to = Deposit { line, account: code.into(), date: date.to_string() };
    clear_all(st, tx, ctx, &c, Some(&to), None, &mut touched).await?;
    let manual = c.data.cleared.take().filter(|x| x.line.is_none()).map(Box::new);
    c.data.cleared = Some(Clearing {
        date: date.to_string(),
        account: code.into(),
        line: Some(line),
        amount: held,
        by_hand: manual,
    });
    c.data.account_id = Some(account_id);
    c.data.history.push(event(ctx, "cleared", date, None, Some(held)));
    c.status = "cleared".into();
    update(tx, ctx, &mut c).await?;
    // The invoices' portals change once the caller commits.
    Ok((format!("Cheque {} · {}", c.data.number, c.data.party), touched))
}

/// Undoes line `line`'s clearing of cheque `id` in the transaction of the line's reset: back to what it was, a marking
/// by hand included.
pub(crate) async fn unclear(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    line: Uuid,
    touched: &mut Touched,
) -> AppResult<()> {
    let mut c = match lock(&mut *tx, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Ok(()),
        other => other?,
    };
    // The undo writes the cheque's invoices or bills: their area, as the match needed (`clear_by_line`).
    ctx.need(c.area(), true)?;
    if c.data.prior.iter().any(|p| p.clearing.line == Some(line)) {
        return Err(AppError::conflict("cheque_status", "Undo later cheque collections first"));
    }
    let Some(cl) = c.data.cleared.clone().filter(|x| x.line == Some(line)) else { return Ok(()) };
    clear_all(st, &mut *tx, ctx, &c, None, Some(line), touched).await?;
    match cl.by_hand {
        Some(h) => {
            // Its entry comes back on its own day.
            if let Some(d) = v::parse_date(&h.date) {
                crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?;
            }
            let to = Deposit { line: Uuid::nil(), account: h.account.clone(), date: h.date.clone() };
            clear_all(st, &mut *tx, ctx, &c, Some(&to), None, touched).await?;
            c.data.cleared = Some(*h);
        }
        None => {
            c.data.cleared = None;
            c.status = match (c.incoming(), c.data.paid.is_some(), c.data.deposited_on.is_some()) {
                (_, true, _) => "partly_paid",
                (true, _, true) => "deposited",
                (true, _, false) => "in_hand",
                (false, ..) => "issued",
            }
            .into();
        }
    }
    let today = invoices::today();
    c.data.history.push(event(ctx, "bank_match_undone", today, None, None));
    update(tx, ctx, &mut c).await
}

// ---------------------------------------------------------------------------
// The register and its report
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListQuery {
    direction: Option<String>,
    status: Option<String>,
}

/// The cheques this member's areas show: received ones with sales, issued ones with purchases.
async fn visible(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Cheque>> {
    let (sales, purchases) = (ctx.reaches(Area::Sales, false), ctx.reaches(Area::Purchases, false));
    Ok(load_all(st, ctx).await?.into_iter().filter(|c| if c.incoming() { sales } else { purchases }).collect())
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Value>> {
    let today = invoices::today();
    let all = visible(&st, &ctx).await?;
    let shown: Vec<Value> = all
        .iter()
        .filter(|c| q.direction.as_deref().is_none_or(|d| c.direction == d))
        .filter(|c| q.status.as_deref().is_none_or(|s| c.status == s))
        .map(|c| c.to_json(today))
        .collect();
    Ok(Json(json!({ "items": shown, "summary": summary(&all, today) })))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let c = load(&st, &ctx, id).await?;
    ctx.need(c.area(), false)?;
    Ok(Json(c.to_json(invoices::today())))
}

/// The post-dated cheques report: by direction, what is held or outstanding per bank, what matures when (overdue,
/// the next 7 and 30 days, later, by month), what is stale and what bounced and waits for a replacement.
fn summary(all: &[Cheque], today: Date) -> Value {
    let mut out = json!({});
    for (dir, key) in [("in", "received"), ("out", "issued")] {
        let open: Vec<&Cheque> = all
            .iter()
            .filter(|c| {
                c.direction == dir && ["in_hand", "deposited", "partly_paid", "issued"].contains(&c.status.as_str())
            })
            .collect();
        let mut groups = BTreeMap::<&str, Vec<&Cheque>>::new();
        for c in &open {
            groups.entry(&c.data.currency).or_default().push(c);
        }
        let mut currencies = Vec::new();
        for (currency, open) in groups {
            let mut by_bank: BTreeMap<String, (usize, Decimal)> = BTreeMap::new();
            let mut by_month: BTreeMap<String, (usize, Decimal)> = BTreeMap::new();
            let mut buckets: BTreeMap<&str, Decimal> = BTreeMap::new();
            for c in &open {
                let amount = c.data.paid.unwrap_or(c.data.amount);
                let b = by_bank.entry(c.data.bank.clone()).or_default();
                (b.0, b.1) = (b.0 + 1, b.1 + amount);
                let m = by_month.entry(c.cheque_date.to_string()[..7].to_string()).or_default();
                (m.0, m.1) = (m.0 + 1, m.1 + amount);
                let days = (c.cheque_date - today).whole_days();
                let bucket = match days {
                    ..0 => "due",
                    0..=7 => "week",
                    8..=30 => "month",
                    _ => "later",
                };
                *buckets.entry(bucket).or_default() += amount;
            }
            let list = |m: BTreeMap<String, (usize, Decimal)>| {
                m.into_iter().map(|(k, (n, a))| json!({ "key": k, "count": n, "amount": a })).collect::<Vec<_>>()
            };
            currencies.push(json!({
                "currency": currency,
                "count": open.len(),
                "amount": open.iter().map(|c| c.data.paid.unwrap_or(c.data.amount)).sum::<Decimal>(),
                "by_bank": list(by_bank),
                "by_month": list(by_month),
                "buckets": buckets,
            }));
        }
        // Keep the single-currency response for callers that read one amount.
        let mut side = match currencies.as_slice() {
            [one] => one.clone(),
            [] => json!({"amount":"0.00","by_bank":[],"by_month":[],"buckets":{}}),
            _ => json!({}),
        };
        side["count"] = json!(open.len());
        side["currencies"] = json!(currencies);
        side["stale"] = json!(all.iter().filter(|c| c.direction == dir && c.stale(today)).count());
        side["bounced"] = json!(all.iter().filter(|c| c.direction == dir && c.status == "bounced").count());
        out[key] = side;
    }
    out
}

/// For the bell: cheques of the member's areas whose date is within a week (to deposit, or to fund the account they
/// are drawn on), stale ones and bounced ones waiting for a replacement.
pub async fn bell(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Viewer || !ctx.reaches(Area::Bank, false) {
        return Ok(Value::Null);
    }
    let today = invoices::today();
    let all = visible(st, ctx).await?;
    let count = |dir: &str, f: &dyn Fn(&Cheque) -> bool| all.iter().filter(|c| c.direction == dir && f(c)).count();
    let maturing = |c: &Cheque| {
        ["in_hand", "issued"].contains(&c.status.as_str()) && (c.cheque_date - today).whole_days() <= REMIND_DAYS
    };
    Ok(json!({
        "to_deposit": count("in", &|c| maturing(c) && !c.stale(today)),
        "to_fund": count("out", &maturing),
        "stale": count("in", &|c| c.stale(today)),
        "bounced": all.iter().filter(|c| c.status == "bounced").count(),
    }))
}

fn reminder_text(received: i64, issued: i64) -> (String, String) {
    (
        "Cheques due this week / الشيكات المستحقة هذا الأسبوع".into(),
        format!(
            "Within {REMIND_DAYS} days {received} cheque(s) received reach their date (to deposit) and {issued} cheque(s) \
             issued fall due (keep the account funded). Open Fiscenvo → Bank → Cheques to see which.\n\n\
             في غضون {REMIND_DAYS} يومًا، تصل الشيكات المستلمة {received} إلى تاريخها (لإيداعها) وتصبح الشيكات الصادرة {issued} مستحقة الدفع (للحفاظ على رصيد الحساب). افتح Fiscenvo → «البنك» → «الشيكات» لمعرفة التفاصيل.{}",
            crate::mail::FOOTER
        ),
    )
}

/// Emails owners and admins once a week while cheques reach their date within `REMIND_DAYS` (hourly housekeeping,
/// no company key: a count only, from the plaintext status and date).
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = invoices::today();
    let soon = today + Duration::days(REMIND_DAYS);
    let rows = sqlx::query(
        "SELECT company_id, count(*) FILTER (WHERE direction = 'in') AS received, \
                count(*) FILTER (WHERE direction = 'out') AS issued \
         FROM cheques WHERE status IN ('in_hand', 'issued') AND cheque_date BETWEEN $1 AND $2 \
         AND (reminded_on IS NULL OR reminded_on <= $1 - 7) GROUP BY company_id",
    )
    .bind(today)
    .bind(soon)
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for r in rows {
        let (company, received, issued): (Uuid, i64, i64) = (r.get("company_id"), r.get("received"), r.get("issued"));
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'bank' IS DISTINCT FROM 'none')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let (subject, body) = reminder_text(received, issued);
        // Without a mail server (or anyone to tell) nothing is spent: it goes out once mail is set up.
        if to.is_empty() || !crate::mail::send_later(st, to, subject, body) {
            continue;
        }
        sent += 1;
        sqlx::query(
            "UPDATE cheques SET reminded_on = $2 WHERE company_id = $1 AND status IN ('in_hand', 'issued') \
             AND cheque_date BETWEEN $2 AND $3",
        )
        .bind(company)
        .bind(today)
        .bind(soon)
        .execute(&st.db)
        .await?;
        crate::audit(&st.db, Some(company), None, "cheque.reminder", json!({ "cheques": received + issued }), "").await;
    }
    Ok(sent)
}

// ---------------------------------------------------------------------------
// Cheque books and printing (B088)
// ---------------------------------------------------------------------------

/// A cheque book: its leaves' numbers in plaintext, its print layout and voided leaves sealed.
pub struct Book {
    pub id: Uuid,
    pub account_id: Uuid,
    pub first: i64,
    pub last: i64,
    pub next: i64,
    pub data: BookData,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BookData {
    /// Digits of a leaf number as printed (leading zeros kept).
    pub width: usize,
    pub layout: crate::pdf::ChequeLayout,
    pub voided: Vec<Void>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Void {
    pub number: i64,
    pub reason: String,
    pub at: String,
    pub by: String,
}

impl Book {
    fn format(&self, n: i64) -> String {
        format!("{n:0width$}", width = self.data.width)
    }

    /// The leaf issuance hands out next: voided leaves are skipped.
    fn next_free(&self) -> i64 {
        let mut n = self.next;
        while self.data.voided.iter().any(|v| v.number == n) {
            n += 1;
        }
        n
    }

    fn to_json(&self) -> Value {
        let next = self.next_free();
        json!({
            "id": self.id, "account_id": self.account_id, "first": self.format(self.first),
            "last": self.format(self.last), "next": (next <= self.last).then(|| self.format(next)),
            "left": (self.last - self.next + 1).max(0) as usize
                - self.data.voided.iter().filter(|v| v.number >= self.next).count(),
            "layout": self.data.layout, "voided": self.data.voided.iter().map(|v| json!({
                "number": self.format(v.number), "reason": v.reason, "at": v.at, "by": v.by })).collect::<Vec<_>>(),
        })
    }
}

fn decode_book(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Book> {
    let id: Uuid = r.get("id");
    Ok(Book {
        id,
        account_id: r.get("account_id"),
        first: r.get("first_no"),
        last: r.get("last_no"),
        next: r.get("next_no"),
        data: open_doc(&ctx.dek, "cheque_books", id, &r.get::<Vec<u8>, _>("data"))?,
    })
}

const BOOK_COLUMNS: &str = "id, account_id, first_no, last_no, next_no, data";

async fn load_book(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Book> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {BOOK_COLUMNS} FROM cheque_books WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_book(ctx, &r)
}

async fn lock_book(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Book> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {BOOK_COLUMNS} FROM cheque_books WHERE id = $1 AND company_id = $2 FOR UPDATE"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_book(ctx, &r)
}

fn book_overlap() -> AppError {
    AppError::conflict(
        "cheque_book_overlap",
        "The leaf number or range is already reserved in another book on this bank account",
    )
}

/// An older book may overlap this one. Its issued numbers and leaves voided ahead are
/// both unavailable. The account lock serializes issue and void even across different books.
async fn check_leaf(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Book, n: i64) -> AppResult<()> {
    let rows=sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {BOOK_COLUMNS} FROM cheque_books WHERE company_id=$1 AND account_id=$2 AND id<>$3 AND first_no <= $4 AND last_no >= $4")))
        .bind(ctx.id).bind(b.account_id).bind(b.id).bind(n).fetch_all(&mut *tx).await?;
    for row in rows {
        let other = decode_book(ctx, &row)?;
        if other.next > n || other.data.voided.iter().any(|v| v.number == n) {
            return Err(book_overlap());
        }
    }
    Ok(())
}

/// Hands out the book's next leaf, skipping voided ones; each number once, in order (under the book's row lock).
async fn next_leaf(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    let b = lock_book(tx, ctx, id).await?;
    let n = b.next_free();
    if n > b.last {
        return Err(AppError::conflict("book_used_up", "Every leaf of this cheque book is used: add the next book"));
    }
    check_leaf(tx, ctx, &b, n).await?;
    sqlx::query("UPDATE cheque_books SET next_no = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(n + 1)
        .execute(&mut *tx)
        .await?;
    Ok(b.format(n))
}

async fn list_books(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {BOOK_COLUMNS} FROM cheque_books WHERE company_id = $1 ORDER BY created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let books = rows.iter().map(|r| decode_book(&ctx, r).map(|b| b.to_json())).collect::<AppResult<Vec<_>>>()?;
    Ok(Json(json!({ "items": books, "presets": crate::pdf::CHEQUE_PRESETS.iter().map(|p| p.0).collect::<Vec<_>>() })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BookIn {
    account_id: Option<Uuid>,
    first: String,
    last: String,
    layout: Option<crate::pdf::ChequeLayout>,
}

fn leaf_number(e: &mut Errors, field: &str, s: &str) -> Option<i64> {
    let n = s.trim();
    match n.parse::<i64>() {
        Ok(x) if (1..=12).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) && x >= 0 => Some(x),
        _ => {
            e.add(field, "invalid");
            None
        }
    }
}

async fn create_book(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<BookIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let (first, last) = (leaf_number(&mut e, "first", &req.first), leaf_number(&mut e, "last", &req.last));
    if let (Some(f), Some(l)) = (first, last)
        && (l < f || l - f >= 10_000)
    {
        e.add("last", "out_of_range");
    }
    let layout = req.layout.unwrap_or_default();
    layout.validate(&mut e);
    let Some(account) = req.account_id else {
        e.add("account_id", "required");
        return Err(e.finish().expect_err("an error was added"));
    };
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::bank::payer_locked(&mut tx, &ctx, account).await?;
    let id = Uuid::now_v7();
    let data = BookData { width: req.first.trim().len(), layout, voided: Vec::new() };
    let (first, last) = (first.expect("validated"), last.expect("validated"));
    // Reserved or already issued leaf numbers belong to the bank account, regardless of print width.
    let overlaps:bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM cheque_books WHERE company_id=$1 AND account_id=$2 AND first_no <= $4 AND last_no >= $3)")
        .bind(ctx.id).bind(account).bind(first).bind(last).fetch_one(&mut *tx).await?;
    if overlaps {
        return Err(book_overlap());
    }
    sqlx::query(
        "INSERT INTO cheque_books (id, company_id, account_id, first_no, last_no, next_no, data) \
         VALUES ($1, $2, $3, $4, $5, $4, $6)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(account)
    .bind(first)
    .bind(last)
    .bind(seal_doc(&ctx.dek, "cheque_books", id, &data))
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "cheque_book.created", json!({ "book_id": id, "account_id": account })).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load_book(&st, &ctx, id).await?.to_json())).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LayoutIn {
    layout: crate::pdf::ChequeLayout,
}

/// Sets a book's print layout: a preset leaf and its fields' positions, moved in millimetres after a calibration print.
async fn put_layout(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<LayoutIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    req.layout.validate(&mut e);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut b = lock_book(&mut tx, &ctx, id).await?;
    b.data.layout = req.layout;
    save_book(&mut tx, &ctx, &b).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "cheque_book.layout_updated", json!({ "book_id": id })).await;
    Ok(Json(b.to_json()))
}

async fn save_book(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, b: &Book) -> AppResult<()> {
    sqlx::query(
        "UPDATE cheque_books SET next_no = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(b.id)
    .bind(ctx.id)
    .bind(b.next)
    .bind(seal_doc(&ctx.dek, "cheque_books", b.id, &b.data))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VoidIn {
    number: String,
    reason: String,
}

/// Voids an unused leaf (spoilt in the printer, torn, lost): its number is never handed out; the reason stays with it.
async fn void_leaf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<VoidIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let n = leaf_number(&mut e, "number", &req.number);
    let reason = req.reason.trim().to_string();
    e.text("reason", &reason, 1, 200);
    e.finish()?;
    let n = n.expect("validated");
    let mut tx = ctx.begin(&st.db).await?;
    // A lost leaf can still be voided on an archived account.
    sqlx::query("SELECT a.id FROM bank_accounts a JOIN cheque_books b ON b.account_id = a.id AND b.company_id = a.company_id WHERE b.id = $1 AND a.company_id = $2 FOR UPDATE OF a")
        .bind(id).bind(ctx.id).fetch_optional(&mut *tx).await?.ok_or_else(AppError::not_found)?;
    let mut b = lock_book(&mut tx, &ctx, id).await?;
    if n < b.next || n > b.last || b.data.voided.iter().any(|v| v.number == n) {
        return Err(AppError::field("number", "used"));
    }
    check_leaf(&mut tx, &ctx, &b, n).await?;
    b.data.voided.push(Void { number: n, reason, at: rfc3339(OffsetDateTime::now_utc()), by: ctx.auth.name.clone() });
    if n == b.next {
        b.next += 1;
    }
    save_book(&mut tx, &ctx, &b).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "cheque_book.leaf_voided", json!({ "book_id": id, "number": b.format(n) })).await;
    Ok(Json(b.to_json()))
}

fn pdf_response(name: &str, bytes: Vec<u8>) -> Response {
    let disposition = crate::io::attachment(name);
    ([(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, disposition)], bytes)
        .into_response()
}

/// A calibration print of the book's layout on plain paper: the leaf's outline, a millimetre grid and each field
/// where it will print, to hold against a leaf and move the fields.
async fn calibration(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let b = load_book(&st, &ctx, id).await?;
    let layout = b.data.layout.clone();
    let bytes = tokio::task::spawn_blocking(move || crate::pdf::cheque_calibration(&layout))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)?;
    Ok(pdf_response("cheque-calibration.pdf", bytes))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PrintIn {
    ids: Vec<Uuid>,
    /// Printing a cheque again (a jammed leaf, a lost one) needs a reason, kept in its history.
    reprint_reason: Option<String>,
}

/// Prints issued cheques on their leaves, one page each, in their books' layouts (the default layout without a book):
/// the date in its boxes, the payee, the amount in words and in figures, crossed "A/C Payee Only". A cheque printed
/// before needs a reprint reason.
async fn print(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<PrintIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    ctx.need(Area::Purchases, true)?;
    let mut e = Errors::default();
    if req.ids.is_empty() || req.ids.len() > 100 {
        e.add("ids", "invalid");
    }
    let reason = clean(&req.reprint_reason);
    e.opt_text("reprint_reason", &reason, 200);
    e.finish()?;
    let today = invoices::today();
    let mut leaves = Vec::new();
    let mut tx = ctx.begin(&st.db).await?;
    for id in &req.ids {
        let mut c = lock(&mut tx, &ctx, *id).await?;
        if c.incoming() || c.status != "issued" {
            return Err(wrong_status(&c.status));
        }
        if c.data.history.iter().any(|e| e.status == "printed") && reason.is_none() {
            return Err(AppError::conflict(
                "reprint",
                "This cheque was printed before: give a reason to print it again",
            ));
        }
        let layout = match c.book_id {
            Some(b) => load_book(&st, &ctx, b).await?.data.layout,
            None => crate::pdf::ChequeLayout::default(),
        };
        let (en, ar) = crate::words::amount_words(c.data.amount, &c.data.currency);
        leaves.push(crate::pdf::Leaf {
            words: if layout.language == "ar" { ar } else { en },
            layout,
            date: c.cheque_date,
            payee: c.data.party.clone(),
            figures: format!("**{}**", crate::sales::grouped(c.data.amount)),
            payee_only: c.data.payee_only,
        });
        let printed_before = c.data.history.iter().any(|e| e.status == "printed");
        c.data.history.push(event(&ctx, "printed", today, reason.clone().filter(|_| printed_before), None));
        update(&mut tx, &ctx, &mut c).await?;
    }
    let print = move || match leaves.iter().find_map(crate::pdf::cheque_overflow) {
        Some("words") => Err(AppError::conflict(
            "cheque_words_overflow",
            "The amount in words does not fit on its two lines: in the cheque book's print layout, make the text smaller or \
             the words' line wider",
        )),
        Some(_) => Err(AppError::conflict(
            "cheque_payee_overflow",
            "The payee's name does not fit on its line: in the cheque book's print layout, make the text smaller or the \
             payee's line wider, or shorten the name on the cheque",
        )),
        None => crate::pdf::cheques(&leaves).map_err(AppError::internal),
    };
    // Nothing is recorded as printed unless all of it prints.
    let bytes = tokio::task::spawn_blocking(print).await.map_err(|e| AppError::internal(e.to_string()))??;
    tx.commit().await?;
    ctx.audit(&st.db, "cheque.printed", json!({ "cheques": req.ids.len(), "reprint": reason.is_some() })).await;
    Ok(pdf_response("cheques.pdf", bytes))
}

/// A cheque's payee for a batch: the supplier, its name and its bills with what the cheque pays of each.
pub(crate) type Payee = (Option<Uuid>, String, Vec<(Uuid, Decimal)>);

/// Issued cheques for a supplier payment batch paid by cheque (`supplier_payments.rs`): one per supplier for its
/// bills, drawn on the batch's account, leaves from its newest cheque book when there is one; inside the batch's
/// transaction. Returns their ids.
pub(crate) async fn issue_for_batch(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    account: Uuid,
    date: Date,
    batch: Option<Uuid>,
    payees: Vec<Payee>,
) -> AppResult<Vec<Uuid>> {
    let book: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM cheque_books WHERE company_id = $1 AND account_id = $2 AND next_no <= last_no \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .bind(account)
    .fetch_optional(&mut *tx)
    .await?;
    let mut ids = Vec::new();
    let mut touched = Touched::default();
    for (supplier, name, bills) in payees {
        let amount: Decimal = bills.iter().map(|b| b.1).sum();
        let req = ChequeIn {
            direction: "out".into(),
            number: book.is_none().then(|| "—".to_string()),
            party: Some(name),
            contact_id: supplier,
            amount,
            date: Some(date.to_string()),
            cheque_date: date.to_string(),
            links: bills
                .iter()
                .map(|(id, a)| LinkIn { kind: Some("expense".into()), id: *id, amount: Some(*a) })
                .collect(),
            account_id: Some(account),
            book_id: book,
            batch,
            ..Default::default()
        };
        let (mut c, amounts) = prepare(st, ctx, &req).await?;
        record(st, tx, ctx, &mut c, &amounts, &mut touched).await?;
        ids.push(c.id);
    }
    Ok(ids)
}

// ---------------------------------------------------------------------------
// Routes and tools
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}";
    Router::new()
        .route(&format!("{p}/cheques"), get(list).post(create))
        .route(&format!("{p}/cheques/schedule"), post(schedule))
        .route(&format!("{p}/cheques/print"), post(print))
        .route(&format!("{p}/cheques/{{id}}"), get(read).put(edit))
        .route(&format!("{p}/cheques/{{id}}/replace"), post(replace))
        .route(&format!("{p}/cheques/{{id}}/{{action}}"), post(act))
        .route(&format!("{p}/bank/cheque-books"), get(list_books).post(create_book))
        .route(&format!("{p}/bank/cheque-books/{{id}}"), put(put_layout))
        .route(&format!("{p}/bank/cheque-books/{{id}}/void"), post(void_leaf))
        .route(&format!("{p}/bank/cheque-books/{{id}}/calibration"), get(calibration))
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_cheques",
        description: "The cheque register: cheques received (direction in) and issued (out) with their status (in_hand, \
                      deposited, cleared, bounced, partly_paid, returned, replaced, issued, cancelled), cheque date, \
                      amount and the documents they settle, plus a summary of post-dated cheques by bank and month.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "direction": { "type": "string", "enum": ["in", "out"] }, "status": { "type": "string" } }),
                &[],
            )
        },
    },
    Tool {
        name: "record_cheque",
        description: "Record a cheque received from a customer (direction in, allocated to invoices) or issued to a \
                      supplier (direction out, allocated to bills, drawn on account_id). Allocations must add up to the \
                      amount; a security cheque or one without allocations posts nothing. The cheque date is when it \
                      may be presented (post-dated cheques).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "direction": { "type": "string", "enum": ["in", "out"] },
                    "number": { "type": "string" }, "bank": { "type": "string" }, "party": { "type": "string" },
                    "contact_id": { "type": "string", "description": "customer (in) or supplier (out)" },
                    "amount": { "type": "string" }, "currency": { "type": "string" },
                    "date": { "type": "string", "description": "received or handed over, YYYY-MM-DD" },
                    "cheque_date": { "type": "string", "description": "the date written on the cheque, YYYY-MM-DD" },
                    "security": { "type": "boolean" },
                    "account_id": { "type": "string", "description": "issued cheques: the bank account drawn on" },
                    "allow_duplicate": { "type": "boolean", "description": "true only after the user confirmed that this is another cheque than the open one it repeats (error duplicate)" },
                    "links": { "type": "array", "items": { "type": "object", "properties": {
                        "id": { "type": "string" }, "amount": { "type": "string" } }, "required": ["id"] } }
                }),
                &["direction", "amount", "cheque_date"],
            )
        },
    },
];

fn str_arg(input: &Value, key: &str) -> Option<String> {
    input[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_cheques" => {
                let today = invoices::today();
                let all = visible(st, ctx).await?;
                let (dir, status) = (str_arg(input, "direction"), str_arg(input, "status"));
                let items: Vec<Value> = all
                    .iter()
                    .filter(|c| dir.as_deref().is_none_or(|d| c.direction == d))
                    .filter(|c| status.as_deref().is_none_or(|s| c.status == s))
                    .take(200)
                    .map(|c| c.to_json(today))
                    .collect();
                Ok((json!({ "items": items, "summary": summary(&all, today) }), None))
            }
            "record_cheque" => {
                let links = input["links"].as_array().into_iter().flatten().enumerate();
                let links = links
                    .map(|(i, l)| {
                        let at = |k: &str| format!("links.{i}.{k}");
                        let id = tool_id(l, "id", &at("id"))?.ok_or_else(|| AppError::field(at("id"), "required"))?;
                        Ok(LinkIn { kind: None, id, amount: tool_decimal(l, "amount", &at("amount"))? })
                    })
                    .collect::<AppResult<_>>()?;
                let req = ChequeIn {
                    direction: str_arg(input, "direction").unwrap_or_default(),
                    number: str_arg(input, "number"),
                    bank: str_arg(input, "bank"),
                    party: str_arg(input, "party"),
                    contact_id: tool_id(input, "contact_id", "contact_id")?,
                    amount: tool_decimal(input, "amount", "amount")?.unwrap_or_default(),
                    currency: str_arg(input, "currency"),
                    date: str_arg(input, "date"),
                    cheque_date: str_arg(input, "cheque_date").unwrap_or_default(),
                    security: input["security"].as_bool().unwrap_or(false),
                    account_id: tool_id(input, "account_id", "account_id")?,
                    allow_duplicate: input["allow_duplicate"] == json!(true),
                    links,
                    ..Default::default()
                };
                let c = create_cheque(st, ctx, req).await?;
                let summary = format!("Cheque {} of {} {} recorded", c.data.number, c.data.currency, c.data.amount);
                let card = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary,
                    link: Some(format!("/c/{}/bank?view=cheques", ctx.id)),
                };
                Ok((c.to_json(invoices::today()), Some(card)))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reminder_counts_are_bilingual() {
        let (subject, body) = super::reminder_text(3, 5);
        assert!(subject.contains("Cheques due") && subject.contains("الشيكات المستحقة"));
        for text in
            ["7 days 3 cheque(s) received", "5 cheque(s) issued", "7 يومًا", "الشيكات المستلمة 3", "الشيكات الصادرة 5"]
        {
            assert!(body.contains(text), "{text}");
        }
    }

    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// What a cheque holds on a document: its payments since its last return.
    #[test]
    fn live_payments_follow_returns_and_presentations() {
        let (c, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let ids: Vec<Uuid> = (10..20).map(Uuid::from_u128).collect();
        let p = |i: usize, a: &str, ch: Uuid| (ids[i], d(a), Some(ch));
        // Received, bounced, presented again.
        let pays = vec![p(0, "25000", c), p(1, "500", other), p(2, "-25000", c), p(3, "25000", c)];
        assert_eq!(live(pays.into_iter(), c), (d("25000"), vec![ids[3]]));
        // Partly paid: all returned, the paid part held again.
        let pays = vec![p(0, "25000", c), p(1, "-25000", c), p(2, "10000", c)];
        assert_eq!(live(pays.into_iter(), c), (d("10000"), vec![ids[2]]));
        // Bounced: nothing held.
        let pays = vec![p(0, "25000", c), p(1, "-25000", c)];
        assert_eq!(live(pays.into_iter(), c), (d("0"), vec![]));
        assert_eq!(live(vec![p(0, "100", other)].into_iter(), c), (d("0"), vec![]));
    }

    #[test]
    fn actions_by_status() {
        assert!(allowed_from("deposit", true).contains(&"bounced"), "presented again");
        assert!(allowed_from("deposit", false).is_empty(), "issued cheques are presented by the payee");
        assert!(!allowed_from("bounce", true).contains(&"cleared"), "a cleared cheque is paid");
        assert!(allowed_from("cancel", true).is_empty());
        assert!(!allowed_from("deposit", true).contains(&"held"), "a guarantee is not deposited");
        assert!(allowed_from("allocate", true).contains(&"held") && allowed_from("return", false).contains(&"held"));
        assert_eq!(
            (first_status(true, true), first_status(true, false), first_status(false, false)),
            ("held", "in_hand", "issued")
        );
        assert_eq!(stale_on(v::parse_date("2026-08-31").unwrap()).to_string(), "2027-02-28");
    }
}
