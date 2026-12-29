//! Sales orders, delivery notes and customer deposits (docs/SALES-ORDERS.md).
//!
//! quote → sales order → delivery notes → invoices. A confirmed order reserves the stock it has not delivered
//! yet. A delivery note takes the goods out of stock at its location on its date (`delivery_events`, valued
//! like a sale: cost of sales at delivery) and the invoice that bills delivered lines moves nothing
//! (`invoices::Line::order_line`). Goods on an order are invoiced as they are delivered; a deposit bills ahead.
//!
//! VAT (Federal Decree-Law No. 8 of 2017, consolidated text published by the Ministry of Finance): handing goods
//! over is a date of supply (Art. 25(1) transfer under the supplier's supervision, 25(2) placing at the
//! recipient's disposal), and the tax invoice is due within 14 days of it (Art. 67(1); Executive Regulation
//! Art. 59(13), a simplified tax invoice on the date of supply itself), so delivered lines not yet invoiced
//! carry a deadline. Receiving a payment or issuing a tax invoice is a date of supply too (Art. 25(7)), to the
//! extent of the payment (Executive Regulation Art. 19): a deposit is a tax invoice for the advance, its net a
//! customer advance (2400) until the final invoice deducts it with a negative line in the same tax category.
//!
//! Everything is sealed with the company key; plaintext columns hold ids, numbers, statuses and links.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::agent::{ChatAction, tool_decimal};
use crate::calc::{self, Totals, round2};
use crate::company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc};
use crate::custom_fields::{self as cf, Values};
use crate::customers::{self, Customer};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Attribute, BilledDelivery, Certificate, InvoiceInput, Line, OrderLine, Retention, Stored};
use crate::items::{Component, Event, EventKind, LotLine};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::sales::{DocKind, DocView, SendReq};
use crate::validate::{self as v, Edit, Errors, Input, InputOr};
use crate::{AppState, crypto, inventory, pdf, rfc3339};

const ORDERS: &str = "sales_orders";
const NOTES: &str = "delivery_notes";
/// Decree-Law Art. 67(1), Executive Regulation Art. 59(13): the tax invoice within 14 days of the date of supply.
pub const INVOICE_DAYS: i64 = 14;
/// Photo or drawn signature of a proof of delivery.
const MAX_PROOF: usize = 2 * 1024 * 1024;
const MAX_LINES: usize = 500;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "sales_orders.data",
        aad: "sales_orders",
        select: "SELECT id, data FROM sales_orders WHERE company_id = $1",
        update: "UPDATE sales_orders SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "delivery_notes.data",
        aad: "delivery_notes",
        select: "SELECT id, data FROM delivery_notes WHERE company_id = $1",
        update: "UPDATE delivery_notes SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "delivery_notes.pod_file_enc",
        aad: "delivery_notes-file",
        select: "SELECT id, pod_file_enc AS data FROM delivery_notes WHERE company_id = $1 AND pod_file_enc IS NOT NULL",
        update: "UPDATE delivery_notes SET pod_file_enc = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/sales-orders";
    let n = "/api/companies/{cid}/delivery-notes";
    Router::new()
        .route(p, get(list_orders).post(create_order))
        .route("/api/companies/{cid}/sales-orders/report", get(report))
        .route("/api/companies/{cid}/sales-orders/{id}", get(read_order).put(update_order))
        .route("/api/companies/{cid}/sales-orders/{id}/status", post(set_status))
        .route("/api/companies/{cid}/sales-orders/{id}/deliver", post(deliver_route))
        .route("/api/companies/{cid}/sales-orders/{id}/invoice", post(invoice_route))
        .route("/api/companies/{cid}/sales-orders/{id}/deposit", post(deposit_route))
        .route("/api/companies/{cid}/sales-orders/{id}/variation", post(variation_route))
        .route("/api/companies/{cid}/sales-orders/{id}/pdf", get(order_pdf))
        .route("/api/companies/{cid}/sales-orders/{id}/share", post(order_share))
        .route("/api/companies/{cid}/sales-orders/{id}/email", post(order_email))
        .route("/api/companies/{cid}/sales-orders/{id}/sales", get(order_card))
        .route("/api/companies/{cid}/sales-orders/{id}/whatsapp", post(order_whatsapp))
        .route(n, get(list_notes).post(create_note))
        .route("/api/companies/{cid}/delivery-notes/{id}", get(read_note).put(update_note))
        .route("/api/companies/{cid}/delivery-notes/{id}/deliver", post(deliver_note))
        .route("/api/companies/{cid}/delivery-notes/{id}/cancel", post(cancel_note))
        .route("/api/companies/{cid}/delivery-notes/{id}/proof", get(proof_file).post(record_proof))
        .route("/api/companies/{cid}/delivery-notes/{id}/invoice", post(invoice_note))
        .route("/api/companies/{cid}/delivery-notes/{id}/pdf", get(note_pdf))
        .route("/api/companies/{cid}/delivery-notes/{id}/share", post(note_share))
        .route("/api/companies/{cid}/delivery-notes/{id}/email", post(note_email))
        .route("/api/companies/{cid}/delivery-notes/{id}/sales", get(note_card))
        .route("/api/companies/{cid}/delivery-notes/{id}/whatsapp", post(note_whatsapp))
}

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

/// Goods are delivered before they are invoiced; services are invoiced as ordered.
fn goods(l: &Line) -> bool {
    l.item_type != "S"
}

fn fill(done: Decimal, total: Decimal) -> &'static str {
    if done <= Decimal::ZERO {
        "none"
    } else if done >= total {
        "full"
    } else {
        "partial"
    }
}

/// The last day to issue the tax invoice for goods delivered on `date`: 14 days later (Art. 67(1)), or the
/// delivery date itself for a consumer's simplified tax invoice (Executive Regulation Art. 59(13)(a)).
pub fn deadline(date: Date, consumer: bool) -> Date {
    if consumer { date } else { date + Duration::days(INVOICE_DAYS) }
}

fn consumer(c: Option<&Customer>) -> bool {
    c.is_some_and(|c| crate::pint_ae::consumer(&InvoiceInput::default(), &c.data))
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// The encrypted order in `sales_orders.data`: an invoice's shape (`input.kind` stays "invoice" so the invoice
/// rules validate the lines); `due_date` is the date to deliver by, `location_id` where the goods ship from.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct OrderDoc {
    #[serde(flatten)]
    input: InvoiceInput,
    /// The buyer, frozen when the order is confirmed.
    customer: Option<Customer>,
    created_by: Option<Uuid>,
    confirmed_at: Option<String>,
    closed_at: Option<String>,
    cancelled_at: Option<String>,
    sent_at: Option<String>,
    /// Confirmed past the customer's credit limit or hold (docs/STATEMENTS.md "Credit control").
    #[serde(skip_serializing_if = "Option::is_none")]
    credit_check: Option<crate::statements::CreditCheck>,
    /// A later confirmation cannot erase the earlier sealed override or warning.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    prior_credit_checks: Vec<crate::statements::CreditCheck>,
}

struct Order {
    id: Uuid,
    number: String,
    status: String,
    quote_id: Option<Uuid>,
    doc: OrderDoc,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl Order {
    /// Converting a quote dates the order today but keeps the quote's estimate. Only a
    /// standalone order identifies the day its rate was entered for.
    fn rate_date(&self) -> Option<&str> {
        self.quote_id.is_none().then_some(self.doc.input.issue_date.as_str())
    }

    fn fx(&self) -> Decimal {
        let i = &self.doc.input;
        if i.currency == "AED" { Decimal::ONE } else { i.exchange_rate.unwrap_or(Decimal::ONE) }
    }
    fn totals(&self) -> Totals {
        calc::compute(&self.doc.input.lines, &[], self.fx())
    }
    fn customer<'a>(&'a self, customers: &'a HashMap<Uuid, Customer>) -> Option<&'a Customer> {
        self.doc.customer.as_ref().or_else(|| self.doc.input.customer_id.and_then(|c| customers.get(&c)))
    }
    fn key(&self, line: usize) -> OrderLine {
        OrderLine { id: self.id, line: line as u32 }
    }
    fn open(&self) -> bool {
        ["confirmed", "closed"].contains(&self.status.as_str())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DeliveryLine {
    /// The order line it delivers (notes of an order).
    pub line: Option<u32>,
    pub item_id: Option<Uuid>,
    pub description: String,
    pub quantity: Decimal,
    pub unit_code: String,
    /// Batches, serials and bins (docs/ITEMS.md): named on a draft, resolved (first expiry first out) and
    /// frozen when the goods leave.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<LotLine>,
    /// A kit's components per unit, frozen when the goods leave (they leave stock, not the kit).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    /// Tracking dimensions of its cost of sales (B115), frozen when the goods leave (`deliver_in`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    /// What a unit sells at (AED), frozen when the goods of a standalone note leave: its invoice asks it. None on an
    /// order's note, without a price in AED, and on notes delivered before it was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_price: Option<Decimal>,
}

/// Signed proof of delivery: who received the goods and when, with an optional photo or drawn signature
/// (`delivery_notes.pod_file_enc`, `file` is its type).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Proof {
    pub received_by: String,
    pub received_at: String,
    pub file: Option<String>,
    pub recorded_by: String,
    pub recorded_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct NoteDoc {
    customer_id: Option<Uuid>,
    /// The recipient, frozen on delivery.
    customer: Option<Customer>,
    /// The delivery date (planned while a draft).
    date: String,
    location_id: Option<Uuid>,
    purchase_order: Option<String>,
    notes: Option<String>,
    lines: Vec<DeliveryLine>,
    proof: Option<Proof>,
    delivered_at: Option<String>,
    delivered_by: Option<String>,
    created_by: Option<Uuid>,
    /// Custom fields of delivery notes (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    custom_fields: Values,
}

struct Note {
    id: Uuid,
    number: String,
    status: String,
    order_id: Option<Uuid>,
    doc: NoteDoc,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl Note {
    /// The line it delivers: an order's line, or its own (a standalone note is billed line by line).
    fn key(&self, i: usize, l: &DeliveryLine) -> OrderLine {
        match (self.order_id, l.line) {
            (Some(o), Some(line)) => OrderLine { id: o, line },
            _ => OrderLine { id: self.id, line: i as u32 },
        }
    }
    fn date(&self) -> Option<Date> {
        v::parse_date(&self.doc.date)
    }
}

const ORDER_COLS: &str = "id, number, status, quote_id, data, created_at, updated_at";
const NOTE_COLS: &str = "id, number, status, sales_order_id, data, created_at, updated_at";

fn decode_order(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Order> {
    let id: Uuid = r.get("id");
    Ok(Order {
        id,
        number: r.get("number"),
        status: r.get("status"),
        quote_id: r.get("quote_id"),
        doc: open_doc(&ctx.dek, ORDERS, id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn decode_note(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Note> {
    let id: Uuid = r.get("id");
    Ok(Note {
        id,
        number: r.get("number"),
        status: r.get("status"),
        order_id: r.get("sales_order_id"),
        doc: open_doc(&ctx.dek, NOTES, id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

// shortcut: every list and check decrypts all orders and notes (like invoices::load_all); fine for SME volumes.
async fn load_orders(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Order>> {
    let sql = format!("SELECT {ORDER_COLS} FROM sales_orders WHERE company_id = $1 ORDER BY created_at DESC");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(ctx.id).fetch_all(&st.db).await?;
    rows.iter().map(|r| decode_order(ctx, r)).collect()
}

/// How many draft or confirmed orders name this customer.
pub(crate) async fn open_with(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<usize> {
    let open = |o: &&Order| ["draft", "confirmed"].contains(&o.status.as_str());
    Ok(load_orders(st, ctx).await?.iter().filter(open).filter(|o| o.doc.input.customer_id == Some(customer)).count())
}

async fn load_order(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Order> {
    let sql = format!("SELECT {ORDER_COLS} FROM sales_orders WHERE id = $1 AND company_id = $2");
    let r = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode_order(ctx, &r)
}

async fn load_notes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Note>> {
    let sql = format!("SELECT {NOTE_COLS} FROM delivery_notes WHERE company_id = $1 ORDER BY created_at DESC");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(ctx.id).fetch_all(&st.db).await?;
    rows.iter().map(|r| decode_note(ctx, r)).collect()
}

async fn load_note(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Note> {
    let sql = format!("SELECT {NOTE_COLS} FROM delivery_notes WHERE id = $1 AND company_id = $2");
    let r = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode_note(ctx, &r)
}

/// Locks orders (and standalone notes) so deliveries, invoice drafts and issues of one order happen one
/// at a time; what they read afterwards through the pool includes everything committed before.
async fn lock(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query("SELECT id FROM sales_orders WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(&mut *db)
        .await?;
    sqlx::query("SELECT id FROM delivery_notes WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(&mut *db)
        .await?;
    Ok(())
}

fn changed() -> AppError {
    AppError::conflict("order_changed", "This order changed meanwhile; reload it and try again")
}

/// Saves an order over the version it was read from (`updated_at`).
async fn save_order(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, o: &mut Order) -> AppResult<()> {
    let saved: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE sales_orders SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 RETURNING updated_at",
    )
    .bind(o.id)
    .bind(ctx.id)
    .bind(&o.status)
    .bind(seal_doc(&ctx.dek, ORDERS, o.id, &o.doc))
    .bind(o.updated_at)
    .fetch_optional(db)
    .await?;
    o.updated_at = saved.ok_or_else(changed)?;
    Ok(())
}

/// Saves a note over the version it was read from.
async fn save_note(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, n: &mut Note) -> AppResult<()> {
    let saved: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE delivery_notes SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 RETURNING updated_at",
    )
    .bind(n.id)
    .bind(ctx.id)
    .bind(&n.status)
    .bind(seal_doc(&ctx.dek, NOTES, n.id, &n.doc))
    .bind(n.updated_at)
    .fetch_optional(db)
    .await?;
    n.updated_at = saved.ok_or_else(|| {
        AppError::conflict("note_changed", "This delivery note changed meanwhile; reload it and try again")
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// What is ordered, delivered and invoiced
// ---------------------------------------------------------------------------

/// One order line (or standalone note line): delivered by delivery notes, billed on issued and draft invoices less what
/// credit notes gave back ([`given_back`]).
#[derive(Default, Clone, Copy, Debug)]
struct Tally {
    delivered: Decimal,
    invoiced: Decimal,
    drafted: Decimal,
    /// What issued invoices bill of it, and what drafts do.
    invoiced_net: Decimal,
    drafted_net: Decimal,
}

impl Tally {
    /// The units and the net that issued and draft invoices bill.
    fn billed(&self) -> (Decimal, Decimal) {
        (self.invoiced + self.drafted, self.invoiced_net + self.drafted_net)
    }
}

/// `skip`: an invoice left out (the one being issued).
fn tallies(notes: &[Note], invoices: &[Stored], skip: Option<Uuid>) -> HashMap<OrderLine, Tally> {
    let mut out: HashMap<OrderLine, Tally> = HashMap::new();
    for n in notes.iter().filter(|n| n.status == "delivered") {
        for (i, l) in n.doc.lines.iter().enumerate() {
            out.entry(n.key(i, l)).or_default().delivered += l.quantity;
        }
    }
    // Debit notes only raise tax; goods that came back are the invoice's business, not the order's.
    for s in invoices.iter().filter(|s| s.kind == "invoice" && s.doc.input.debit_note.is_none() && Some(s.id) != skip) {
        for l in &s.doc.input.lines {
            let Some(k) = l.order_line else { continue };
            let t = out.entry(k).or_default();
            let net = calc::line_amounts(l, l.quantity).2;
            if s.issued() {
                (t.invoiced, t.invoiced_net) = (t.invoiced + l.quantity, t.invoiced_net + net);
            } else {
                (t.drafted, t.drafted_net) = (t.drafted + l.quantity, t.drafted_net + net);
            }
        }
    }
    for b in given_back(invoices) {
        let t = out.entry(b.order_line).or_default();
        (t.invoiced, t.invoiced_net) = (t.invoiced - b.quantity, t.invoiced_net - b.net);
    }
    out
}

/// What a credit note takes off an order line its invoice billed.
struct Back {
    /// The credit note.
    by: Uuid,
    /// The invoice it credits, and the line of it.
    sale: Uuid,
    line: usize,
    order_line: OrderLine,
    quantity: Decimal,
    net: Decimal,
    /// The VAT category it is credited in.
    category: String,
    /// The batches and serials the credit note names.
    lots: Vec<LotLine>,
    /// The goods came back to stock: they are not billed again.
    returned: bool,
}

/// The order documents were issued in.
pub(crate) fn issued_in_order(s: &Stored) -> (OffsetDateTime, OffsetDateTime, Uuid) {
    (moment(&s.doc.issued_at).unwrap_or(s.created_at), s.created_at, s.id)
}

/// What a document takes off its supplies, net: advances deducted and retention left off.
fn deducted(s: &Stored) -> Decimal {
    let lines = s.doc.input.lines.iter().filter(|l| l.deposit_id.is_some() || l.retention);
    -lines.map(|l| calc::line_amounts(l, l.quantity).2).sum::<Decimal>()
}

/// What a document asks for each of its lines: the net after its discounts and charges, shared as the books share them. What
/// settles the roundings of earlier notes is none of them.
fn asked(s: &Stored) -> Vec<Decimal> {
    let mut input = s.doc.input.clone();
    invoices::credits::unsettle(&mut input);
    let t = calc::compute_doc(&input.lines, &input.adjustments, &[], Decimal::ONE);
    input.line_values(&t, Decimal::ONE)
}

/// [`credited`] less the goods that came back to stock: what the orders bill again.
fn given_back(docs: &[Stored]) -> Vec<Back> {
    let mut out = credited(docs);
    out.retain(|b| !b.returned);
    out
}

/// What issued credit notes take off the order lines of the invoices they correct, in the order they were issued. A
/// service comes back by the amount credited of it, after the discounts and charges of the whole document ([`asked`]).
/// Goods that stay with the customer come back at the price they stand at, or once all that is asked for them is credited,
/// on their line or with the whole invoice: a lower price agreed for them stands. Goods that came back to stock are
/// `returned`. What a debit note charges again with its VAT (`invoices::charge`) is left out.
fn credited(docs: &[Stored]) -> Vec<Back> {
    let charged: Vec<Uuid> =
        docs.iter().filter(|d| d.doc.input.debit_note.is_some()).filter_map(|d| d.doc.replaces).collect();
    let recharge = |n: &Stored, sales: &[Uuid]| {
        n.doc.input.credit_note.as_ref().is_some_and(|c| c.reason_code == "DL8.61.1.B")
            && sales.iter().any(|s| charged.contains(s))
    };
    let mut notes: Vec<(&Stored, Vec<Uuid>)> = docs
        .iter()
        .filter(|n| n.issued() && n.kind == "credit_note" && !n.doc.input.deposit)
        .map(|n| (n, invoices::credits::references(n)))
        .filter(|(n, sales)| !recharge(n, sales))
        .collect();
    notes.sort_by_key(|(n, _)| issued_in_order(n));
    let mut by: HashMap<Uuid, Vec<&Stored>> = HashMap::new();
    for (n, sales) in &notes {
        sales.iter().for_each(|sale| by.entry(*sale).or_default().push(n));
    }
    // Each credited invoice of an order with its credit notes, the last one last.
    let credited: Vec<(&Stored, Vec<&Stored>)> =
        docs.iter().filter(|s| bills_orders(s)).filter_map(|s| Some((s, by.remove(&s.id)?))).collect();
    notes.retain(|(_, sales)| credited.iter().any(|(s, _)| sales.contains(&s.id)));
    // The lines of each credited invoice, with the units and the net no credit note took yet, and what is still asked for
    // those units: other than their net with a discount on the whole invoice, or once a lower price is agreed.
    struct Left<'a> {
        sale: Uuid,
        at: usize,
        line: &'a Line,
        order_line: OrderLine,
        quantity: Decimal,
        net: Decimal,
        asked: Decimal,
    }
    let mut left: Vec<Left> = credited
        .iter()
        .flat_map(|(s, _)| s.doc.input.lines.iter().zip(asked(s)).enumerate().map(|(at, l)| (s.id, at, l)))
        .filter_map(|(sale, at, (line, asked))| {
            let (quantity, net) = (line.quantity, calc::line_amounts(line, line.quantity).2);
            Some(Left { sale, at, line, order_line: line.order_line?, quantity, net, asked })
        })
        .collect();
    let price = |l: &Line| (l.unit_price, l.discount_percent.unwrap_or_default());
    let mut out = Vec::new();
    // Invoices whose goods came back on a line that names none of them.
    let mut unnamed: Vec<Uuid> = Vec::new();
    for (n, sales) in &notes {
        let returned = crate::excise::moves_goods(n);
        for (l, mut value) in n.doc.input.lines.iter().zip(asked(n)).filter(|(l, _)| l.is_supply()) {
            let mut units = l.quantity;
            let plain = value == calc::line_amounts(l, l.quantity).2;
            for sale in sales {
                // A line typed anew credits the services of its VAT category, or takes back goods by their item.
                let same = |x: &Left| match l.order_line {
                    Some(k) => k == x.order_line,
                    None if goods(x.line) => returned && l.item_id.is_some() && l.item_id == x.line.item_id,
                    None => {
                        l.item_id.is_none_or(|i| x.line.item_id == Some(i))
                            && l.tax_category == x.line.tax_category
                            && x.asked > Decimal::ZERO
                    }
                };
                let mut lines: Vec<&mut Left> =
                    left.iter_mut().filter(|x| x.sale == *sale && x.quantity > Decimal::ZERO && same(x)).collect();
                // One order line can be billed on several lines: the one the credit note copied goes first.
                lines.sort_by_key(|x| (x.line.project_id != l.project_id, price(x.line) != price(l)));
                for x in lines {
                    // At the price of the invoice: with no discount or charge on the whole note, or one that leaves what is
                    // asked for these units (to the roundings of a line and its share). A service credited for more than
                    // its units cost comes back by the amount.
                    let (cost, near) = (x.asked * units / x.quantity, Decimal::new(2, 2));
                    let billed = price(l) == price(x.line)
                        && (plain || value + near >= cost && (goods(x.line) || value <= cost + near));
                    let (quantity, net, taken) = if goods(x.line) {
                        // Of more units than this line has, its part; an amount alone goes as far as it reaches.
                        let share = if units > x.quantity { round2(value * x.quantity / units) } else { value };
                        let all = share > Decimal::ZERO && share >= x.asked;
                        let quantity = if returned {
                            units.min(x.quantity)
                        } else if all {
                            x.quantity
                        } else if billed || (share > Decimal::ZERO && value * x.quantity == x.asked * units) {
                            units.min(x.quantity)
                        } else {
                            if units > x.quantity {
                                units -= x.quantity;
                            }
                            (x.asked, value) = (x.asked - share, value - share);
                            continue;
                        };
                        if quantity <= Decimal::ZERO {
                            continue;
                        }
                        let taken = match (quantity < units, all && !billed && !returned) {
                            (true, _) => share,
                            (false, true) => value.min(x.asked),
                            (false, false) => value,
                        };
                        let net = match (quantity == x.quantity, billed && plain) {
                            (true, _) => x.net,
                            (false, true) => taken.min(x.net),
                            (false, false) => round2(x.net * quantity / x.quantity),
                        };
                        (quantity, net, taken)
                    } else {
                        let share = value.min(x.asked);
                        // shortcut: an amount no four-decimal quantity of a large lump sum equals leaves its last part
                        // unbilled on the order; bill by amount if that shows up.
                        let (quantity, net) = if share == x.asked {
                            (x.quantity, x.net)
                        } else if billed {
                            let quantity = units.min(x.quantity);
                            let net = if plain { value } else { round2(x.net * quantity / x.quantity) };
                            (quantity, net.min(x.net))
                        } else if share > Decimal::ZERO {
                            ((x.quantity * share / x.asked).round_dp(4), round2(x.net * share / x.asked))
                        } else {
                            continue;
                        };
                        (quantity, net, share)
                    };
                    if quantity <= Decimal::ZERO {
                        continue;
                    }
                    // What was asked for goods leaves with them, whatever part of it is credited.
                    let rest = round2(x.asked * (x.quantity - quantity) / x.quantity);
                    let left = x.asked - taken;
                    x.asked = if goods(x.line) { rest.min(left) } else { left }.max(Decimal::ZERO);
                    (units, value) = ((units - quantity).max(Decimal::ZERO), (value - taken).max(Decimal::ZERO));
                    (x.quantity, x.net) = (x.quantity - quantity, x.net - net);
                    out.push(Back {
                        by: n.id,
                        sale: *sale,
                        line: x.at,
                        order_line: x.order_line,
                        quantity,
                        net,
                        category: l.tax_category.clone(),
                        lots: l.lots.clone(),
                        returned: returned && goods(x.line),
                    });
                }
            }
            if returned && l.order_line.is_none() && l.item_id.is_none() && value > Decimal::ZERO {
                unnamed.extend(sales);
            }
        }
    }
    // Credited in full whatever the lines say (by amount, in parts): nothing of it is billed any more. An advance it
    // deducted or a retention it left off that no credit note gave back still pays for a part of it.
    for (s, by) in credited {
        let mut rest = left.iter().filter(|x| x.sale == s.id && x.quantity > Decimal::ZERO).peekable();
        let net = |s: &Stored| s.doc.totals().tax_exclusive;
        let own = |n: &&&Stored| n.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id) == Some(s.id);
        let whole = rest.peek().is_some()
            && net(s) > Decimal::ZERO
            && by.iter().map(|n| net(n)).sum::<Decimal>() >= net(s)
            && by.iter().filter(own).map(|n| deducted(n)).sum::<Decimal>() >= deducted(s)
            && invoices::credits::in_full(docs, s.id);
        let Some(last) = by.last().filter(|_| whole) else { continue };
        let rest = rest.filter(|x| !(goods(x.line) && unnamed.contains(&s.id)));
        out.extend(rest.map(|x| Back {
            by: last.id,
            sale: s.id,
            line: x.at,
            order_line: x.order_line,
            quantity: x.quantity,
            net: x.net,
            category: x.line.tax_category.clone(),
            lots: Vec::new(),
            returned: false,
        }));
    }
    out
}

/// The net of order `o`'s lines on invoice `s`, and what credit notes took off it (`back`).
fn billed_net(o: &Order, s: &Stored, back: &[Back]) -> (Decimal, Decimal) {
    let lines = s.doc.input.lines.iter().filter(|l| l.order_line.is_some_and(|k| k.id == o.id));
    let given = back.iter().filter(|b| b.sale == s.id && b.order_line.id == o.id);
    (lines.map(|l| calc::line_amounts(l, l.quantity).2).sum(), given.map(|b| b.net).sum())
}

/// Delivered units of one order (or note) line.
struct Delivered {
    date: Date,
    note: Uuid,
    line: u32,
    quantity: Decimal,
    /// When the delivery was recorded.
    recorded: Option<OffsetDateTime>,
}

/// What left on delivery notes, per order line, the earliest first.
fn deliveries(notes: &[Note]) -> HashMap<OrderLine, Vec<Delivered>> {
    let mut out: HashMap<OrderLine, Vec<Delivered>> = HashMap::new();
    for n in notes.iter().filter(|n| n.status == "delivered") {
        let Some(date) = n.date() else { continue };
        let recorded = moment(&n.doc.delivered_at);
        for (i, l) in n.doc.lines.iter().enumerate() {
            let d = Delivered { date, note: n.id, line: i as u32, quantity: l.quantity, recorded };
            out.entry(n.key(i, l)).or_default().push(d);
        }
    }
    out.values_mut().for_each(|list| list.sort_by_key(|d| (d.date, d.note, d.line)));
    out
}

fn moment(s: &Option<String>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(s.as_deref()?, &time::format_description::well_known::Rfc3339).ok()
}

/// Units billed so far of each delivered line: `(note, line index)`.
type Taken = HashMap<(Uuid, u32), Decimal>;

/// Takes `want` units of the deliveries of `order_line`, the earliest first, that `taken` leaves.
fn take_deliveries<'a>(
    list: impl Iterator<Item = &'a Delivered>,
    order_line: OrderLine,
    want: &mut Decimal,
    taken: &mut Taken,
) -> Vec<BilledDelivery> {
    let mut out = Vec::new();
    for d in list {
        let before = taken.entry((d.note, d.line)).or_default();
        let quantity = (d.quantity - *before).min(*want);
        if quantity > Decimal::ZERO {
            out.push(BilledDelivery { order_line, note: d.note, line: d.line, quantity, from: None });
            *before += quantity;
            *want -= quantity;
        }
    }
    out
}

fn bills_orders(s: &Stored) -> bool {
    s.issued()
        && s.kind == "invoice"
        && s.doc.input.debit_note.is_none()
        && s.doc.input.lines.iter().any(|l| l.order_line.is_some())
}

/// The deliveries each issued invoice bills, with the index of its line, set when it was issued
/// (`InvoiceDoc::billed_deliveries`). The invoices issued before they were kept come before every other: they took the
/// earliest deliveries recorded by then, in the order they were issued.
fn billed(notes: &[Note], invoices: &[Stored]) -> Vec<(Uuid, usize, BilledDelivery)> {
    let mut out: Vec<(Uuid, usize, BilledDelivery)> = Vec::new();
    let mut taken = Taken::new();
    let (kept, mut older): (Vec<&Stored>, Vec<&Stored>) =
        invoices.iter().filter(|s| bills_orders(s)).partition(|s| !s.doc.billed_deliveries.is_empty());
    let delivered = if older.is_empty() { HashMap::new() } else { deliveries(notes) };
    older.sort_by_key(|s| (&s.doc.issued_at, s.created_at, s.id));
    let mut short: Vec<(Uuid, usize, OrderLine, Decimal)> = Vec::new();
    for s in older {
        let issued = moment(&s.doc.issued_at);
        let known = |d: &&Delivered| d.recorded.zip(issued).is_none_or(|(recorded, issued)| recorded <= issued);
        for (i, l) in s.doc.input.lines.iter().enumerate() {
            let Some((k, list)) = l.order_line.and_then(|k| Some((k, delivered.get(&k)?))) else { continue };
            let mut want = l.quantity;
            let parts = take_deliveries(list.iter().filter(known), k, &mut want, &mut taken);
            out.extend(parts.into_iter().map(|b| (s.id, i, b)));
            short.push((s.id, i, k, want));
        }
    }
    for s in kept {
        // An invoice can bill an order line on several of its own, each its own part of the deliveries, in their order.
        let mut placed: HashMap<OrderLine, Decimal> = HashMap::new();
        for b in &s.doc.billed_deliveries {
            let at = placed.entry(b.order_line).or_default();
            let mut end = Decimal::ZERO;
            let line = s.doc.input.lines.iter().position(|l| {
                end += if l.order_line == Some(b.order_line) { l.quantity } else { Decimal::ZERO };
                *at < end
            });
            *at += b.quantity;
            *taken.entry((b.note, b.line)).or_default() += b.quantity;
            out.push((s.id, line.unwrap_or_default(), *b));
        }
    }
    // What was not recorded in time for the older ones: deliveries no other invoice names.
    for (sale, line, k, mut want) in short {
        let parts = take_deliveries(delivered.get(&k).into_iter().flatten(), k, &mut want, &mut taken);
        out.extend(parts.into_iter().map(|b| (sale, line, b)));
    }
    out
}

/// Units of a delivered line, one after the other: the invoice that last billed them (`None`: never billed) with the
/// index of its line, and whether they wait for one, not billed yet or given back.
#[derive(Clone, Debug, Default)]
struct Run {
    quantity: Decimal,
    sale: Option<Uuid>,
    line: usize,
    open: bool,
    /// Came back to stock.
    returned: bool,
    /// Their batch or serial.
    lot: Option<String>,
}

/// Per delivered line: `(note, line index)`.
type Runs = HashMap<(Uuid, u32), Vec<Run>>;

/// Makes up to `want` units of the runs that `fits` (the first of them, or the last) what `to` says.
fn mark(runs: &mut Vec<Run>, want: &mut Decimal, last: bool, fits: impl Fn(&Run) -> bool, to: impl Fn(Run) -> Run) {
    if last {
        runs.reverse();
    }
    let mut out = Vec::new();
    for r in runs.drain(..) {
        let part = if fits(&r) { r.quantity.min(*want) } else { Decimal::ZERO };
        *want -= part;
        out.push(to(Run { quantity: part, ..r.clone() }));
        out.push(Run { quantity: r.quantity - part, ..r });
    }
    out.retain(|r| r.quantity > Decimal::ZERO);
    if last {
        out.reverse();
    }
    *runs = out;
}

/// Takes the units after the first `from` out of `runs`.
fn after(runs: &mut Vec<Run>, mut from: Decimal) -> Vec<Run> {
    let mut out = Vec::new();
    for r in std::mem::take(runs) {
        let before = r.quantity.min(from);
        from -= before;
        runs.push(Run { quantity: before, ..r.clone() });
        out.push(Run { quantity: r.quantity - before, ..r });
    }
    runs.retain(|r| r.quantity > Decimal::ZERO);
    out.retain(|r| r.quantity > Decimal::ZERO);
    out
}

/// What became of every delivered unit: billed by invoices, given back or returned by credit notes, in the order those
/// were issued.
fn runs(notes: &[Note], invoices: &[Stored]) -> Runs {
    let mut out: Runs = HashMap::new();
    for n in notes.iter().filter(|n| n.status == "delivered") {
        for (i, l) in n.doc.lines.iter().enumerate() {
            let named = l.lots.iter().map(|x| (x.quantity, x.lot.clone()));
            let units = named.chain([(l.quantity - LotLine::total(&l.lots), None)]);
            let units = units.filter(|(quantity, _)| *quantity > Decimal::ZERO);
            let units = units.map(|(quantity, lot)| Run { quantity, lot, open: true, ..Default::default() });
            out.insert((n.id, i as u32), units.collect());
        }
    }
    let mut sales: HashMap<Uuid, Vec<(usize, BilledDelivery)>> = HashMap::new();
    for (sale, line, b) in billed(notes, invoices) {
        sales.entry(sale).or_default().push((line, b));
    }
    let back = credited(invoices);
    let mut docs: Vec<&Stored> =
        invoices.iter().filter(|s| sales.contains_key(&s.id) || back.iter().any(|b| b.by == s.id)).collect();
    docs.sort_by_key(|s| issued_in_order(s));
    for s in docs {
        for (line, b) in sales.get(&s.id).into_iter().flatten() {
            if let Some(units) = out.get_mut(&(b.note, b.line)) {
                let billed = |r: Run| Run { sale: Some(s.id), line: *line, open: false, ..r };
                let (mut want, mut own) = (b.quantity, after(units, b.from.unwrap_or_default()));
                mark(&mut own, &mut want, false, |r| r.open, billed);
                units.append(&mut own);
                mark(units, &mut want, false, |r| r.open, billed);
            }
        }
        for b in back.iter().filter(|b| b.by == s.id) {
            let mut left = b.quantity;
            // The batches and serials the note names, then the last units of the line it credits, then of the invoice.
            let named = b.lots.iter().filter(|x| x.lot.is_some()).map(|x| (Some(x), false));
            for (lot, own) in named.chain([(None, true), (None, false)]) {
                let asked = lot.map_or(left, |x| x.quantity.min(left));
                let mut want = asked;
                let fits = |r: &Run| {
                    !r.open
                        && !r.returned
                        && r.sale == Some(b.sale)
                        && (!own || r.line == b.line)
                        && lot.is_none_or(|x| x.lot == r.lot)
                };
                let parts = sales.get(&b.sale).into_iter().flatten().filter(|(_, p)| p.order_line == b.order_line);
                for (_, p) in parts.rev() {
                    if let Some(units) = out.get_mut(&(p.note, p.line)) {
                        mark(units, &mut want, true, fits, |r| Run { open: !b.returned, returned: b.returned, ..r });
                    }
                }
                left -= asked - want;
            }
        }
    }
    // One run for units alike.
    for units in out.values_mut() {
        units.dedup_by(|next, r| {
            let same = (next.sale, next.line, next.open) == (r.sale, r.line, r.open);
            r.quantity += if same { next.quantity } else { Decimal::ZERO };
            same
        });
    }
    out
}

/// Units of a delivered line that wait for an invoice.
#[derive(Clone, Debug, PartialEq)]
struct Waiting {
    date: Date,
    note: Uuid,
    line: usize,
    quantity: Decimal,
    /// The units of the line before them.
    from: Decimal,
    /// An invoice billed them and a credit note gave them back.
    again: bool,
}

/// What each delivery of one line still waits to be invoiced for when `drafted` units are matched to them: those given
/// back first, then the earliest deliveries.
fn waiting(mut deliveries: Vec<Waiting>, drafted: Decimal) -> Vec<Waiting> {
    deliveries.sort_by_key(|w| (!w.again, w.date, w.note, w.line, w.from));
    let mut left = drafted.max(Decimal::ZERO);
    for w in &mut deliveries {
        let used = left.min(w.quantity);
        left -= used;
        (w.quantity, w.from) = (w.quantity - used, w.from + used);
    }
    deliveries.retain(|w| w.quantity > Decimal::ZERO);
    deliveries
}

/// The delivered units one invoice bills: those of the earliest delivery day, or all that credit notes gave back.
struct Group {
    /// The delivery day (of units given back, the latest).
    day: Date,
    again: bool,
    waiting: Vec<(OrderLine, Waiting)>,
}

/// Everything the order views read, loaded once per request.
struct Book {
    orders: Vec<Order>,
    notes: Vec<Note>,
    invoices: Vec<Stored>,
    customers: HashMap<Uuid, Customer>,
    tally: HashMap<OrderLine, Tally>,
    runs: Runs,
}

impl Book {
    async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Book> {
        let (orders, notes, invoices) =
            (load_orders(st, ctx).await?, load_notes(st, ctx).await?, invoices::load_all(st, ctx).await?);
        let (tally, runs) = (tallies(&notes, &invoices, None), runs(&notes, &invoices));
        Ok(Book { orders, notes, invoices, customers: invoices::customer_map(st, ctx).await?, tally, runs })
    }

    fn tally(&self, k: OrderLine) -> Tally {
        self.tally.get(&k).copied().unwrap_or_default()
    }

    fn order(&self, id: Uuid) -> Option<&Order> {
        self.orders.iter().find(|o| o.id == id)
    }

    fn note_customer<'a>(&'a self, n: &'a Note) -> Option<&'a Customer> {
        n.doc.customer.as_ref().or_else(|| n.doc.customer_id.and_then(|c| self.customers.get(&c)))
    }

    /// Units issued invoices bill of a note's line.
    fn invoiced(&self, note: Uuid, line: usize) -> Decimal {
        self.runs.get(&(note, line as u32)).into_iter().flatten().filter(|r| !r.open).map(|r| r.quantity).sum()
    }

    /// Delivered quantities not yet on an issued invoice (`with_drafts`: nor on a draft, which takes the first that wait):
    /// those a credit note gave back, then the others, the earliest delivery first.
    fn waiting(&self, with_drafts: bool) -> Vec<Waiting> {
        let mut out = Vec::new();
        for (k, list) in deliveries(&self.notes) {
            let mut open: Vec<Waiting> = Vec::new();
            for d in list {
                let mut from = Decimal::ZERO;
                for r in self.runs.get(&(d.note, d.line)).into_iter().flatten() {
                    let (line, again) = (d.line as usize, r.sale.is_some());
                    if r.open {
                        open.push(Waiting { date: d.date, note: d.note, line, quantity: r.quantity, from, again });
                    }
                    from += r.quantity;
                }
            }
            out.extend(waiting(open, if with_drafts { self.tally(k).drafted } else { Decimal::ZERO }));
        }
        out.sort_by_key(|w| (!w.again, w.date, w.note, w.line, w.from));
        out
    }

    /// The delivered units of the order lines `wanted` that one invoice bills next, and how many of each (none of a line
    /// that waits for another invoice). One invoice has only one tax point (Art. 25), so later delivery days remain
    /// available to the next invoice, even for the same order line. Units a credit note gave back were taxed on their
    /// delivery day already: their new invoice is taxed on its own day, as the credit note was, and comes first unless the
    /// invoice names the earliest other delivery day as its date of supply (`supply`).
    fn next_group(
        &self,
        wanted: &[OrderLine],
        with_drafts: bool,
        supply: Option<Date>,
    ) -> (Option<Group>, HashMap<OrderLine, Decimal>) {
        let notes: HashMap<_, _> = self.notes.iter().map(|n| (n.id, n)).collect();
        let key = |w: &Waiting| notes[&w.note].key(w.line, &notes[&w.note].doc.lines[w.line]);
        let mut all: Vec<(OrderLine, Waiting)> =
            self.waiting(with_drafts).into_iter().map(|w| (key(&w), w)).filter(|(k, _)| wanted.contains(k)).collect();
        let mut quantities: HashMap<_, _> = all.iter().map(|(k, _)| (*k, Decimal::ZERO)).collect();
        let first = |again: bool| all.iter().filter(move |(_, w)| w.again == again).map(|(_, w)| w.date);
        let (new, back) = (first(false).min(), first(true).max());
        let named = supply.is_some() && supply == new;
        let Some((day, again)) = back.filter(|_| !named).map(|d| (d, true)).or(new.map(|d| (d, false))) else {
            return (None, quantities);
        };
        all.retain(|(_, w)| w.again == again && (again || w.date == day));
        for (k, w) in &all {
            *quantities.entry(*k).or_default() += w.quantity;
        }
        (Some(Group { day, again, waiting: all }), quantities)
    }

    /// A delivered note's invoicing: how much of it, the deadline of what is left and whether it passed.
    fn note_state(&self, n: &Note, waiting: &[Waiting]) -> (&'static str, Option<Date>) {
        if n.status != "delivered" {
            return ("none", None);
        }
        let total: Decimal = n.doc.lines.iter().map(|l| l.quantity).sum();
        let left: Decimal = waiting.iter().filter(|w| w.note == n.id).map(|w| w.quantity).sum();
        let due = n.date().filter(|_| left > Decimal::ZERO).map(|d| deadline(d, consumer(self.note_customer(n))));
        (fill(total - left, total), due)
    }
}

/// Per order line: ordered, delivered, invoiced (issued), on drafts, still to deliver and to invoice.
fn progress(o: &Order, b: &Book) -> Vec<Value> {
    o.doc
        .input
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let t = b.tally(o.key(i));
            let g = goods(l);
            let to_deliver = if g { (l.quantity - t.delivered).max(Decimal::ZERO) } else { Decimal::ZERO };
            let base = if g { t.delivered } else { l.quantity };
            json!({ "line": i, "goods": g, "ordered": l.quantity, "delivered": t.delivered, "invoiced": t.invoiced,
                    "drafted": t.drafted, "to_deliver": to_deliver, "on_hand": null, // set for catalogue items
                    "to_invoice": (base - t.invoiced - t.drafted).max(Decimal::ZERO) })
        })
        .collect()
}

/// How far an order is: delivered (goods; `None` with services only), invoiced, something to invoice now.
fn order_state(o: &Order, b: &Book) -> (Option<&'static str>, &'static str, bool) {
    let (mut ordered_goods, mut delivered, mut ordered, mut invoiced, mut to_invoice) =
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, false);
    for (i, l) in o.doc.input.lines.iter().enumerate() {
        let t = b.tally(o.key(i));
        if goods(l) {
            ordered_goods += l.quantity;
            delivered += t.delivered.min(l.quantity);
        }
        ordered += l.quantity;
        invoiced += t.invoiced.min(l.quantity);
        let base = if goods(l) { t.delivered } else { l.quantity };
        to_invoice |= base > t.invoiced + t.drafted;
    }
    let shipped = (!ordered_goods.is_zero()).then(|| fill(delivered, ordered_goods));
    (shipped, fill(invoiced, ordered), to_invoice && o.open())
}

/// The earliest invoice deadline of an order's delivered goods still to invoice.
fn order_deadline(o: &Order, b: &Book, waiting: &[Waiting]) -> Option<Date> {
    let c = consumer(o.customer(&b.customers));
    waiting
        .iter()
        .filter(|w| b.notes.iter().any(|n| n.id == w.note && n.order_id == Some(o.id)))
        .map(|w| deadline(w.date, c))
        .min()
}

// ---------------------------------------------------------------------------
// Stock: deliveries move it, open orders reserve it
// ---------------------------------------------------------------------------

/// Goods that left stock on delivery notes, for the valuation (`items::valuations_at`): a sale at the note's
/// location on its date, with the batches, serials and bins it froze; a kit issues its components, as an
/// invoice does.
pub async fn delivery_events(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Event)>> {
    let mut out = Vec::new();
    for n in load_notes(st, ctx).await?.into_iter().filter(|n| n.status == "delivered") {
        let (Some(date), Some(location)) = (n.date(), n.doc.location_id) else { continue };
        let event = |quantity: Decimal, lots: Vec<LotLine>, dims: &crate::dimensions::Dims| Event {
            date,
            kind: EventKind::Delivery,
            quantity,
            unit_cost: None,
            written_to: None,
            location,
            source_id: n.id,
            reference: n.number.clone(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            dims: dims.clone(),
            lots,
        };
        for l in &n.doc.lines {
            let Some(item) = l.item_id else { continue };
            for c in &l.components {
                out.push((c.item_id, event(-l.quantity * c.quantity, Vec::new(), &l.dims)));
            }
            out.push((item, event(-l.quantity, l.lots.clone(), &l.dims)));
        }
    }
    Ok(out)
}

/// The units [`delivery_events`] takes out for each project, as `(note, item, project, units)`: those an invoice bills
/// belong to the project of its line, the others (and those of a line without one) to their order's.
pub(crate) async fn delivered_projects(
    st: &AppState,
    ctx: &CompanyCtx,
    invoices: &[Stored],
) -> AppResult<Vec<(Uuid, Uuid, Option<Uuid>, Decimal)>> {
    let notes: Vec<Note> = load_notes(st, ctx).await?.into_iter().filter(|n| n.status == "delivered").collect();
    if notes.is_empty() {
        return Ok(Vec::new());
    }
    let orders: HashMap<Uuid, Order> = load_orders(st, ctx).await?.into_iter().map(|o| (o.id, o)).collect();
    let sales: HashMap<Uuid, &Stored> = invoices.iter().map(|s| (s.id, s)).collect();
    let runs = runs(&notes, invoices);
    let mut out = Vec::new();
    for n in &notes {
        for (i, l) in n.doc.lines.iter().enumerate() {
            let Some(item) = l.item_id else { continue };
            let key = n.key(i, l);
            let ordered = (|| orders.get(&key.id)?.doc.input.lines.get(key.line as usize)?.project_id)();
            // Billed again after a credit note, units belong to the last invoice alone.
            for r in runs.get(&(n.id, i as u32)).into_iter().flatten() {
                let billed = (|| sales.get(&r.sale?)?.doc.input.lines.get(r.line)?.project_id)();
                let project = billed.or(ordered);
                out.extend(l.components.iter().map(|c| (n.id, c.item_id, project, r.quantity * c.quantity)));
                out.push((n.id, item, project, r.quantity));
            }
        }
    }
    Ok(out)
}

/// Units confirmed orders still have to deliver, reserved for them at the location the order ships from (the main one when
/// it names none).
pub async fn reserved(st: &AppState, ctx: &CompanyCtx) -> AppResult<crate::items::Units> {
    let orders: Vec<Order> = load_orders(st, ctx).await?.into_iter().filter(|o| o.status == "confirmed").collect();
    if orders.is_empty() {
        return Ok(HashMap::new());
    }
    let tally = tallies(&load_notes(st, ctx).await?, &[], None);
    let catalogue = crate::items::load_items(st, ctx).await?;
    let main = crate::inventory::main_location(&crate::inventory::load_locations(st, ctx).await?);
    let mut out = crate::items::Units::new();
    for o in &orders {
        let from = o.doc.input.location_id.unwrap_or(main);
        for (i, l) in o.doc.input.lines.iter().enumerate() {
            let Some(item) = l.item_id.filter(|_| goods(l)) else { continue };
            let delivered = tally.get(&o.key(i)).map(|t| t.delivered).unwrap_or_default();
            let left = (l.quantity - delivered).max(Decimal::ZERO);
            // A kit holds no stock: its delivery will issue the components.
            match catalogue.iter().find(|x| x.id == item).filter(|x| x.data.is_kit()) {
                Some(kit) => {
                    let parts = &kit.data.components;
                    parts.iter().for_each(|c| *out.entry((c.item_id, from)).or_default() += left * c.quantity)
                }
                None => *out.entry((item, from)).or_default() += left,
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Deposits
// ---------------------------------------------------------------------------

/// What is left to deduct of each issued deposit, per tax category (excl. VAT, in its currency): its lines,
/// less its issued credit notes, less what invoices deduct (drafts too, so two drafts never deduct the same
/// advance), plus what issued credit notes of those invoices gave back. `skip`: an invoice left out.
fn deposits_left(docs: &[Stored], skip: Option<Uuid>) -> HashMap<Uuid, BTreeMap<String, Decimal>> {
    let deposits: HashMap<Uuid, &Stored> =
        docs.iter().filter(|s| s.issued() && s.kind == "invoice" && s.doc.input.deposit).map(|s| (s.id, s)).collect();
    let mut out: HashMap<Uuid, BTreeMap<String, Decimal>> = deposits.keys().map(|id| (*id, BTreeMap::new())).collect();
    for s in docs.iter().filter(|s| Some(s.id) != skip) {
        let credit = s.kind == "credit_note";
        if credit && !s.issued() {
            continue;
        }
        let sign = if credit { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let own = if s.doc.input.deposit && s.issued() {
            if credit { s.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id) } else { Some(s.id) }
        } else {
            None
        };
        let t = s.doc.totals();
        for (l, lt) in s.doc.input.lines.iter().zip(&t.lines) {
            let Some(d) = l.deposit_id.or(own) else { continue };
            if let Some(m) = out.get_mut(&d) {
                *m.entry(l.tax_category.clone()).or_default() += sign * lt.net;
            }
        }
    }
    // What a bill inside a VAT group deducted, out of scope, comes off the categories the advance was taxed in.
    for left in out.values_mut() {
        let Some(mut over) = left.get("O").map(|o| -*o).filter(|over| *over > Decimal::ZERO) else { continue };
        left.remove("O");
        for x in left.values_mut().filter(|x| **x > Decimal::ZERO) {
            let taken = over.min(*x);
            (*x, over) = (*x - taken, over - taken);
        }
    }
    out
}

/// The advances asked on an order so far (excl. VAT, in its currency): its deposit invoices, drafts too when `drafts`,
/// less their issued credit notes. `skip`: an invoice left out.
fn advanced(docs: &[Stored], o: &Order, drafts: bool, skip: Option<Uuid>) -> Decimal {
    let net = |s: &Stored| s.doc.totals().breakdown.iter().map(|b| b.taxable).sum::<Decimal>();
    let deposits: Vec<&Stored> = docs
        .iter()
        .filter(|s| {
            s.kind == "invoice"
                && s.doc.input.deposit
                && s.doc.input.sales_order_id == Some(o.id)
                && s.doc.input.currency == o.doc.input.currency
                && (drafts || s.issued())
                && Some(s.id) != skip
        })
        .collect();
    let credited = docs.iter().filter(|s| {
        let original = s.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id);
        s.kind == "credit_note" && s.issued() && deposits.iter().any(|d| Some(d.id) == original)
    });
    deposits.iter().map(|s| net(s)).sum::<Decimal>() - credited.map(net).sum::<Decimal>()
}

/// The order's net, which all its advances together come to at most.
fn net_of(o: &Order) -> Decimal {
    o.totals().breakdown.iter().map(|b| b.taxable).sum()
}

/// The deduction line for what is left of a deposit in one tax category.
fn deduction(dep: &Stored, category: &str, amount: Decimal) -> Line {
    let source = dep.doc.input.lines.iter().find(|l| l.tax_category == category);
    Line {
        description: format!(
            "Less advance payment, tax invoice {} of {}",
            dep.number.clone().unwrap_or_default(),
            dep.doc.input.issue_date
        ),
        item_type: "S".into(),
        quantity: Decimal::NEGATIVE_ONE,
        unit_code: "C62".into(),
        unit_price: amount,
        tax_category: category.into(),
        exemption_code: source.and_then(|l| l.exemption_code.clone()),
        deposit_id: Some(dep.id),
        ..Default::default()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DepositIn {
    /// Share of the order's net (excl. VAT), 0–100.
    pub percent: Option<Decimal>,
    /// Or an amount excl. VAT in the order's currency, split over its tax categories in proportion.
    pub amount: Option<Decimal>,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

/// A fixed amount is split without spending more than remains; the last category takes the rounding.
fn deposit_amounts(parts: &[&calc::Breakdown], share: Decimal, requested: Option<Decimal>) -> Vec<Decimal> {
    let mut given = Decimal::ZERO;
    parts
        .iter()
        .enumerate()
        .map(|(k, b)| {
            let amount = match requested {
                Some(a) if k + 1 == parts.len() => a - given,
                Some(a) => round2(b.taxable * share).min(a - given),
                None => round2(b.taxable * share),
            };
            given += amount;
            amount
        })
        .collect()
}

/// A draft tax invoice for an advance on an order (Decree-Law Art. 25(7)): one line per tax category of the
/// order, in proportion to its net. Issuing it is the date of supply of the advance.
pub async fn request_deposit(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: DepositIn) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let currency = load_order(st, ctx, id).await?.doc.input.currency;
    crate::fx::warm(st, ctx, &currency, [invoices::today()]).await;
    // Under the order's lock: an edit or a cancellation committed meanwhile is seen, and waits for this draft.
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &[id]).await?;
    let o = load_order(st, ctx, id).await?;
    v::check_seen(v::version(&req.updated_at)?, o.updated_at)?;
    if !["draft", "confirmed"].contains(&o.status.as_str()) {
        return Err(AppError::conflict("status", "Advances are asked on draft or confirmed orders"));
    }
    let i = &o.doc.input;
    // Margin-scheme and agent sales have no VAT of their own on the price; reverse charge lines no tax for us
    // to charge on an advance: none of them is deposit-shaped.
    if i.margin() || i.agent() || i.lines.iter().any(|l| !["S", "Z", "E", "O"].contains(&l.tax_category.as_str())) {
        return Err(AppError::conflict(
            "deposit_unsupported",
            "Advances are not supported on margin-scheme, agent or reverse-charge orders",
        ));
    }
    let t = o.totals();
    let net = net_of(&o);
    let mut e = Errors::default();
    let share = match (req.percent, req.amount) {
        (Some(p), None) if p > Decimal::ZERO && p <= Decimal::ONE_HUNDRED => p / Decimal::ONE_HUNDRED,
        (None, Some(a)) if a > Decimal::ZERO && a <= net && !net.is_zero() => a / net,
        (Some(_), None) => {
            e.add("percent", "out_of_range");
            Decimal::ZERO
        }
        (None, Some(_)) => {
            e.add("amount", "out_of_range");
            Decimal::ZERO
        }
        _ => {
            e.add("percent", "required");
            Decimal::ZERO
        }
    };
    e.finish()?;
    let parts: Vec<&calc::Breakdown> = t.breakdown.iter().filter(|b| b.taxable > Decimal::ZERO).collect();
    // All the advances of an order together come to its value at most.
    let room = net - advanced(&invoices::load_all(st, ctx).await?, &o, true, None);
    let mut amounts = deposit_amounts(&parts, share, req.amount);
    let over = amounts.iter().sum::<Decimal>() - room;
    if over > Decimal::ZERO {
        // Percentages that make up the whole may round a fils over in each category: the last one takes what is left.
        if req.percent.is_none() || room <= Decimal::ZERO || over > Decimal::new(parts.len() as i64, 2) {
            return Err(AppError::field(if req.percent.is_some() { "percent" } else { "amount" }, "exceeds_order"));
        }
        amounts = deposit_amounts(&parts, share, Some(room));
    }
    let mut lines = Vec::new();
    for (b, amount) in parts.iter().zip(amounts) {
        let source = i.lines.iter().find(|l| l.tax_category == b.category);
        lines.push(Line {
            description: format!("Advance payment for sales order {}", o.number),
            item_type: "S".into(), // a payment on account: no goods handed over, so no customs code applies
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: amount,
            tax_category: b.category.clone(),
            exemption_code: source.and_then(|l| l.exemption_code.clone()),
            ..Default::default()
        });
    }
    let input = InvoiceInput {
        kind: "invoice".into(),
        customer_id: i.customer_id,
        issue_date: invoices::today().to_string(),
        currency: i.currency.clone(),
        exchange_rate: i.exchange_rate,
        transaction_flags: i.transaction_flags.clone(),
        purchase_order: i.purchase_order.clone(),
        buyer_reference: i.buyer_reference.clone(),
        payment_means: i.payment_means.clone(),
        lines,
        sales_order_id: Some(o.id),
        deposit: true,
        ..Default::default()
    };
    let inv = invoices::insert_generated(st, ctx, &mut tx, input, o.rate_date()).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv, "kind": "invoice", "sales_order_id": id }))
        .await;
    ctx.audit(&st.db, "sales_order.deposit_requested", json!({ "sales_order_id": o.id, "invoice_id": inv })).await;
    crate::rules::emit(st, ctx.id, "invoice", inv, "created", &[], &[]).await;
    invoices::load(st, ctx, inv).await
}

// ---------------------------------------------------------------------------
// Invoices that bill orders: drafts and the check on issue
// ---------------------------------------------------------------------------

/// Units `[skip, skip + take)` of a delivered line whose lots are listed in order (units without one last).
fn slice(lots: &[LotLine], skip: Decimal, take: Decimal) -> Vec<LotLine> {
    let mut at = Decimal::ZERO;
    let mut out = Vec::new();
    for l in lots {
        let (a, b) = (at.max(skip), (at + l.quantity).min(skip + take));
        at += l.quantity;
        if a < b {
            out.push(LotLine { quantity: b - a, ..l.clone() });
        }
    }
    out
}

/// Which goods an invoice billed: (invoice, delivery, product, units).
pub(crate) async fn billed_deliveries(
    st: &AppState,
    ctx: &CompanyCtx,
    invoices: &[Stored],
) -> AppResult<Vec<(Uuid, Uuid, Uuid, Decimal)>> {
    if !invoices.iter().any(bills_orders) {
        return Ok(Vec::new());
    }
    let notes = load_notes(st, ctx).await?;
    let item = |b: &BilledDelivery| {
        notes.iter().find(|n| n.id == b.note).and_then(|n| n.doc.lines.get(b.line as usize)).and_then(|l| l.item_id)
    };
    Ok(billed(&notes, invoices).iter().filter_map(|(s, _, b)| Some((*s, b.note, item(b)?, b.quantity))).collect())
}

/// The billed units' batches, serials, bins, kit components and locations; each part with the units of its delivered
/// line before it.
fn delivered_units(
    notes: &[Note],
    parts: &[(BilledDelivery, Decimal)],
) -> (Vec<LotLine>, Vec<invoices::KitDelivery>, Vec<Uuid>) {
    let (mut lots, mut components, mut places): (Vec<LotLine>, Vec<invoices::KitDelivery>, Vec<Uuid>) =
        Default::default();
    for (b, before) in parts {
        let Some(n) = notes.iter().find(|n| n.id == b.note) else { continue };
        let Some(l) = n.doc.lines.get(b.line as usize) else { continue };
        for x in slice(&l.lots, *before, b.quantity) {
            match lots.iter_mut().find(|m| m.lot == x.lot && m.bin == x.bin) {
                Some(m) => m.quantity += x.quantity,
                None => lots.push(x),
            }
        }
        invoices::KitDelivery::add(&mut components, b.quantity, &l.components);
        if let Some(p) = n.doc.location_id.filter(|p| !places.contains(p)) {
            places.push(p);
        }
    }
    (lots, components, places)
}

/// Checks an invoice being issued against what it bills (in the issuing transaction): ordered lines within
/// what is delivered (goods) or ordered (services) and not on another invoice, advances within what is left
/// of their deposit and no tax category below zero. Orders and deposits are locked meanwhile. Lines of
/// delivered goods take the batches, serials and kit components that left with them (they move no stock
/// again; a credit note copies them and takes the same units back), and an invoice with no location takes
/// the one they left from.
pub async fn check_invoice(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    s: &mut Stored,
) -> AppResult<()> {
    if s.kind == "credit_note" {
        return check_credit(st, ctx, tx, s).await;
    }
    if let Some(id) = s.doc.input.sales_order_id.filter(|_| s.kind == "invoice" && s.doc.input.deposit) {
        lock(tx, ctx, &[id]).await?;
        let orders = load_orders(st, ctx).await?;
        let order = orders.iter().find(|o| o.id == id);
        if order.is_some_and(|o| o.status == "cancelled") {
            return Err(AppError::conflict("order_cancelled", "Its sales order is cancelled: delete this draft"));
        }
        if let Some(o) = order {
            if o.doc.input.currency != s.doc.input.currency {
                return Err(AppError::field("currency", "order_currency"));
            }
            let net = |t: &Totals| t.breakdown.iter().map(|b| b.taxable).sum::<Decimal>();
            let others = advanced(&invoices::load_all(st, ctx).await?, o, false, Some(s.id));
            if others + net(&s.doc.totals()) > net(&o.totals()) {
                return Err(AppError::field("lines.0.unit_price", "exceeds_order"));
            }
        }
    }
    let lines = &s.doc.input.lines;
    if s.kind != "invoice" || !lines.iter().any(|l| l.order_line.is_some() || l.deposit_id.is_some()) {
        return Ok(());
    }
    let mut ids: Vec<Uuid> = lines.iter().filter_map(|l| l.order_line.map(|k| k.id)).collect();
    ids.extend(s.doc.input.sales_order_id);
    ids.sort();
    ids.dedup();
    lock(tx, ctx, &ids).await?;
    lock_invoices(tx, ctx, &lines.iter().filter_map(|l| l.deposit_id).collect::<Vec<_>>()).await?;
    let book = Book::load(st, ctx).await?;
    if let Some(o) = s.doc.input.sales_order_id.and_then(|o| book.order(o)) {
        settle_retention(s, o, &book.invoices);
    }
    let lines = &s.doc.input.lines;
    let tally = tallies(&book.notes, &book.invoices, Some(s.id));
    let mut e = Errors::default();
    let on = invoices::supplied_on(s);
    let named = on.filter(|_| s.doc.input.supply_date.is_some() || s.late_supply_date().is_some());
    let wanted: Vec<OrderLine> = lines.iter().filter_map(|l| l.order_line).collect();
    let (group, quantities) = book.next_group(&wanted, false, named);
    if group
        .as_ref()
        .is_some_and(|g| if g.again { crate::filings::tax_date(s) < Some(g.day) } else { on != Some(g.day) })
    {
        e.add("supply_date", "out_of_range");
    }
    let mut billed: HashMap<OrderLine, Decimal> = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(k) = l.order_line else { continue };
        *billed.entry(k).or_default() += l.quantity;
        let t = tally.get(&k).copied().unwrap_or_default();
        let limit = if let Some(o) = book.order(k.id) {
            let Some(ol) = o
                .doc
                .input
                .lines
                .get(k.line as usize)
                .filter(|_| o.open() && o.doc.input.customer_id == s.doc.input.customer_id)
            else {
                e.add(format!("lines.{i}.order_line"), "invalid");
                continue;
            };
            // The line moves no stock: it must bill the item that left (or the service ordered), no other.
            if ol.item_id != l.item_id {
                e.add(format!("lines.{i}.item_id"), "invalid");
                continue;
            }
            if goods(ol) { t.delivered } else { ol.quantity }
        } else if let Some(n) = book.notes.iter().find(|n| n.id == k.id && n.order_id.is_none()) {
            if n.status != "delivered"
                || n.doc.customer_id != s.doc.input.customer_id
                || n.doc.lines.len() <= k.line as usize
            {
                e.add(format!("lines.{i}.order_line"), "invalid");
                continue;
            }
            if n.doc.lines[k.line as usize].item_id != l.item_id {
                e.add(format!("lines.{i}.item_id"), "invalid");
                continue;
            }
            t.delivered
        } else {
            e.add(format!("lines.{i}.order_line"), "invalid");
            continue;
        };
        if billed[&k] > limit - t.invoiced - t.drafted || quantities.get(&k).is_some_and(|q| billed[&k] > *q) {
            e.add(format!("lines.{i}.quantity"), "out_of_range");
        }
    }
    let left = deposits_left(&book.invoices, Some(s.id));
    let t = s.doc.totals();
    let mut deducted: HashMap<(Uuid, String), Decimal> = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(d) = l.deposit_id else { continue };
        if deposit_of(&book.invoices, d, s).is_none() {
            e.add(format!("lines.{i}.deposit_id"), "invalid");
            continue;
        }
        let used = deducted.entry((d, l.tax_category.clone())).or_default();
        *used -= t.lines[i].net;
        // A buyer who joined the VAT group since paid the advance with its VAT: the bill it comes off is out of scope.
        let available = match left.get(&d) {
            Some(m) if s.doc.intra_group => m.values().sum(),
            m => m.and_then(|m| m.get(&l.tax_category)).copied().unwrap_or_default(),
        };
        if *used > available {
            e.add(format!("lines.{i}.unit_price"), "out_of_range");
        }
    }
    below_zero(s, &t, &mut e);
    e.finish()?;
    freeze_rates(&book.invoices, s);
    let legacy = s.doc.input.certificate.is_some() && legacy_rounding(st, ctx).await?;
    // A progress certificate states the order's progress as it stands when issued (B151).
    if let Some(o) =
        s.doc.input.sales_order_id.and_then(|o| book.order(o)).filter(|_| s.doc.input.certificate.is_some())
    {
        settle_certificate(s, o, &book.invoices, legacy);
        s.doc.input.certificate = Some(certificate(o, &book.invoices, &s.doc.input.lines, Some(s.id)));
    }
    let mut waiting = group.map(|g| g.waiting).unwrap_or_default();
    let mut places: Vec<Uuid> = Vec::new();
    s.doc.billed_deliveries.clear();
    for l in s.doc.input.lines.iter_mut() {
        let Some(k) = l.order_line else { continue };
        let mut want = l.quantity;
        let mut parts = Vec::new();
        for (_, w) in waiting.iter_mut().filter(|(key, _)| *key == k) {
            let quantity = w.quantity.min(want);
            if quantity > Decimal::ZERO {
                let (line, from) = (w.line as u32, Some(w.from));
                let b = BilledDelivery { order_line: k, note: w.note, line, quantity, from };
                parts.push((b, w.from));
                (w.quantity, w.from, want) = (w.quantity - quantity, w.from + quantity, want - quantity);
            }
        }
        let (lots, components, from) = delivered_units(&book.notes, &parts);
        s.doc.billed_deliveries.extend(parts.iter().map(|(b, _)| *b));
        l.lots = lots;
        l.freeze_kits(components);
        for p in from {
            if !places.contains(&p) {
                places.push(p);
            }
        }
    }
    if let ([place], None) = (places.as_slice(), s.doc.input.location_id) {
        s.doc.input.location_id = Some(*place);
    }
    Ok(())
}

/// A credit note gives back no more than its invoice took (on issue, the invoices locked): of a tax invoice
/// for an advance, at most what is left of the advance in each category (an advance a final invoice deducted
/// comes back by crediting that invoice); with deduction lines, at most what its invoice deducted of each
/// deposit less what its other credit notes gave back, never taking a category below zero.
async fn check_credit(st: &AppState, ctx: &CompanyCtx, tx: &mut sqlx::PgConnection, s: &mut Stored) -> AppResult<()> {
    let input = &s.doc.input;
    if !input.deposit && !input.lines.iter().any(|l| l.deposit_id.is_some()) {
        return Ok(());
    }
    let original = input.credit_note.as_ref().and_then(|c| c.original_invoice_id);
    lock_invoices(tx, ctx, &input.lines.iter().filter_map(|l| l.deposit_id).chain(original).collect::<Vec<_>>())
        .await?;
    let docs = invoices::load_all(st, ctx).await?;
    let mut e = Errors::default();
    // What may come back, per deposit and category.
    let mut room: HashMap<(Uuid, String), Decimal> = HashMap::new();
    if let Some(o) = docs.iter().find(|x| Some(x.id) == original && x.issued()) {
        if o.doc.input.currency != input.currency {
            e.add("currency", "invalid");
        }
        if input.deposit {
            let left = deposits_left(&docs, Some(s.id)).remove(&o.id).unwrap_or_default();
            room.extend(left.into_iter().map(|(c, amount)| ((o.id, c), amount)));
        } else {
            let of_o = |x: &&Stored| {
                x.kind == "credit_note"
                    && x.issued()
                    && x.id != s.id
                    && x.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id) == Some(o.id)
            };
            for x in std::iter::once(o).chain(docs.iter().filter(of_o)) {
                // The invoice's deduction lines are negative; its credit notes' copies give them back.
                let sign = if x.id == o.id { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
                for (l, lt) in x.doc.input.lines.iter().zip(&x.doc.totals().lines) {
                    if let Some(d) = l.deposit_id {
                        *room.entry((d, l.tax_category.clone())).or_default() += sign * lt.net;
                    }
                }
            }
        }
    }
    let t = s.doc.totals();
    let mut given: HashMap<(Uuid, String), Decimal> = HashMap::new();
    for (i, (l, lt)) in input.lines.iter().zip(&t.lines).enumerate() {
        let (d, amount) = match (input.deposit, l.deposit_id) {
            (true, _) => (original.unwrap_or_default(), lt.net),
            (false, Some(d)) => (d, -lt.net),
            (false, None) => continue,
        };
        let key = (d, l.tax_category.clone());
        let sum = given.entry(key.clone()).or_default();
        *sum += amount;
        match room.get(&key) {
            None if !input.deposit => e.add(format!("lines.{i}.deposit_id"), "invalid"),
            r if *sum > r.copied().unwrap_or_default() => e.add(format!("lines.{i}.unit_price"), "out_of_range"),
            _ => {}
        }
    }
    below_zero(s, &t, &mut e);
    e.finish()?;
    freeze_rates(&docs, s);
    Ok(())
}

/// Locks invoices (deposits, the invoice a credit note corrects, all that one change writes) in one order, so two
/// requests on the same ones never deadlock.
pub(crate) async fn lock_invoices(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query("SELECT id FROM invoices WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(ids)
        .fetch_all(db)
        .await?;
    Ok(())
}

/// The issued deposit `d` of the same customer and currency as `s`.
fn deposit_of<'a>(docs: &'a [Stored], d: Uuid, s: &Stored) -> Option<&'a Stored> {
    docs.iter().find(|x| {
        x.id == d
            && x.issued()
            && x.kind == "invoice"
            && x.doc.input.deposit
            && x.doc.input.customer_id == s.doc.input.customer_id
            && x.doc.input.currency == s.doc.input.currency
    })
}

/// A deduction never takes a category below zero: the document still bills at least the advance it deducts.
fn below_zero(s: &Stored, t: &Totals, e: &mut Errors) {
    for b in t.breakdown.iter().filter(|b| b.taxable < Decimal::ZERO) {
        if let Some(i) = s.doc.input.lines.iter().position(|l| l.deposit_id.is_some() && l.tax_category == b.category) {
            e.add(format!("lines.{i}.unit_price"), "out_of_range");
        }
    }
}

/// Each deduction line takes its deposit's exchange rate (`Line::deposit_rate`; none in AED). The lines that
/// leave nothing of a foreign deposit in 2400 (a credit note's: nothing of what its invoice deducted of it) end
/// on one taking the AED left there (`Line::deposit_aed`), so rounding each part strands nothing.
fn freeze_rates(docs: &[Stored], s: &mut Stored) {
    for l in s.doc.input.lines.iter_mut() {
        let dep = l.deposit_id.and_then(|d| docs.iter().find(|x| x.id == d));
        l.deposit_rate = dep.filter(|x| x.doc.input.currency != "AED").map(|x| x.doc.fx());
        l.deposit_aed = None;
    }
    let sign = |x: &Stored| if x.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let corrects = |x: &Stored| x.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id);
    let (id, credit, t) = (s.id, s.kind == "credit_note", s.doc.totals());
    let (original, mine_sign) = (corrects(s).filter(|_| credit), sign(s));
    // The issued documents the lines take from: a credit note's invoice and its other credit notes, else all.
    let pool: Vec<&Stored> = docs
        .iter()
        .filter(|x| x.issued() && x.id != id)
        .filter(|x| {
            !credit || original.is_some_and(|o| x.id == o || (x.kind == "credit_note" && corrects(x) == Some(o)))
        })
        .collect();
    // What the pool holds of each foreign deposit in 2400, in the deposit's currency and in AED: one pass, the
    // totals only of the documents that are, credit or deduct one of them.
    let mut held: BTreeMap<Uuid, (Decimal, Decimal)> = s
        .doc
        .input
        .lines
        .iter()
        .filter(|l| l.deposit_rate.is_some())
        .filter_map(|l| l.deposit_id.map(|d| (d, Default::default())))
        .collect();
    for x in &pool {
        let own =
            |d: &Uuid| x.doc.input.deposit && (x.id == *d || (x.kind == "credit_note" && corrects(x) == Some(*d)));
        let deducts = |d: &Uuid| x.doc.input.lines.iter().any(|l| l.deposit_id == Some(*d));
        if !held.keys().any(|d| own(d) || deducts(d)) {
            continue;
        }
        let tx = x.doc.totals();
        for (d, (net, aed)) in held.iter_mut() {
            if own(d) {
                *net += sign(x) * tx.line_total;
                *aed += sign(x) * (tx.tax_inclusive_aed - tx.tax_total_aed - tx.margin_vat_aed);
            }
            for (l, lt) in x.doc.input.lines.iter().zip(&tx.lines).filter(|(l, _)| l.deposit_id == Some(*d)) {
                *net += sign(x) * lt.net;
                *aed += sign(x) * crate::ledger::advance_aed(l, lt);
            }
        }
    }
    for (d, (mut net, mut aed)) in held {
        let lines = &mut s.doc.input.lines;
        let mine: Vec<usize> = (0..lines.len()).filter(|j| lines[*j].deposit_id == Some(d)).collect();
        net += mine_sign * mine.iter().map(|j| t.lines[*j].net).sum::<Decimal>();
        aed += mine_sign * mine.iter().map(|j| crate::ledger::advance_aed(&lines[*j], &t.lines[*j])).sum::<Decimal>();
        // Nothing left of it: the last line takes the AED rounding would leave behind.
        // shortcut: a credit note of the advance itself posts its own AED, so one clearing what rounded partial
        // deductions left can still leave 0.01 in 2400; give it a remainder too if that shows up.
        if let Some(&last) = mine.last().filter(|_| net.is_zero()) {
            lines[last].deposit_aed = Some(crate::ledger::advance_aed(&lines[last], &t.lines[last]) - aed * mine_sign);
        }
    }
}

/// A progress certificate (B151): how far each order line is, cumulative to date. Without it an order bills what is
/// delivered (goods) or ordered (services) and not yet invoiced.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ProgressIn {
    /// One cumulative percent for every line.
    pub percent: Option<Decimal>,
    pub lines: Vec<ProgressLine>,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ProgressLine {
    pub line: usize,
    /// Cumulative percent, quantity, or amount excluding VAT that a four-decimal quantity can bill exactly.
    pub percent: Option<Decimal>,
    pub quantity: Option<Decimal>,
    pub amount: Option<Decimal>,
}

impl ProgressIn {
    fn certifies(&self) -> bool {
        self.percent.is_some() || !self.lines.is_empty()
    }
}

/// PINT AE 1.0.4 takes no line net a fils away from its quantity at its price.
async fn legacy_rounding(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(crate::mandate::pint_version(st, ctx).await? == crate::pint_ae::VERSIONS[1].1)
}

/// The fils a certificate's line of `quantity` more units of order line `ol` is away from its quantity at its price: it
/// bills the work to date less what was billed of it (`before`: units and net), so the certificates add up to the order.
/// At most the two fils an e-invoice line may differ by (ibr-147-ae).
fn certified_rounding(ol: &Line, before: (Decimal, Decimal), quantity: Decimal) -> Option<Decimal> {
    let net = |q| calc::line_amounts(ol, q).2;
    let own = net(quantity);
    let most = invoices::credits::ROUNDING;
    let fils = (net(before.0 + quantity) - before.1 - own).clamp(-most, most).max(-own);
    Some(fils).filter(|f| !f.is_zero())
}

/// A progress certificate's lines and VAT as issuing makes them, against the issued invoices of its order `o`: each line
/// takes its `certified_rounding`, and the VAT is taken of the contract's as credit notes take their invoice's
/// (`credits::settled_vat`), so the certificates add up to the contract and the last one takes the rest.
fn settle_certificate(s: &mut Stored, o: &Order, docs: &[Stored], legacy: bool) {
    let tally = tallies(&[], docs, Some(s.id));
    let mut before: HashMap<OrderLine, (Decimal, Decimal)> = HashMap::new();
    for l in s.doc.input.lines.iter_mut() {
        let Some(k) = l.order_line.filter(|k| k.id == o.id) else { continue };
        let Some(ol) = o.doc.input.lines.get(k.line as usize) else { continue };
        let t = tally.get(&k).copied().unwrap_or_default();
        let b = before.entry(k).or_insert((t.invoiced, t.invoiced_net));
        // A price agreed otherwise on this invoice stands as it is.
        let same = (ol.unit_price, ol.discount_percent.unwrap_or_default())
            == (l.unit_price, l.discount_percent.unwrap_or_default());
        l.rounding = if same && !legacy { certified_rounding(ol, *b, l.quantity) } else { None };
        *b = (b.0 + l.quantity, b.1 + calc::line_amounts(l, l.quantity).2);
    }
    s.doc.credited_vat = None;
    let taxed = |t: &Totals| {
        t.breakdown.iter().find(|b| b.category == "S").map_or((Decimal::ZERO, Decimal::ZERO), |b| (b.taxable, b.tax))
    };
    let (net, vat) = taxed(&s.doc.totals());
    if net <= Decimal::ZERO || s.doc.input.currency != o.doc.input.currency {
        return;
    }
    // Its advances and releases bill the contract too.
    let mut left = taxed(&o.totals());
    let back = given_back(docs);
    for d in docs.iter().filter(|d| d.issued() && d.id != s.id && d.doc.input.debit_note.is_none()) {
        let gives = back.iter().any(|b| b.by == d.id && b.order_line.id == o.id);
        if !(gives || d.doc.input.sales_order_id == Some(o.id)) || d.doc.input.currency != o.doc.input.currency {
            continue;
        }
        let (n, v) = taxed(&d.doc.totals());
        match (d.kind.as_str(), d.doc.input.deposit) {
            ("invoice", _) => left = (left.0 - n, left.1 - v),
            ("credit_note", deposit) if deposit || gives => left = (left.0 + n, left.1 + v),
            _ => {}
        }
    }
    let settled = invoices::credits::settled_vat(vat, net, left);
    s.doc.credited_vat = Some(settled).filter(|x| *x != vat);
}

/// The retention and the certificate of an order's draft as issuing makes them, for the approval rules; issuing settles them
/// under the order's lock.
pub(crate) async fn preview(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    let (certified, retained) = (s.doc.input.certificate.is_some(), s.doc.input.retention.is_some());
    let Some(id) = s.doc.input.sales_order_id.filter(|_| certified || retained) else { return Ok(()) };
    let orders = load_orders(st, ctx).await?;
    if let Some(o) = orders.iter().find(|o| o.id == id) {
        let docs = invoices::load_all(st, ctx).await?;
        settle_retention(s, o, &docs);
        if certified {
            settle_certificate(s, o, &docs, legacy_rounding(st, ctx).await?);
        }
    }
    Ok(())
}

/// The increment must bill the certified consideration exactly (VAT Decree-Law Art. 34(1)).
/// Usually the proportional quantity works. A discount and the rounding of earlier invoices can
/// move the matching quantity, so search the remaining four-decimal increments before refusing it.
fn certified_amount(l: &Line, t: Tally, amount: Decimal, net: Decimal, legacy: bool) -> Option<Decimal> {
    let (billed, billed_net) = t.billed();
    let left = amount - billed_net;
    if left.is_zero() {
        return Some(billed);
    }
    let fils = |q| if legacy { None } else { certified_rounding(l, (billed, billed_net), q) };
    let price = |q| calc::line_amounts(l, q).2 + fils(q).unwrap_or_default();
    let target =
        (l.quantity * amount / net).round_dp_with_strategy(4, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
    if target >= billed && price(target - billed) == left {
        return Some(target);
    }
    let (mut lo, mut hi) = (Decimal::ZERO, l.quantity - billed);
    while lo < hi {
        let mid = ((lo + hi) / Decimal::TWO).round_dp_with_strategy(4, rust_decimal::RoundingStrategy::ToZero);
        if price(mid) < left {
            lo = mid + Decimal::new(1, 4);
        } else {
            hi = mid;
        }
    }
    (price(lo) == left).then_some(billed + lo)
}

/// The cumulative quantity each certified line reaches: within what is ordered (`out_of_range`, so 100% at most), not
/// below what invoices already bill (`below_billed`) and, for goods, not beyond what is delivered (`not_delivered`:
/// goods are invoiced as delivered). `None` without a certificate.
fn certified(o: &Order, b: &Book, req: &ProgressIn, legacy: bool) -> AppResult<Option<BTreeMap<usize, Decimal>>> {
    if !req.certifies() {
        return Ok(None);
    }
    let lines = &o.doc.input.lines;
    let asks: Vec<(String, ProgressLine)> = match req.percent {
        Some(p) => (0..lines.len())
            .map(|i| ("".into(), ProgressLine { line: i, percent: Some(p), ..Default::default() }))
            .collect(),
        None => req
            .lines
            .iter()
            .enumerate()
            .map(|(k, x)| {
                (
                    format!("lines.{k}."),
                    ProgressLine { line: x.line, percent: x.percent, quantity: x.quantity, amount: x.amount },
                )
            })
            .collect(),
    };
    let mut e = Errors::default();
    if asks.len() > 500 {
        e.add("lines", "too_long");
    }
    let t = o.totals();
    let mut out = BTreeMap::new();
    for (f, x) in asks {
        let Some(l) = lines.get(x.line) else {
            e.add(format!("{f}line"), "invalid");
            continue;
        };
        let net = t.lines[x.line].net;
        let tally = b.tally(o.key(x.line));
        let (field, cumulative) = match (x.percent, x.quantity, x.amount) {
            (Some(p), None, None) => (
                "percent",
                (p >= Decimal::ZERO && p <= Decimal::ONE_HUNDRED).then(|| l.quantity * p / Decimal::ONE_HUNDRED),
            ),
            (None, Some(q), None) => ("quantity", (q >= Decimal::ZERO && q <= l.quantity).then_some(q)),
            (None, None, Some(a)) if a >= Decimal::ZERO && a <= net && !net.is_zero() => {
                if a < tally.billed().1 {
                    e.add(format!("{f}amount"), "below_billed");
                    continue;
                }
                let Some(q) = certified_amount(l, tally, a, net, legacy) else {
                    e.add(format!("{f}amount"), "not_representable");
                    continue;
                };
                ("amount", Some(q))
            }
            (None, None, Some(_)) => ("amount", None),
            (None, None, None) => {
                e.add(format!("{f}percent"), "required");
                continue;
            }
            _ => {
                e.add(format!("{f}percent"), "invalid");
                continue;
            }
        };
        let field = format!("{f}{field}");
        let Some(q) =
            cumulative.map(|q| q.round_dp_with_strategy(4, rust_decimal::RoundingStrategy::MidpointAwayFromZero))
        else {
            e.add(field, "out_of_range");
            continue;
        };
        if x.quantity.is_some_and(|qty| qty != q) {
            e.add(field, "invalid_decimal");
        } else if q < tally.invoiced + tally.drafted {
            e.add(field, "below_billed");
        } else if goods(l) && q > tally.delivered {
            e.add(field, "not_delivered");
        } else if out.insert(x.line, q).is_some() {
            e.add(format!("{f}line"), "duplicate");
        }
    }
    e.finish()?;
    Ok(Some(out))
}

/// What the cap of the order's retention still leaves to withhold, none without a cap: the cap less what its other invoices
/// withhold now, those retained and not given back by credit notes, at most what those left of each invoice. Drafts count
/// for a new draft; for the invoice being issued (`issuing`) only issued ones do, as a draft is looked at again in its turn.
fn cap_left(o: &Order, docs: &[Stored], issuing: Option<Uuid>) -> Option<Decimal> {
    let cap = o.doc.input.retention.as_ref()?.cap?;
    let back = credited(docs);
    let used: Decimal = docs
        .iter()
        .filter(|s| s.kind == "invoice" && s.doc.input.sales_order_id == Some(o.id))
        .filter(|s| issuing.is_none_or(|id| s.issued() && s.id != id))
        .map(|s| {
            let t = s.doc.totals();
            let withheld = s.doc.input.retention_withheld(&t) - crate::retention::credited(docs, s.id, Date::MAX);
            // Its work after the discounts of the whole invoice, for the part of the lines not given back.
            let (work, lines) = (t.tax_exclusive + deducted(s), t.line_total + deducted(s));
            let left = match lines > Decimal::ZERO {
                true => round2(work * (lines - billed_net(o, s, &back).1) / lines),
                false => work,
            };
            withheld.min(left).max(Decimal::ZERO)
        })
        .sum();
    Some((cap - used).max(Decimal::ZERO))
}

/// The order's retention terms for one more of its invoices, with what its cap leaves; none once the cap is reached.
fn retention_for(o: &Order, docs: &[Stored]) -> Option<Retention> {
    let mut r = o.doc.input.retention.clone()?;
    if r.cap.is_some() {
        r.cap = cap_left(o, docs, None).filter(|c| !c.is_zero());
        r.cap?;
    }
    Some(r)
}

/// An invoice of order `o` as issuing makes it withholds no more than the order's cap leaves by then, whatever its draft was
/// made or edited to.
fn settle_retention(s: &mut Stored, o: &Order, docs: &[Stored]) {
    let Some(left) = cap_left(o, docs, Some(s.id)) else { return };
    let Some(mut r) = s.doc.input.retention.clone() else { return };
    if s.doc.input.retention_withheld(&s.doc.totals()) <= left {
        return;
    }
    r.cap = Some(left);
    let input = &mut s.doc.input;
    if r.vat == "on_release" {
        input.lines.retain(|l| !l.retention);
        let lines = invoices::retention_lines(&input.lines, &r);
        input.lines.extend(lines);
        input.discount_before_retention();
    }
    input.retention = (!left.is_zero()).then_some(r);
}

/// The certificate an invoice of order `o` billing `lines` makes: the order's net its issued invoices billed before, less
/// what credit notes gave back (`skip`: the invoice itself), and with these lines, and the number after the highest the
/// order's certificates were issued with.
fn certificate(o: &Order, docs: &[Stored], lines: &[Line], skip: Option<Uuid>) -> Certificate {
    let of_order = |l: &Line| l.order_line.is_some_and(|k| k.id == o.id);
    let mine = calc::compute(lines, &[], Decimal::ONE);
    let this: Decimal = lines.iter().zip(&mine.lines).filter(|(l, _)| of_order(l)).map(|(_, lt)| lt.net).sum();
    let (mut previous, mut number, back) = (Decimal::ZERO, 1, given_back(docs));
    for s in docs.iter().filter(|s| s.issued() && s.kind == "invoice" && Some(s.id) != skip) {
        if s.doc.input.sales_order_id != Some(o.id) || s.doc.input.debit_note.is_some() {
            continue;
        }
        let (net, given) = billed_net(o, s, &back);
        previous += net - given;
        number = number.max(s.doc.input.certificate.as_ref().map_or(0, |c| c.number) + 1);
    }
    let contract = o.totals().line_total;
    Certificate { number, order_number: o.number.clone(), contract, previous, to_date: previous + this }
}

/// A draft for one delivery day, dated today with that day as the date of supply
/// (Executive Regulation Art. 59(1)(f); of units a credit note gave back, its own day), less the order's deposits (all that is left of them, or its advance recovery
/// share): delivered goods and services not yet invoiced, or with a progress certificate (`req`) each line's
/// increment to its cumulative progress. The order's retention terms go with it (B151).
pub async fn invoice_order(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ProgressIn) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let seen = load_order(st, ctx, id).await?;
    let foreign = &seen.doc.input;
    if foreign.currency != "AED" {
        // The rate of the day found below, before the order is locked.
        let wanted: Vec<OrderLine> = (0..foreign.lines.len()).map(|i| seen.key(i)).collect();
        let (group, _) = Book::load(st, ctx).await?.next_group(&wanted, true, None);
        let today = invoices::today();
        let day = group.filter(|g| !g.again).map_or(today, |g| g.day.min(today));
        crate::fx::warm(st, ctx, &foreign.currency, [day]).await;
    }
    let legacy = legacy_rounding(st, ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &[id]).await?;
    let book = Book::load(st, ctx).await?;
    let o = book.order(id).ok_or_else(AppError::not_found)?;
    v::check_seen(v::version(&req.updated_at)?, o.updated_at)?;
    if !o.open() {
        return Err(AppError::conflict("status", "Confirm the order first"));
    }
    let wanted = certified(o, &book, &req, legacy)?;
    let mut lines = Vec::new();
    for (i, l) in o.doc.input.lines.iter().enumerate() {
        let t = book.tally(o.key(i));
        let base = match &wanted {
            Some(w) => match w.get(&i) {
                Some(q) => *q,
                None => continue,
            },
            None if goods(l) => t.delivered,
            None => l.quantity,
        };
        let qty = base - t.invoiced - t.drafted;
        if qty > Decimal::ZERO {
            lines.push(Line { quantity: qty, order_line: Some(o.key(i)), deposit_id: None, ..l.clone() });
        }
    }
    if lines.is_empty() {
        return Err(AppError::conflict("nothing_to_invoice", "Nothing is delivered and not yet invoiced"));
    }
    let today = invoices::today();
    let keys: Vec<OrderLine> = lines.iter().filter_map(|l| l.order_line).collect();
    let (group, quantities) = book.next_group(&keys, true, None);
    lines.retain_mut(|l| {
        if let Some(q) = l.order_line.and_then(|k| quantities.get(&k)) {
            l.quantity = l.quantity.min(*q);
        }
        l.quantity > Decimal::ZERO
    });
    let (day, again) = (group.as_ref().map(|g| g.day), group.as_ref().is_some_and(|g| g.again));
    let supply = day.filter(|d| *d < today && !again);
    let mut delivery = o.doc.input.delivery.clone().unwrap_or_default();
    delivery.date = day.map(|d| d.to_string()).or(delivery.date);
    let delivery = Some(delivery).filter(|d| *d != invoices::Delivery::default());
    if wanted.is_some() && !legacy {
        for l in &mut lines {
            let Some(k) = l.order_line else { continue };
            l.rounding = certified_rounding(&o.doc.input.lines[k.line as usize], book.tally(k).billed(), l.quantity);
        }
    }
    let certificate = wanted.is_some().then(|| certificate(o, &book.invoices, &lines, None));
    let retention = retention_for(o, &book.invoices);
    let lines = with_deductions(&book.invoices, o, lines, retention.as_ref());
    let input = InvoiceInput {
        issue_date: today.to_string(),
        due_date: None,
        supply_date: supply.map(|d| d.to_string()),
        sales_order_id: Some(o.id),
        deposit: false,
        lines,
        delivery,
        retention,
        advance_recovery: None,
        certificate,
        // The order's sales fields, as a quote's carry to its invoice.
        custom_fields: cf::copied(&cf::load(st, ctx).await?, "sales", &o.doc.input.custom_fields),
        ..o.doc.input.clone()
    };
    let inv = invoices::insert_generated(st, ctx, &mut tx, input, o.rate_date()).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv, "kind": "invoice", "sales_order_id": id }))
        .await;
    Ok(inv)
}

/// The lines plus what is left of the order's deposits, deducted up to what they ask for now in each category (their net
/// less the `retention` withheld of it), or up to the order's advance recovery share of their net (B151: a 10% advance
/// recovered 10% a certificate).
fn with_deductions(docs: &[Stored], o: &Order, mut lines: Vec<Line>, retention: Option<&Retention>) -> Vec<Line> {
    let left = deposits_left(docs, None);
    let share = |n: Decimal| o.doc.input.advance_recovery.map_or(n, |p| round2(n * p / Decimal::ONE_HUNDRED));
    let mut held: BTreeMap<String, Decimal> = BTreeMap::new();
    for l in retention.map(|r| invoices::retention_lines(&lines, r)).unwrap_or_default() {
        *held.entry(l.tax_category).or_default() += l.unit_price;
    }
    let mut room: BTreeMap<String, Decimal> = calc::compute(&lines, &[], Decimal::ONE)
        .breakdown
        .into_iter()
        .map(|b| {
            let payable = b.taxable - held.get(&b.category).copied().unwrap_or_default();
            (b.category, share(b.taxable).min(payable))
        })
        .collect();
    let mut deps: Vec<&Stored> =
        docs.iter().filter(|s| left.contains_key(&s.id) && s.doc.input.sales_order_id == Some(o.id)).collect();
    deps.sort_by_key(|s| s.id);
    for dep in deps {
        for (category, amount) in &left[&dep.id] {
            let r = room.entry(category.clone()).or_default();
            let take = (*amount).min(*r);
            if take > Decimal::ZERO {
                *r -= take;
                lines.push(deduction(dep, category, take));
            }
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// Orders
// ---------------------------------------------------------------------------

/// Order lines follow the invoice rules; excise goods are sold by invoice only (their release from a
/// designated zone is an excise event of the invoice, docs/EXCISE.md). Custom fields are those of sales
/// documents: checked where people enter them (`insert_order`, `update_order`), carried from a quote as they
/// are (normalised, unknown ones dropped).
async fn checked_input(st: &AppState, ctx: &CompanyCtx, mut input: InvoiceInput) -> AppResult<InvoiceInput> {
    input.custom_fields = cf::copied(&cf::load(st, ctx).await?, "sales", &input.custom_fields);
    input.kind = "invoice".into();
    input.credit_note = None;
    input.debit_note = None;
    input.deposit = false;
    input.sales_order_id = None;
    (input.adjustments, input.attachments, input.embed_pdf, input.issue_date_reason) =
        (Vec::new(), Vec::new(), false, None); // invoices only
    for l in &mut input.lines {
        l.order_line = None;
        l.deposit_id = None;
    }
    invoices::normalize(&mut input);
    input.lines.retain(|l| !l.retention); // an order holds retention terms; its invoices withhold (B151)
    invoices::validate(&input)?;
    customers::of_document(&st.db, ctx, input.customer_id.unwrap_or_default()).await?;
    if let Some(loc) = input.location_id {
        inventory::location_for(st, ctx, Some(loc)).await?;
    }
    no_excise(st, ctx, input.lines.iter().map(|l| l.item_id)).await?;
    Ok(input)
}

async fn no_excise(st: &AppState, ctx: &CompanyCtx, ids: impl Iterator<Item = Option<Uuid>>) -> AppResult<()> {
    let ids: Vec<Option<Uuid>> = ids.collect();
    if ids.iter().all(Option::is_none) {
        return Ok(());
    }
    let items = crate::items::load_items(st, ctx).await?;
    let mut e = Errors::default();
    for (i, id) in ids.iter().enumerate() {
        let Some(id) = id else { continue };
        match items.iter().find(|x| x.id == *id) {
            None => e.add(format!("lines.{i}.item_id"), "invalid"),
            Some(x) if x.data.excise.is_some() => e.add(format!("lines.{i}.item_id"), "excise_goods"),
            _ => {}
        }
    }
    e.finish()
}

/// Inserts a draft order on the caller's transaction (a quote conversion commits it with the quote).
pub async fn insert_in(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    input: InvoiceInput,
    quote: Option<Uuid>,
) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let input = checked_input(st, ctx, input).await?;
    let id = Uuid::now_v7();
    let seq: i64 = sqlx::query_scalar(
        "UPDATE companies SET sales_order_seq = sales_order_seq + 1 WHERE id = $1 RETURNING sales_order_seq",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let doc = OrderDoc { input, created_by: Some(ctx.auth.user_id), ..Default::default() };
    sqlx::query("INSERT INTO sales_orders (id, company_id, number, quote_id, data) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(ctx.id)
        .bind(format!("SO-{seq:05}"))
        .bind(quote)
        .bind(seal_doc(&ctx.dek, ORDERS, id, &doc))
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                AppError::conflict("conflict", "This quote already has a sales order")
            }
            e => e.into(),
        })?;
    Ok(id)
}

/// After a new order is committed: audit and integrations.
pub async fn created(st: &AppState, ctx: &CompanyCtx, id: Uuid) {
    let number: Option<String> = sqlx::query_scalar("SELECT number FROM sales_orders WHERE id = $1")
        .bind(id)
        .fetch_optional(&st.db)
        .await
        .ok()
        .flatten();
    ctx.audit(&st.db, "sales_order.created", json!({ "sales_order_id": id, "number": number })).await;
    let data = json!({ "object": "sales_order", "id": id, "number": number, "status": "draft" });
    crate::webhooks::emit(st, ctx.id, "sales_order.created", data).await;
    crate::rules::emit(st, ctx.id, "sales_order", id, "created", &[], &[]).await;
}

/// A new order as people enter it (the form, the API, the assistant): its custom fields are checked like a
/// quote's (types, choices, linked records, required fields, defaults).
pub async fn insert_order(st: &AppState, ctx: &CompanyCtx, mut input: InvoiceInput) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    cf::check(st, ctx, "sales_order", None, &mut input.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let id = insert_in(st, ctx, &mut tx, input, None).await?;
    tx.commit().await?;
    created(st, ctx, id).await;
    Ok(id)
}

/// The order as its document (the shape of a quote) for members, share links and the portal.
fn order_doc_json(o: &Order, b: &Book) -> Value {
    let mut out = serde_json::to_value(&o.doc).expect("order serialises");
    let obj = out.as_object_mut().expect("order is an object");
    obj.remove("created_by");
    let (delivered, invoiced, _) = order_state(o, b);
    obj.insert("id".into(), json!(o.id));
    obj.insert("kind".into(), json!("sales_order"));
    obj.insert("status".into(), json!(o.status));
    obj.insert("number".into(), json!(o.number));
    if o.doc.customer.is_none() {
        obj.insert("customer".into(), json!(o.customer(&b.customers)));
    }
    obj.insert("totals".into(), crate::words::with_words(json!(o.totals()), &o.doc.input.currency));
    obj.insert("payments".into(), json!([]));
    obj.insert("einvoice".into(), json!({ "status": "not_sent" }));
    obj.insert("delivered".into(), json!(delivered));
    obj.insert("invoiced".into(), json!(invoiced));
    obj.insert("created_at".into(), json!(rfc3339(o.created_at)));
    obj.insert("updated_at".into(), json!(rfc3339(o.updated_at)));
    out
}

/// Everything a member sees on an order: the document, per-line progress (with stock on hand at its
/// location), its deliveries, invoices and deposits, and the VAT invoice deadline.
async fn order_json(st: &AppState, ctx: &CompanyCtx, o: &Order, b: &Book) -> AppResult<Value> {
    let today = invoices::today();
    let mut out = order_doc_json(o, b);
    let waiting = b.waiting(false);
    let (_, _, to_invoice) = order_state(o, b);
    let due = order_deadline(o, b, &waiting);
    let mut progress = progress(o, b);
    let ids: Vec<Uuid> = o.doc.input.lines.iter().filter_map(|l| l.item_id).collect();
    if !ids.is_empty() {
        let items: Vec<_> =
            crate::items::load_items(st, ctx).await?.into_iter().filter(|i| ids.contains(&i.id)).collect();
        let vals = crate::items::valuations(st, ctx, &items).await?;
        for (p, l) in progress.iter_mut().zip(&o.doc.input.lines) {
            let v = l.item_id.and_then(|i| vals.get(&i));
            p["on_hand"] = json!(v.map(|v| o.doc.input.location_id.map_or(v.on_hand, |loc| v.at(loc))));
        }
    }
    let quote = match o.quote_id {
        Some(q) => sqlx::query_scalar::<_, String>("SELECT number FROM quotes WHERE id = $1 AND company_id = $2")
            .bind(q)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .map(|n| json!({ "id": q, "number": n })),
        None => None,
    };
    let left = deposits_left(&b.invoices, None);
    let deliveries: Vec<Value> = b
        .notes
        .iter()
        .filter(|n| n.order_id == Some(o.id))
        .map(|n| {
            json!({ "id": n.id, "number": n.number, "status": n.status, "date": n.doc.date,
                         "received_by": n.doc.proof.as_ref().map(|p| &p.received_by) })
        })
        .collect();
    let docs: Vec<Value> = b
        .invoices
        .iter()
        .filter(|s| s.doc.input.sales_order_id == Some(o.id))
        .map(|s| {
            let remaining = left.get(&s.id).map(|m| m.values().copied().sum::<Decimal>());
            json!({ "id": s.id, "number": s.number, "kind": s.kind, "status": s.status, "deposit": s.doc.input.deposit,
                    "issue_date": s.doc.input.issue_date, "total": s.doc.totals().tax_inclusive,
                    "currency": s.doc.input.currency, "remaining": remaining })
        })
        .collect();
    let extra = json!({
        "quote": quote, "quote_id": o.quote_id, "progress": progress, "to_invoice": to_invoice,
        "deadline": due.map(|d| d.to_string()), "overdue": due.is_some_and(|d| today > d),
        "deliveries": deliveries, "invoices": docs, "contract": contract(o, b).0,
        "advance_room": (net_of(o) - advanced(&b.invoices, o, true, None)).max(Decimal::ZERO),
    });
    out.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
    Ok(out)
}

/// Progress billing of an order (B151): its value (net), what its issued invoices certified, how much that is of the
/// value, the retention its invoices still hold (also returned on its own) and what is left of its deposits.
fn contract(o: &Order, b: &Book) -> (Value, Decimal) {
    let value = o.totals().line_total;
    let certified = certificate(o, &b.invoices, &[], None).to_date;
    let mine = || b.invoices.iter().filter(|s| s.doc.input.sales_order_id == Some(o.id));
    let held: Decimal = mine().filter_map(|s| crate::retention::state(s, &b.invoices)).map(|h| h.held).sum();
    let left = deposits_left(&b.invoices, None);
    let advance_left: Decimal = mine().filter_map(|s| left.get(&s.id)).flat_map(|m| m.values()).sum();
    let percent = if value.is_zero() { Decimal::ZERO } else { round2(certified * Decimal::ONE_HUNDRED / value) };
    let out = json!({ "value": value, "certified": certified, "percent": percent, "to_bill": value - certified,
                      "retention_held": held, "advance_left": advance_left });
    (out, held)
}

fn order_summary(o: &Order, b: &Book, waiting: &[Waiting], today: Date) -> Value {
    let t = o.totals();
    let (delivered, invoiced, to_invoice) = order_state(o, b);
    let due = order_deadline(o, b, waiting);
    let customer = o.customer(&b.customers);
    json!({
        "id": o.id, "number": o.number, "status": o.status, "issue_date": o.doc.input.issue_date,
        "delivery_date": o.doc.input.due_date, "currency": o.doc.input.currency,
        "customer_id": o.doc.input.customer_id, "customer_name": customer.map(|c| c.data.name.as_str()).unwrap_or(""),
        "total": t.tax_inclusive, "total_aed": t.tax_inclusive_aed, "delivered": delivered, "invoiced": invoiced,
        "to_invoice": to_invoice, "deadline": due.map(|d| d.to_string()), "overdue": due.is_some_and(|d| today > d),
        "quote_id": o.quote_id,
    })
}

async fn list_orders(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let b = Book::load(&st, &ctx).await?;
    let (waiting, today) = (b.waiting(false), invoices::today());
    Ok(Json(b.orders.iter().map(|o| order_summary(o, &b, &waiting, today)).collect()))
}

async fn order_out(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let b = Book::load(st, ctx).await?;
    let o = b.order(id).ok_or_else(AppError::not_found)?;
    order_json(st, ctx, o, &b).await
}

async fn create_order(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(input): Input<InvoiceInput>,
) -> AppResult<Response> {
    let id = insert_order(&st, &ctx, input).await?;
    Ok((StatusCode::CREATED, Json(order_out(&st, &ctx, id).await?)).into_response())
}

async fn read_order(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(order_out(&st, &ctx, id).await?))
}

/// A delivery note, drafts included, delivers the order.
fn delivers(o: &Order, b: &Book) -> bool {
    b.notes.iter().any(|n| n.order_id == Some(o.id) && n.status != "cancelled")
}

/// Nothing delivered, drafted or invoiced against the order yet (its lines can still change).
fn untouched(o: &Order, b: &Book) -> bool {
    !delivers(o, b) && !b.invoices.iter().any(|s| s.doc.input.sales_order_id == Some(o.id))
}

#[derive(Deserialize)]
struct OrderEdit {
    #[serde(flatten)]
    input: InvoiceInput,
    /// A confirmed order raised past the customer's credit limit or hold: an owner's or admin's reason.
    #[serde(default)]
    credit_override_reason: Option<String>,
}

/// The credit check of an order that comes to hold more, like a first confirmation's (`statements::credit_check`):
/// `before`, what the order held of its customer's credit already, makes room for the new amount.
async fn commit_credit(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    o: &mut Order,
    docs: &[Stored],
    before: Decimal,
    reason: Option<&str>,
) -> AppResult<()> {
    if let Some(previous) = o.doc.credit_check.take() {
        o.doc.prior_credit_checks.push(previous);
    }
    let amount = unbilled_aed(o, docs);
    if let Some(c) = o.doc.input.customer_id.filter(|_| amount > before) {
        let held = Some((o.id, before));
        o.doc.credit_check = crate::statements::credit_check(st, ctx, tx, c, amount, held, reason).await?;
    }
    Ok(())
}

async fn update_order(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(OrderEdit { input, credit_override_reason }, seen): Edit<OrderEdit>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let b = Book::load(&st, &ctx).await?;
    let mut o = load_order(&st, &ctx, id).await?;
    v::check_seen(seen, o.updated_at)?;
    if !["draft", "confirmed"].contains(&o.status.as_str()) || !untouched(&o, &b) {
        return Err(AppError::conflict("conflict", "Only orders with nothing delivered or invoiced can be edited"));
    }
    let mut input = input;
    let fields = cf::check(&st, &ctx, "sales_order", Some(id), &mut input.custom_fields).await?;
    let before = o.doc.input.customer_id;
    o.doc.input = checked_input(&st, &ctx, input).await?;
    o.doc.customer = None;
    if o.status == "confirmed" {
        o.doc.customer = customers::load(&st.db, &ctx, o.doc.input.customer_id.unwrap_or_default()).await.ok();
    }
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, &ctx, &[id]).await?;
    let b = Book::load(&st, &ctx).await?;
    if !untouched(&o, &b) {
        return Err(changed());
    }
    let held = b.order(id).filter(|x| x.doc.input.customer_id == o.doc.input.customer_id);
    let held = held.map_or(Decimal::ZERO, |x| unbilled_aed(x, &b.invoices));
    let raised = o.status == "confirmed" && unbilled_aed(&o, &b.invoices) > held;
    if raised {
        commit_credit(&st, &ctx, &mut tx, &mut o, &b.invoices, held, credit_override_reason.as_deref()).await?;
    }
    crate::revisions::track(&mut tx, &ctx, "sales_orders", id, &o.doc).await?;
    save_order(&mut tx, &ctx, &mut o).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "sales_order.updated", json!({ "sales_order_id": id })).await;
    if raised {
        crate::statements::audit_check(&st, &ctx, o.doc.credit_check.as_ref(), o.doc.input.customer_id, id).await;
    }
    crate::rules::emit(&st, ctx.id, "sales_order", id, "updated", &fields, &[]).await;
    crate::portal::touch(&st, &ctx, o.doc.input.customer_id).await;
    // Moved to another customer: it leaves the previous one's portal too.
    if before != o.doc.input.customer_id {
        crate::portal::touch(&st, &ctx, before).await;
    }
    crate::sales::refresh_share(&st, &ctx, crate::sales::DocKind::Order, id).await;
    Ok(Json(order_out(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
struct StatusIn {
    status: String,
    /// Confirming past the customer's credit limit or hold: an owner's or admin's reason.
    #[serde(default)]
    credit_override_reason: Option<String>,
    /// Cancelling: its draft invoices go to the trash with it.
    #[serde(default)]
    delete_drafts: bool,
    /// The draft invoices the person was asked about: another one made since is asked about first.
    drafts: Option<Vec<Uuid>>,
}

/// What the order still holds that no invoice bills: an advance credited is asked for again, and what credit notes gave
/// back ([`given_back`]) is billed again; goods that came back are not.
fn unbilled_aed(o: &Order, docs: &[Stored]) -> Decimal {
    let back = given_back(docs);
    let billed: Decimal = docs
        .iter()
        .filter(|s| s.issued() && (s.doc.input.sales_order_id == Some(o.id) || back.iter().any(|b| b.by == s.id)))
        .map(|s| {
            let t = s.doc.totals();
            match (s.kind.as_str(), s.doc.input.deposit) {
                ("credit_note", true) => -t.tax_inclusive_aed,
                // Each VAT category with its own tax.
                ("credit_note", false) => {
                    let gross = t.breakdown.iter().map(|c| {
                        let lines = s.doc.input.lines.iter().zip(&t.lines);
                        let all = lines.filter(|(l, _)| l.is_supply() && l.tax_category == c.category);
                        let all: Decimal = all.map(|(_, lt)| lt.net).sum();
                        let of_order = |b: &&Back| b.by == s.id && b.order_line.id == o.id && b.category == c.category;
                        let given: Decimal = back.iter().filter(of_order).map(|b| b.net).sum();
                        if all.is_zero() { Decimal::ZERO } else { (c.taxable + c.tax) * s.doc.fx() * given / all }
                    });
                    -round2(gross.sum())
                }
                _ => t.tax_inclusive_aed,
            }
        })
        .sum();
    (o.totals().tax_inclusive_aed - billed).max(Decimal::ZERO)
}

/// What a customer's confirmed sales orders still hold that no invoice bills yet, in AED (credit control,
/// `statements::credit_check`); `less`: an invoice about to bill one of them, with its amount.
pub async fn open_aed(
    st: &AppState,
    ctx: &CompanyCtx,
    customer: Uuid,
    less: Option<(Uuid, Decimal)>,
) -> AppResult<Decimal> {
    let orders = load_orders(st, ctx).await?;
    let mine: Vec<&Order> =
        orders.iter().filter(|o| o.status == "confirmed" && o.doc.input.customer_id == Some(customer)).collect();
    if mine.is_empty() {
        return Ok(Decimal::ZERO);
    }
    let docs = invoices::load_all(st, ctx).await?;
    let mut out = Decimal::ZERO;
    for o in mine {
        let billing = less.filter(|l| l.0 == o.id).map_or(Decimal::ZERO, |l| l.1);
        out += (unbilled_aed(o, &docs) - billing).max(Decimal::ZERO);
    }
    Ok(out)
}

/// draft → confirmed (the buyer is frozen; stock is reserved), confirmed → closed (what is not delivered is
/// no longer expected; reservations end) and back, draft or confirmed → cancelled or back to draft while
/// nothing is delivered or invoiced (draft notes of a cancelled order are cancelled with it). Draft invoices of an order
/// being cancelled are named (`409 open_drafts`) and go to the trash with it on `delete_drafts`: none can be issued.
pub async fn change_status(st: &AppState, ctx: &CompanyCtx, id: Uuid, to: &str) -> AppResult<Value> {
    let req = StatusIn { status: to.into(), ..Default::default() };
    change_status_with(st, ctx, id, req, None).await
}

/// [`change_status`] as a page asks for it, of the version it showed (`seen`).
async fn change_status_with(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    req: StatusIn,
    seen: Option<OffsetDateTime>,
) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let (to, delete_drafts) = (req.status.as_str(), req.delete_drafts);
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &[id]).await?;
    let b = Book::load(st, ctx).await?;
    let mut o = load_order(st, ctx, id).await?;
    v::check_seen(seen, o.updated_at)?;
    let from = o.status.clone();
    let mine = || b.invoices.iter().filter(|s| s.doc.input.sales_order_id == Some(id));
    match (from.as_str(), to) {
        ("draft", "confirmed") => {
            o.doc.confirmed_at = Some(now());
            o.doc.customer = customers::load(&st.db, ctx, o.doc.input.customer_id.unwrap_or_default()).await.ok();
        }
        ("confirmed", "closed") => o.doc.closed_at = Some(now()),
        ("closed", "confirmed") => o.doc.closed_at = None,
        ("confirmed", "draft") if untouched(&o, &b) => {
            o.doc.customer = None;
            o.doc.confirmed_at = None;
        }
        ("draft", "cancelled") | ("confirmed", "cancelled")
            if from == "draft" || !delivers(&o, &b) && !mine().any(Stored::issued) =>
        {
            let drafts: Vec<&Stored> = mine().filter(|s| !s.issued() && s.kind == "invoice").collect();
            if let Some(shown) = &req.drafts
                && (shown.len() != drafts.len() || drafts.iter().any(|d| !shown.contains(&d.id)))
            {
                return Err(v::record_changed());
            }
            if !drafts.is_empty() && !delete_drafts {
                let name = |s: &&Stored| {
                    let (i, t) = (&s.doc.input, s.doc.totals());
                    format!("{} {} of {}", i.currency, crate::sales::grouped(t.tax_inclusive), i.issue_date)
                };
                let named = drafts.iter().map(name).collect::<Vec<_>>().join(", ");
                return Err(AppError::conflict(
                    "open_drafts",
                    format!("This order has draft invoices ({named}): delete them with it"),
                ));
            }
            for s in drafts {
                crate::trash::move_in(&mut tx, ctx, "invoice", s.id).await?;
            }
            o.doc.cancelled_at = Some(now());
            sqlx::query(
                "UPDATE delivery_notes SET status = 'cancelled', updated_at = now() WHERE sales_order_id = $1 AND status = 'draft'",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        (_, "confirmed" | "closed" | "cancelled" | "draft") => {
            return Err(AppError::conflict("status", format!("Not possible while it is {from}")));
        }
        _ => return Err(AppError::field("status", "invalid")),
    }
    // A closed order held no credit. Restore just its unbilled commitment, using the
    // same customer lock and policy as a first confirmation. Keep its original buyer.
    if to == "confirmed" {
        commit_credit(st, ctx, &mut tx, &mut o, &b.invoices, Decimal::ZERO, req.credit_override_reason.as_deref())
            .await?;
    }
    o.status = to.into();
    save_order(&mut tx, ctx, &mut o).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "sales_order.status", json!({ "sales_order_id": id, "status": to })).await;
    if to == "confirmed" {
        crate::statements::audit_check(st, ctx, o.doc.credit_check.as_ref(), o.doc.input.customer_id, id).await;
    }
    if to == "confirmed" && from == "draft" {
        let data = json!({ "object": "sales_order", "id": id, "number": o.number, "status": "confirmed" });
        crate::webhooks::emit(st, ctx.id, "sales_order.confirmed", data).await;
        crate::rules::emit(st, ctx.id, "sales_order", id, "confirmed", &[], &[]).await;
    }
    crate::portal::touch(st, ctx, o.doc.input.customer_id).await;
    crate::sales::refresh_share(st, ctx, crate::sales::DocKind::Order, id).await;
    order_out(st, ctx, id).await
}

async fn set_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<StatusIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(change_status_with(&st, &ctx, id, req, seen).await?))
}

/// Records that the order was emailed to the customer with `terms`; `false`: it says something else by now.
pub(crate) async fn mark_sent(st: &AppState, ctx: &CompanyCtx, id: Uuid, terms: &Value) -> AppResult<bool> {
    let mut o = load_order(st, ctx, id).await?;
    if json!(o.doc.input) != *terms {
        return Ok(false);
    }
    if o.doc.sent_at.is_none() {
        o.doc.sent_at = Some(now());
        let mut tx = ctx.begin(&st.db).await?;
        save_order(&mut tx, ctx, &mut o).await?;
        tx.commit().await?;
    }
    Ok(true)
}

/// The order made from a quote, if any.
pub async fn of_quote(st: &AppState, ctx: &CompanyCtx, quote: Uuid) -> AppResult<Option<Value>> {
    Ok(sqlx::query("SELECT id, number FROM sales_orders WHERE company_id = $1 AND quote_id = $2")
        .bind(ctx.id)
        .bind(quote)
        .fetch_optional(&st.db)
        .await?
        .map(|r| json!({ "id": r.get::<Uuid, _>("id"), "number": r.get::<String, _>("number") })))
}

async fn invoice_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(req): InputOr<ProgressIn>,
) -> AppResult<Response> {
    let inv = invoice_order(&st, &ctx, id, req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "invoice_id": inv }))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VariationIn {
    lines: Vec<Line>,
    /// Raising the order past the customer's credit limit or hold: an owner's or admin's reason.
    credit_override_reason: Option<String>,
}

/// An approved variation (B151): lines added to a confirmed order. Its lines, deliveries and invoices so far stay; the
/// contract value grows and later certificates bill the new lines too.
async fn variation_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<VariationIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    if req.lines.is_empty() {
        return Err(AppError::field("lines", "required"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, &ctx, &[id]).await?;
    let mut o = load_order(&st, &ctx, id).await?;
    v::check_seen(seen, o.updated_at)?;
    if o.status != "confirmed" {
        return Err(AppError::conflict("status", "Variations are added to confirmed orders"));
    }
    let before = o.doc.input.lines.len();
    let mut input = o.doc.input.clone();
    input.lines.extend(req.lines);
    let checked = checked_input(&st, &ctx, input).await.map_err(|e| match e {
        // Errors name the request's lines, not the order's.
        AppError::Validation(fields) => AppError::Validation(
            fields
                .into_iter()
                .map(|(f, c)| match f.strip_prefix("lines.").and_then(|r| r.split_once('.')) {
                    Some((n, rest)) if n.parse::<usize>().is_ok_and(|n| n >= before) => {
                        (format!("lines.{}.{rest}", n.parse::<usize>().unwrap_or(0) - before), c)
                    }
                    _ => (f, c),
                })
                .collect(),
        ),
        e => e,
    })?;
    let docs = invoices::load_all(&st, &ctx).await?;
    let held = unbilled_aed(&o, &docs);
    // The order's own lines never change.
    o.doc.input.lines.extend(checked.lines.into_iter().skip(before));
    let raised = unbilled_aed(&o, &docs) > held;
    if raised {
        let reason = req.credit_override_reason.as_deref();
        commit_credit(&st, &ctx, &mut tx, &mut o, &docs, held, reason).await?;
    }
    save_order(&mut tx, &ctx, &mut o).await?;
    tx.commit().await?;
    if raised {
        crate::statements::audit_check(&st, &ctx, o.doc.credit_check.as_ref(), o.doc.input.customer_id, id).await;
    }
    ctx.audit(
        &st.db,
        "sales_order.variation",
        json!({ "sales_order_id": id, "lines": o.doc.input.lines.len() - before }),
    )
    .await;
    crate::rules::emit(&st, ctx.id, "sales_order", id, "updated", &[], &[]).await;
    Ok(Json(order_out(&st, &ctx, id).await?))
}

async fn deposit_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DepositIn>,
) -> AppResult<Response> {
    let s = request_deposit(&st, &ctx, id, req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "invoice_id": s.id }))).into_response())
}

// ---------------------------------------------------------------------------
// Delivery notes
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct NoteLineIn {
    pub line: Option<u32>,
    pub item_id: Option<Uuid>,
    pub description: String,
    pub quantity: Decimal,
    pub unit_code: String,
    /// Batches, serials and bins to take; the rest of a batch line first expiry first out on delivery.
    pub lots: Vec<LotLine>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct NoteIn {
    pub customer_id: Option<Uuid>,
    pub date: Option<String>,
    pub location_id: Option<Uuid>,
    pub purchase_order: Option<String>,
    pub notes: Option<String>,
    pub lines: Vec<NoteLineIn>,
    pub custom_fields: Values,
}

/// Lines of a note: an order's (each an order line's goods, at most what is still to deliver) or its own
/// (catalogue items or free text).
async fn checked_note(
    st: &AppState,
    ctx: &CompanyCtx,
    req: &NoteIn,
    order: Option<(&Order, &Book)>,
    me: Option<Uuid>,
) -> AppResult<NoteDoc> {
    let mut e = Errors::default();
    let date = req.date.clone().unwrap_or_else(|| invoices::today().to_string());
    if v::parse_date(&date).is_none() {
        e.add("date", "invalid_date");
    }
    e.opt_text("purchase_order", &req.purchase_order, 100);
    e.opt_text("notes", &req.notes, 2000);
    if req.lines.is_empty() {
        e.add("lines", "required");
    }
    if req.lines.len() > MAX_LINES {
        e.add("lines", "too_long");
    }
    let items = crate::items::load_items(st, ctx).await?;
    let mut lines = Vec::new();
    let mut asked: HashMap<u32, Decimal> = HashMap::new();
    for (i, l) in req.lines.iter().enumerate() {
        let f = |k: &str| format!("lines.{i}.{k}");
        if l.quantity <= Decimal::ZERO {
            e.add(f("quantity"), "out_of_range");
        } else {
            e.decimal(&f("quantity"), l.quantity, Decimal::ZERO, Decimal::from(1_000_000_000), 4);
        }
        // Batches, serials and bins to take: their shape now, their stock when the goods leave (`mark_delivered`).
        let mut lots = l.lots.clone();
        LotLine::normalize(&mut lots);
        LotLine::check(&lots, &mut e, &f("lots."));
        if LotLine::total(&lots) > l.quantity {
            e.add(f("lots"), "mismatch");
        }
        match order {
            Some((o, b)) => {
                let Some((n, ol)) = l
                    .line
                    .and_then(|n| o.doc.input.lines.get(n as usize).map(|ol| (n, ol)))
                    .filter(|(_, ol)| goods(ol))
                else {
                    e.add(f("line"), "invalid");
                    continue;
                };
                let total = asked.entry(n).or_default();
                *total = total.saturating_add(l.quantity); // an out-of-range quantity is refused above
                if *total > ol.quantity - b.tally(o.key(n as usize)).delivered {
                    e.add(f("quantity"), "out_of_range");
                }
                lines.push(DeliveryLine {
                    line: Some(n),
                    item_id: ol.item_id,
                    description: ol.description.clone(),
                    quantity: l.quantity,
                    unit_code: ol.unit_code.clone(),
                    lots,
                    components: Vec::new(),
                    dims: Default::default(),
                    unit_price: None,
                });
            }
            None => {
                let item = l.item_id.map(|id| items.iter().find(|x| x.id == id));
                let item = match item {
                    Some(None) => {
                        e.add(f("item_id"), "invalid");
                        continue;
                    }
                    Some(Some(x)) if x.data.excise.is_some() => {
                        e.add(f("item_id"), "excise_goods");
                        continue;
                    }
                    Some(x) => x,
                    None => None,
                };
                let description = if l.description.is_empty() {
                    item.map(|x| {
                        x.data.description.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| x.data.name.clone())
                    })
                    .unwrap_or_default()
                } else {
                    l.description.clone()
                };
                e.text(&f("description"), &description, 1, 1000);
                let mut unit = l.unit_code.to_ascii_uppercase();
                if unit.is_empty() {
                    unit = item.map_or_else(|| "C62".into(), |x| x.data.unit_code.clone());
                }
                if !(1..=3).contains(&unit.len()) || !unit.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    e.add(f("unit_code"), "invalid");
                }
                lines.push(DeliveryLine {
                    line: None,
                    item_id: l.item_id,
                    description,
                    quantity: l.quantity,
                    unit_code: unit,
                    lots,
                    components: Vec::new(),
                    dims: Default::default(),
                    unit_price: None,
                });
            }
        }
    }
    let customer_id = match order {
        Some((o, _)) => o.doc.input.customer_id,
        None => req.customer_id,
    };
    match customer_id {
        None => e.add("customer_id", "required"),
        Some(c) => {
            customers::of_document(&st.db, ctx, c).await?;
        }
    }
    e.finish()?;
    if let Some(loc) = req.location_id {
        inventory::location_for(st, ctx, Some(loc)).await?;
    }
    Ok(NoteDoc {
        customer_id,
        date,
        location_id: req.location_id.or(order.and_then(|(o, _)| o.doc.input.location_id)),
        purchase_order: req.purchase_order.clone().or(order.and_then(|(o, _)| o.doc.input.purchase_order.clone())),
        notes: req.notes.clone(),
        lines,
        created_by: me,
        custom_fields: req.custom_fields.clone(),
        ..Default::default()
    })
}

/// A new draft note, not yet stored ([`insert_note`]).
fn new_note(doc: NoteDoc, order: Option<Uuid>) -> Note {
    let now = OffsetDateTime::now_utc();
    Note {
        id: Uuid::now_v7(),
        number: String::new(),
        status: "draft".into(),
        order_id: order,
        doc,
        created_at: now,
        updated_at: now,
    }
}

/// Numbers and inserts a new note on the caller's transaction; [`note_created`] after the commit.
async fn insert_note(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, n: &mut Note) -> AppResult<()> {
    let seq: i64 = sqlx::query_scalar(
        "UPDATE companies SET delivery_note_seq = delivery_note_seq + 1 WHERE id = $1 RETURNING delivery_note_seq",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    n.number = format!("DN-{seq:05}");
    (n.created_at, n.updated_at) = sqlx::query_as(
        "INSERT INTO delivery_notes (id, company_id, number, sales_order_id, status, data) VALUES ($1, $2, $3, $4, $5, $6) \
         RETURNING created_at, updated_at",
    )
    .bind(n.id)
    .bind(ctx.id)
    .bind(&n.number)
    .bind(n.order_id)
    .bind(&n.status)
    .bind(seal_doc(&ctx.dek, NOTES, n.id, &n.doc))
    .fetch_one(&mut *tx)
    .await?;
    Ok(())
}

async fn note_created(st: &AppState, ctx: &CompanyCtx, n: &Note) {
    let event = json!({ "delivery_note_id": n.id, "sales_order_id": n.order_id });
    ctx.audit(&st.db, "delivery_note.created", event).await;
    crate::rules::emit(st, ctx.id, "delivery_note", n.id, "created", &[], &[]).await;
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct QtyIn {
    pub line: u32,
    pub quantity: Decimal,
    pub lots: Vec<LotLine>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DeliverIn {
    pub date: Option<String>,
    pub location_id: Option<Uuid>,
    /// Default: every goods line still to deliver, in full.
    pub lines: Option<Vec<QtyIn>>,
    pub notes: Option<String>,
    /// Mark it delivered at once (stock leaves now), else a draft to check first.
    pub deliver: bool,
    /// The note's custom fields (checked like a new note's).
    pub custom_fields: Values,
    /// `updated_at` of the order the page showed.
    pub updated_at: Option<String>,
}

/// A delivery note for a confirmed order: what is still to deliver, or the given quantities. Under the order's
/// lock, so an edit or a cancellation committed meanwhile is seen; delivered at once, it is made only if the
/// goods leave.
pub async fn deliver_order(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: DeliverIn) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &[id]).await?;
    let b = Book::load(st, ctx).await?;
    let o = b.order(id).ok_or_else(AppError::not_found)?;
    v::check_seen(v::version(&req.updated_at)?, o.updated_at)?;
    if o.status != "confirmed" {
        return Err(AppError::conflict("status", "Only confirmed orders are delivered"));
    }
    let lines: Vec<NoteLineIn> = match req.lines {
        Some(list) => list
            .into_iter()
            .map(|q| NoteLineIn { line: Some(q.line), quantity: q.quantity, lots: q.lots, ..Default::default() })
            .collect(),
        None => o
            .doc
            .input
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| goods(l))
            .map(|(i, l)| (i, l.quantity - b.tally(o.key(i)).delivered))
            .filter(|(_, q)| *q > Decimal::ZERO)
            .map(|(i, q)| NoteLineIn { line: Some(i as u32), quantity: q, ..Default::default() })
            .collect(),
    };
    if lines.is_empty() {
        return Err(AppError::conflict("nothing_to_deliver", "Everything on this order is delivered"));
    }
    let mut input = NoteIn {
        date: req.date.clone(),
        location_id: req.location_id,
        notes: req.notes,
        lines,
        custom_fields: req.custom_fields,
        ..Default::default()
    };
    cf::check(st, ctx, "delivery_note", None, &mut input.custom_fields).await?;
    let doc = checked_note(st, ctx, &input, Some((o, &b)), Some(ctx.auth.user_id)).await?;
    let mut n = new_note(doc, Some(o.id));
    // The goods leave before the note takes its number: the lot lock before the company row, as on issue.
    if req.deliver {
        deliver_in(st, ctx, &mut tx, &mut n, req.date).await?;
    }
    insert_note(&mut tx, ctx, &mut n).await?;
    tx.commit().await?;
    note_created(st, ctx, &n).await;
    if req.deliver {
        note_delivered(st, ctx, &n).await;
    }
    Ok(n.id)
}

/// Draft → delivered: the goods leave stock at the note's location (else the member's default) on its date,
/// which must be after any closed period (its cost of sales lands there) and not in the future. An order's
/// quantities are checked again under its lock, so two notes never deliver the same units.
async fn mark_delivered(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    date: Option<String>,
    seen: Option<OffsetDateTime>,
) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let order = load_note(st, ctx, id).await?.order_id;
    lock(&mut tx, ctx, &[order.unwrap_or(id), id]).await?;
    let mut n = load_note(st, ctx, id).await?;
    v::check_seen(seen, n.updated_at)?;
    deliver_in(st, ctx, &mut tx, &mut n, date).await?;
    save_note(&mut tx, ctx, &mut n).await?;
    tx.commit().await?;
    note_delivered(st, ctx, &n).await;
    Ok(())
}

/// What a unit of a standalone note's line sells at on `day` from the customer's `list`, in AED only.
fn listed(
    lists: &[crate::pricing::PriceList],
    list: Option<Uuid>,
    items: &[crate::items::Item],
    l: &DeliveryLine,
    quantity: Decimal,
    day: Date,
) -> Option<Decimal> {
    let item = items.iter().find(|x| Some(x.id) == l.item_id)?;
    let (price, currency, _) = crate::pricing::price_for(lists, list, item, quantity, day);
    (currency == "AED").then_some(price)
}

/// [`mark_delivered`] on the caller's transaction, which holds the order's (or the note's) lock; the caller
/// stores the note.
async fn deliver_in(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    n: &mut Note,
    date: Option<String>,
) -> AppResult<()> {
    if n.status != "draft" {
        return Err(AppError::conflict("status", format!("Not possible while it is {}", n.status)));
    }
    let day = match date.filter(|d| !d.is_empty()) {
        Some(d) => v::parse_date(&d).ok_or_else(|| AppError::field("date", "invalid_date"))?,
        None => n.date().unwrap_or_else(invoices::today),
    };
    if day > invoices::today() {
        return Err(AppError::field("date", "out_of_range"));
    }
    crate::items::ensure_after_locked(st, ctx, day).await?;
    n.doc.date = day.to_string();
    n.doc.location_id = Some(inventory::location_for(st, ctx, n.doc.location_id).await?);
    no_excise(st, ctx, n.doc.lines.iter().map(|l| l.item_id)).await?;
    let mut order = Vec::new();
    if let Some(oid) = n.order_id {
        let b = Book::load(st, ctx).await?;
        let o = b.order(oid).ok_or_else(AppError::not_found)?;
        order.clone_from(&o.doc.input.lines);
        if o.status != "confirmed" {
            return Err(AppError::conflict("status", "Only confirmed orders are delivered"));
        }
        let mut asked: HashMap<u32, Decimal> = HashMap::new();
        for (i, l) in n.doc.lines.iter().enumerate() {
            let k = l.line.unwrap_or_default();
            let total = asked.entry(k).or_default();
            *total += l.quantity;
            let ordered = o.doc.input.lines.get(k as usize).map(|x| x.quantity).unwrap_or_default();
            if *total > ordered - b.tally(o.key(k as usize)).delivered {
                return Err(AppError::field(format!("lines.{i}.quantity"), "out_of_range"));
            }
        }
    }
    // Which batches, serials and bins leave (named ones must be there; the rest of a batch line first expiry
    // first out, never an expired batch) and what a kit issues: frozen on the note, as an issued invoice does.
    let catalogue = crate::items::load_items(st, ctx).await?;
    for l in &mut n.doc.lines {
        let kit = l.item_id.and_then(|id| catalogue.iter().find(|x| x.id == id)).filter(|x| x.data.is_kit());
        l.components = kit.map(|k| k.data.components.clone()).unwrap_or_default();
    }
    let location = n.doc.location_id.unwrap_or_default();
    let wants = n
        .doc
        .lines
        .iter_mut()
        .enumerate()
        .filter_map(|(i, l)| {
            Some(crate::lots::Want {
                item_id: l.item_id?,
                quantity: -l.quantity,
                lots: &mut l.lots,
                field: format!("lines.{i}.lots"),
            })
        })
        .collect();
    crate::lots::resolve(st, ctx, tx, location, day, wants, false).await?;
    if n.doc.customer.is_none() {
        n.doc.customer = customers::load(&st.db, ctx, n.doc.customer_id.unwrap_or_default()).await.ok();
    }
    // Its cost of sales goes where the order line's revenue goes, else to the item's, the customer's and the
    // location's dimensions, as an invoice line's would (`invoices::line_accounts`); frozen with the goods (B115).
    let all = crate::dimensions::load(st, ctx).await?;
    if !all.is_empty() {
        let places = inventory::load_locations(st, ctx).await?;
        let none = crate::dimensions::Dims::new();
        let place = places.iter().find(|x| Some(x.id) == n.doc.location_id).map_or(&none, |x| &x.data.dims);
        let customer = n.doc.customer.as_ref().map_or(&none, |c| &c.data.dims);
        for l in &mut n.doc.lines {
            let ordered = l.line.and_then(|k| order.get(k as usize)).map_or(&none, |x| &x.dims);
            let item = l.item_id.and_then(|id| catalogue.iter().find(|x| x.id == id)).map_or(&none, |x| &x.data.dims);
            l.dims.clear();
            crate::dimensions::fill(&all, &mut l.dims, &[ordered, item, customer, place]);
        }
    }
    // The customer's list today says what they sold at on their day, whatever list the customer has when they are billed.
    if n.order_id.is_none() {
        let lists = crate::pricing::load_all(st, ctx).await?;
        let list = n.doc.customer.as_ref().and_then(|c| c.data.price_list_id);
        for l in &mut n.doc.lines {
            l.unit_price = listed(&lists, list, &catalogue, l, l.quantity, day);
        }
    }
    n.doc.delivered_at = Some(now());
    n.doc.delivered_by = Some(ctx.auth.name.clone());
    n.status = "delivered".into();
    let details = json!({ "delivery_note_id": n.id, "sales_order_id": n.order_id });
    ctx.audit_tx(tx, "delivery_note.delivered", details).await
}

async fn note_delivered(st: &AppState, ctx: &CompanyCtx, n: &Note) {
    let data = json!({ "object": "delivery_note", "id": n.id, "number": n.number, "status": "delivered",
                       "sales_order_id": n.order_id, "date": n.doc.date });
    crate::webhooks::emit(st, ctx.id, "delivery_note.delivered", data).await;
    crate::rules::emit(st, ctx.id, "delivery_note", n.id, "delivered", &[], &[]).await;
    crate::portal::touch(st, ctx, n.doc.customer_id).await;
}

/// A draft is dropped; a delivered note is undone (its goods count as never having left) only while
/// nothing it delivered is invoiced or on a draft invoice, and after any closed period.
async fn cancel(st: &AppState, ctx: &CompanyCtx, id: Uuid, seen: Option<OffsetDateTime>) -> AppResult<()> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let first = load_note(st, ctx, id).await?;
    lock(&mut tx, ctx, &[first.order_id.unwrap_or(id), id]).await?;
    let b = Book::load(st, ctx).await?;
    let mut n = load_note(st, ctx, id).await?;
    v::check_seen(seen, n.updated_at)?;
    match n.status.as_str() {
        "draft" => {}
        "delivered" => {
            let day = n.date().unwrap_or_else(invoices::today);
            crate::items::ensure_after_locked(st, ctx, day).await?;
            // Invoices took this note's batches and serials (`InvoiceDoc::billed_deliveries`), and drafts will take the
            // earliest that wait: every unit of it must still wait for an invoice.
            let waiting = b.waiting(true);
            let billed = n.doc.lines.iter().enumerate().any(|(i, l)| {
                let open = waiting.iter().filter(|w| w.note == n.id && w.line == i).map(|w| w.quantity);
                open.sum::<Decimal>() != l.quantity
            });
            if billed {
                return Err(AppError::conflict(
                    "invoiced",
                    "Goods of this note are invoiced: issue a credit note for returns",
                ));
            }
            // Its units come back: under the lot lock, no serial of it may be in stock again meanwhile.
            let mut lots: Vec<Vec<LotLine>> = n.doc.lines.iter().map(|l| l.lots.clone()).collect();
            let wants = n
                .doc
                .lines
                .iter()
                .zip(lots.iter_mut())
                .enumerate()
                .filter_map(|(i, (l, lots))| {
                    Some(crate::lots::Want {
                        item_id: l.item_id?,
                        quantity: l.quantity,
                        lots,
                        field: format!("lines.{i}.lots"),
                    })
                })
                .collect();
            let location = n.doc.location_id.unwrap_or_default();
            crate::lots::resolve(st, ctx, &mut tx, location, day, wants, true).await?;
        }
        s => return Err(AppError::conflict("status", format!("Not possible while it is {s}"))),
    }
    n.status = "cancelled".into();
    save_note(&mut tx, ctx, &mut n).await?;
    ctx.audit_tx(&mut tx, "delivery_note.cancelled", json!({ "delivery_note_id": id })).await?;
    tx.commit().await?;
    crate::portal::touch(st, ctx, n.doc.customer_id).await;
    Ok(())
}

fn note_doc_json(n: &Note, b: &Book, today: Date) -> Value {
    let mut out = serde_json::to_value(&n.doc).expect("note serialises");
    let obj = out.as_object_mut().expect("note is an object");
    obj.remove("created_by");
    // A delivery note states no prices (`note_json` gives them to members).
    for l in obj.get_mut("lines").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(l) = l.as_object_mut() {
            l.remove("unit_price");
        }
    }
    let waiting = b.waiting(false);
    let (invoiced, due) = b.note_state(n, &waiting);
    obj.insert("id".into(), json!(n.id));
    obj.insert("kind".into(), json!("delivery_note"));
    obj.insert("number".into(), json!(n.number));
    obj.insert("status".into(), json!(n.status));
    obj.insert("sales_order_id".into(), json!(n.order_id));
    obj.insert("order_number".into(), json!(n.order_id.and_then(|o| b.order(o)).map(|o| &o.number)));
    if n.doc.customer.is_none() {
        obj.insert("customer".into(), json!(b.note_customer(n)));
    }
    obj.insert("invoiced".into(), json!(invoiced));
    obj.insert("deadline".into(), json!(due.map(|d| d.to_string())));
    obj.insert("overdue".into(), json!(due.is_some_and(|d| today > d)));
    obj.insert("created_at".into(), json!(rfc3339(n.created_at)));
    obj.insert("updated_at".into(), json!(rfc3339(n.updated_at)));
    out
}

fn note_json(n: &Note, b: &Book) -> Value {
    let today = invoices::today();
    let mut out = note_doc_json(n, b, today);
    let lines: Vec<Value> = n
        .doc
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut x = json!(l);
            x["invoiced"] = json!(b.invoiced(n.id, i));
            x
        })
        .collect();
    out["lines"] = json!(lines);
    let keys: Vec<OrderLine> = n.doc.lines.iter().enumerate().map(|(i, l)| n.key(i, l)).collect();
    let invoices: Vec<Value> = b
        .invoices
        .iter()
        .filter(|s| {
            s.kind == "invoice" && s.doc.input.lines.iter().any(|l| l.order_line.is_some_and(|k| keys.contains(&k)))
        })
        .map(|s| json!({ "id": s.id, "number": s.number, "status": s.status }))
        .collect();
    out["invoices"] = json!(invoices);
    out
}

async fn note_out(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let b = Book::load(st, ctx).await?;
    let n = b.notes.iter().find(|n| n.id == id).ok_or_else(AppError::not_found)?;
    Ok(note_json(n, &b))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoteListQuery {
    /// `to_invoice`: delivered notes with goods still to invoice.
    filter: Option<String>,
}

async fn list_notes(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<NoteListQuery>,
) -> AppResult<Json<Vec<Value>>> {
    let b = Book::load(&st, &ctx).await?;
    let (waiting, today) = (b.waiting(false), invoices::today());
    let list = b
        .notes
        .iter()
        .map(|n| {
            let (invoiced, due) = b.note_state(n, &waiting);
            let customer = b.note_customer(n);
            json!({
                "id": n.id, "number": n.number, "status": n.status, "date": n.doc.date, "customer_id": n.doc.customer_id,
                "customer_name": customer.map(|c| c.data.name.as_str()).unwrap_or(""), "sales_order_id": n.order_id,
                "order_number": n.order_id.and_then(|o| b.order(o)).map(|o| &o.number), "lines": n.doc.lines.len(),
                "invoiced": invoiced, "deadline": due.map(|d| d.to_string()), "overdue": due.is_some_and(|d| today > d),
                "received": n.doc.proof.is_some(),
            })
        })
        .filter(|x| q.filter.as_deref() != Some("to_invoice") || !x["deadline"].is_null())
        .collect();
    Ok(Json(list))
}

async fn create_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<NoteIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    cf::check(&st, &ctx, "delivery_note", None, &mut req.custom_fields).await?;
    let doc = checked_note(&st, &ctx, &req, None, Some(ctx.auth.user_id)).await?;
    let mut n = new_note(doc, None);
    let mut tx = ctx.begin(&st.db).await?;
    insert_note(&mut tx, &ctx, &mut n).await?;
    tx.commit().await?;
    note_created(&st, &ctx, &n).await;
    Ok((StatusCode::CREATED, Json(note_out(&st, &ctx, n.id).await?)).into_response())
}

async fn read_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(note_out(&st, &ctx, id).await?))
}

async fn update_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<NoteIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let b = Book::load(&st, &ctx).await?;
    let mut n = load_note(&st, &ctx, id).await?;
    v::check_seen(seen, n.updated_at)?;
    if n.status != "draft" {
        return Err(AppError::conflict("status", "Only drafts can be edited"));
    }
    let fields = cf::check(&st, &ctx, "delivery_note", Some(id), &mut req.custom_fields).await?;
    let order = n.order_id.and_then(|o| b.order(o)).map(|o| (o, &b));
    let mut doc = checked_note(&st, &ctx, &req, order, n.doc.created_by).await?;
    doc.proof = n.doc.proof.take();
    n.doc = doc;
    let mut tx = ctx.begin(&st.db).await?;
    save_note(&mut tx, &ctx, &mut n).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "delivery_note.updated", json!({ "delivery_note_id": id })).await;
    crate::rules::emit(&st, ctx.id, "delivery_note", id, "updated", &fields, &[]).await;
    Ok(Json(note_out(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DateIn {
    date: Option<String>,
}

async fn deliver_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<DateIn>,
) -> AppResult<Json<Value>> {
    mark_delivered(&st, &ctx, id, req.date, seen).await?;
    Ok(Json(note_out(&st, &ctx, id).await?))
}

async fn cancel_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(shown): InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    cancel(&st, &ctx, id, v::version(&shown.updated_at)?).await?;
    Ok(Json(note_out(&st, &ctx, id).await?))
}

async fn deliver_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DeliverIn>,
) -> AppResult<Response> {
    let note = deliver_order(&st, &ctx, id, req).await?;
    Ok((StatusCode::CREATED, Json(note_out(&st, &ctx, note).await?)).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ProofIn {
    received_by: String,
    received_at: Option<String>,
    /// A photo or drawn signature as a data URL (PNG, JPEG or WebP, ≤ 2 MB).
    file: Option<String>,
}

/// Records who received the goods, once (it is the evidence of the delivery, so it is never replaced).
async fn record_proof(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ProofIn>,
) -> AppResult<Json<Value>> {
    use base64::Engine;
    ctx.require(Role::Accountant)?;
    let mut n = load_note(&st, &ctx, id).await?;
    if n.status != "delivered" {
        return Err(AppError::conflict("status", "Record the proof once the goods are delivered"));
    }
    if n.doc.proof.is_some() {
        return Err(AppError::conflict("proof_recorded", "The proof of delivery is already recorded"));
    }
    let mut e = Errors::default();
    e.text("received_by", &req.received_by, 1, 200);
    let at = req.received_at.clone().unwrap_or_else(|| invoices::today().to_string());
    match v::parse_date(&at) {
        None => e.add("received_at", "invalid_date"),
        Some(d) if d > invoices::today() || n.date().is_some_and(|x| d < x) => e.add("received_at", "out_of_range"),
        _ => {}
    }
    let file = req.file.as_deref().map(|url| {
        let bytes = url
            .strip_prefix("data:")
            .and_then(|r| r.split_once(";base64,"))
            .and_then(|(_, b64)| base64::engine::general_purpose::STANDARD.decode(b64).ok());
        match bytes {
            Some(b) if b.len() > MAX_PROOF => Err("image_too_large"),
            Some(b) => crate::company::image_type(&b).map(|m| (b, m)).ok_or("invalid_image"),
            None => Err("invalid_image"),
        }
    });
    let file = match file {
        Some(Err(code)) => {
            e.add("file", code);
            None
        }
        Some(Ok(f)) => Some(f),
        None => None,
    };
    e.finish()?;
    n.doc.proof = Some(Proof {
        received_by: req.received_by,
        received_at: at,
        file: file.as_ref().map(|f| f.1.to_string()),
        recorded_by: ctx.auth.name.clone(),
        recorded_at: now(),
    });
    let mut tx = ctx.begin(&st.db).await?;
    save_note(&mut tx, &ctx, &mut n).await?;
    if let Some((bytes, _)) = &file {
        sqlx::query("UPDATE delivery_notes SET pod_file_enc = $2 WHERE id = $1")
            .bind(id)
            .bind(crypto::encrypt(&ctx.dek, format!("delivery_notes-file:{id}").as_bytes(), bytes))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "delivery_note.proof_recorded", json!({ "delivery_note_id": id, "file": file.is_some() })).await;
    crate::portal::touch(&st, &ctx, n.doc.customer_id).await;
    Ok(Json(note_out(&st, &ctx, id).await?))
}

async fn proof_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let n = load_note(&st, &ctx, id).await?;
    let mime = n.doc.proof.and_then(|p| p.file).ok_or_else(AppError::not_found)?;
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT pod_file_enc FROM delivery_notes WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    let enc = enc.ok_or_else(AppError::not_found)?;
    let bytes = crypto::decrypt(&ctx.dek, format!("delivery_notes-file:{id}").as_bytes(), &enc)?.to_vec();
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

/// A draft invoice of a delivered note's goods not yet invoiced: an order's note bills its order (every
/// delivery of it); a standalone note its own lines at the prices of its day, dated with its delivery as the
/// date of supply (today, for what a credit note gave back). A catalogue price is taken in AED only (as the invoice editor does); a reverse-charge item
/// takes the editor's goods type and its barcode as the GTIN.
async fn invoice_from_note(st: &AppState, ctx: &CompanyCtx, id: Uuid, seen: Option<OffsetDateTime>) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let note = load_note(st, ctx, id).await?;
    v::check_seen(seen, note.updated_at)?;
    if let Some(o) = note.order_id {
        return invoice_order(st, ctx, o, ProgressIn::default()).await;
    }
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, ctx, &[id]).await?;
    let b = Book::load(st, ctx).await?;
    let n = b.notes.iter().find(|n| n.id == id).ok_or_else(AppError::not_found)?;
    v::check_seen(seen, n.updated_at)?;
    if n.status != "delivered" {
        return Err(AppError::conflict("status", "Deliver the goods first"));
    }
    let items = crate::items::load_items(st, ctx).await?;
    let vat = ctx.profile(&st.db).await?.vat_registered;
    let today = invoices::today();
    // At the prices the note was delivered at; an older one at those of the customer's list on that day (`pricing.rs`).
    let day = n.date().unwrap_or(today);
    let keys: Vec<OrderLine> = n.doc.lines.iter().enumerate().map(|(i, l)| n.key(i, l)).collect();
    let (group, quantities) = b.next_group(&keys, true, None);
    let lists = crate::pricing::load_all(st, ctx).await?;
    let list = match n.doc.customer_id {
        Some(c) => customers::load(&st.db, ctx, c).await.ok().and_then(|c| c.data.price_list_id),
        None => None,
    };
    let mut lines = Vec::new();
    for (i, l) in n.doc.lines.iter().enumerate() {
        let qty = quantities.get(&n.key(i, l)).copied().unwrap_or_default();
        if qty <= Decimal::ZERO {
            continue;
        }
        let item = l.item_id.and_then(|id| items.iter().find(|x| x.id == id));
        let reverse = item.filter(|x| x.data.tax_category == "AE");
        lines.push(Line {
            description: l.description.clone(),
            name: item.map(|x| x.data.name.clone()),
            item_type: item.map_or_else(|| "G".into(), |x| x.data.item_type.clone()),
            hs_code: item.and_then(|x| x.data.hs_code.clone()),
            service_code: item.and_then(|x| x.data.service_code.clone()),
            quantity: qty,
            unit_code: l.unit_code.clone(),
            unit_price: l.unit_price.or_else(|| listed(&lists, list, &items, l, qty, day)).unwrap_or_default(),
            tax_category: item
                .map_or_else(|| if vat { "S".into() } else { "O".into() }, |x| x.data.tax_category.clone()),
            exemption_code: item.and_then(|x| x.data.exemption_code.clone()),
            rc_goods_type: reverse.map(|_| "DL8.48.8.2".into()),
            gtin: reverse.and_then(|x| x.data.barcode.clone()),
            item_id: l.item_id,
            order_line: Some(n.key(i, l)),
            ..Default::default()
        });
    }
    if lines.is_empty() {
        return Err(AppError::conflict("nothing_to_invoice", "Everything on this note is invoiced"));
    }
    let input = InvoiceInput {
        customer_id: n.doc.customer_id,
        issue_date: today.to_string(),
        supply_date: Some(day).filter(|d| *d < today && group.is_some_and(|g| !g.again)).map(|d| d.to_string()),
        purchase_order: n.doc.purchase_order.clone(),
        location_id: n.doc.location_id,
        lines,
        // When the goods were delivered (IBT-072).
        delivery: Some(invoices::Delivery { date: Some(n.doc.date.clone()), ..Default::default() }),
        ..Default::default()
    };
    let inv = invoices::insert_draft_in(ctx, &mut tx, input).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv, "kind": "invoice", "delivery_note_id": id }))
        .await;
    Ok(inv)
}

async fn invoice_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(shown): InputOr<v::Shown>,
) -> AppResult<Response> {
    let inv = invoice_from_note(&st, &ctx, id, v::version(&shown.updated_at)?).await?;
    Ok((StatusCode::CREATED, Json(json!({ "invoice_id": inv }))).into_response())
}

// ---------------------------------------------------------------------------
// Printing, sharing, email, the customer portal
// ---------------------------------------------------------------------------

/// The order's or note's custom fields marked "print" (sales fields on an order, delivery fields on a note).
async fn printed(st: &AppState, ctx: &CompanyCtx, record: &str, values: &Values) -> AppResult<Vec<Attribute>> {
    Ok(cf::printed(st, ctx, &cf::load(st, ctx).await?, record, values).await)
}

fn order_print(o: &Order, seller: CompanyProfile, buyer: Option<Customer>, fields: Vec<Attribute>) -> pdf::Doc {
    pdf::Doc {
        kind: "sales_order".into(),
        draft: o.status == "draft",
        number: o.number.clone(),
        type_code: None,
        input: o.doc.input.clone(),
        seller,
        buyer,
        totals: o.totals(),
        pay_url: None,
        uuid: None,
        simplified: false,
        principal: None,
        fields,
        proforma: false,
    }
}

/// What a delivered line's units are, under its description: the batches or serial numbers (with how many
/// when more than one unit) and the bins they were picked from.
fn lot_attributes(l: &DeliveryLine) -> Vec<Attribute> {
    let lots: Vec<String> = l
        .lots
        .iter()
        .filter_map(|x| {
            let lot = x.lot.clone()?;
            Some(if x.quantity == Decimal::ONE { lot } else { format!("{lot} × {}", x.quantity.normalize()) })
        })
        .collect();
    let mut bins: Vec<String> = l.lots.iter().filter_map(|x| x.bin.clone()).collect();
    bins.dedup();
    let mut out = Vec::new();
    if !lots.is_empty() {
        let name = pdf::bi("Batch / serial", "الدفعة / الرقم التسلسلي");
        out.push(Attribute { name, name_ar: None, value: lots.join(", ") });
    }
    if !bins.is_empty() {
        out.push(Attribute { name: pdf::bi("Bin", "الرف"), name_ar: None, value: bins.join(", ") });
    }
    out
}

fn note_print(
    n: &Note,
    b: &Book,
    seller: CompanyProfile,
    location: Option<String>,
    fields: Vec<Attribute>,
) -> pdf::Doc {
    let mut text = Vec::new();
    let order = n.order_id.and_then(|o| b.order(o)).map(|o| format!("Sales order {}", o.number));
    let from = location.map(|l| format!("Ships from: {l}"));
    let head: Vec<String> = [order, from].into_iter().flatten().collect();
    if !head.is_empty() {
        text.push(head.join(" · "));
    }
    match &n.doc.proof {
        Some(p) => text.push(format!("Received by {} on {} / استلمها {} في {}", p.received_by, p.received_at, p.received_by, p.received_at)),
        None => text.push("Received by / المستلم: ____________________   Date / التاريخ: __________   Signature / التوقيع: ____________".into()),
    }
    text.extend(n.doc.notes.clone());
    let input = InvoiceInput {
        issue_date: n.doc.date.clone(),
        purchase_order: n.doc.purchase_order.clone(),
        notes: Some(text.join("\n")),
        lines: n
            .doc
            .lines
            .iter()
            .map(|l| Line {
                description: l.description.clone(),
                quantity: l.quantity,
                unit_code: l.unit_code.clone(),
                item_type: "G".into(),
                tax_category: "O".into(),
                attributes: lot_attributes(l),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    pdf::Doc {
        kind: "delivery_note".into(),
        draft: n.status == "draft",
        number: n.number.clone(),
        type_code: None,
        totals: calc::compute(&[], &[], Decimal::ONE),
        input,
        seller,
        buyer: b.note_customer(n).cloned(),
        pay_url: None,
        uuid: None,
        simplified: false,
        principal: None,
        fields,
        proforma: false,
    }
}

async fn location_name(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<Option<String>> {
    let Some(id) = id else { return Ok(None) };
    let list = inventory::load_locations(st, ctx).await?;
    Ok(list.iter().find(|l| l.id == id).map(inventory::Location::label))
}

/// What sharing and emailing need from an order or a delivery note (`sales::load_doc`).
pub(crate) async fn doc_view(st: &AppState, ctx: &CompanyCtx, kind: DocKind, id: Uuid) -> AppResult<DocView> {
    let b = Book::load(st, ctx).await?;
    let seller = ctx.profile(&st.db).await?;
    if kind == DocKind::Order {
        let o = b.order(id).ok_or_else(AppError::not_found)?;
        if o.status == "draft" || o.status == "cancelled" {
            return Err(AppError::conflict("not_confirmed", "Confirm the order before sending or sharing it"));
        }
        let buyer = o.customer(&b.customers).cloned();
        let t = o.totals();
        let fields = printed(st, ctx, "sales", &o.doc.input.custom_fields).await?;
        // What its PDF prints of the custom fields, as a quote's share link (`printed`); never the others.
        let mut json = crate::sales::for_customer(order_doc_json(o, &b));
        json["printed"] = json!(fields);
        return Ok(DocView {
            kind,
            id,
            number: o.number.clone(),
            json,
            customer_email: buyer.as_ref().and_then(|c| c.data.email.clone()),
            currency: o.doc.input.currency.clone(),
            total: t.tax_inclusive,
            balance: None,
            date: o.doc.input.due_date.clone(),
            pay_url: None,
            xml: None,
            print: order_print(o, seller.clone(), buyer, fields),
            seller,
            credit: false,
            version: o.updated_at,
            terms: json!(o.doc.input),
        });
    }
    let n = b.notes.iter().find(|n| n.id == id).ok_or_else(AppError::not_found)?;
    if n.status != "delivered" {
        return Err(AppError::conflict("not_delivered", "Deliver the goods before sending or sharing the note"));
    }
    let mut json = crate::sales::for_customer(note_doc_json(n, &b, invoices::today()));
    let fields = printed(st, ctx, "delivery", &n.doc.custom_fields).await?;
    json["printed"] = json!(fields);
    if let Some(p) = json.get_mut("proof").and_then(Value::as_object_mut) {
        p.remove("recorded_by");
    }
    let location = location_name(st, ctx, n.doc.location_id).await?;
    Ok(DocView {
        kind,
        id,
        number: n.number.clone(),
        json,
        customer_email: b.note_customer(n).and_then(|c| c.data.email.clone()),
        currency: "AED".into(),
        total: Decimal::ZERO,
        balance: None,
        date: Some(n.doc.date.clone()),
        pay_url: None,
        xml: None,
        print: note_print(n, &b, seller.clone(), location, fields),
        seller,
        credit: false,
        version: n.updated_at,
        terms: Value::Null,
    })
}

/// A portal entry: customer, document id, row, printable form.
pub(crate) type PortalDoc = (Uuid, Uuid, Value, pdf::Doc);

/// Confirmed (and closed) orders and delivered notes for the customer portal.
pub(crate) async fn portal_docs(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Vec<PortalDoc>, Vec<PortalDoc>)> {
    let b = Book::load(st, ctx).await?;
    let seller = ctx.profile(&st.db).await?;
    let mut orders = Vec::new();
    for o in b.orders.iter().filter(|o| o.open()) {
        let Some(c) = o.doc.input.customer_id else { continue };
        let (delivered, invoiced, _) = order_state(o, &b);
        let row = json!({
            "id": o.id, "number": o.number, "status": o.status, "issue_date": o.doc.input.issue_date,
            "delivery_date": o.doc.input.due_date, "currency": o.doc.input.currency, "total": o.totals().tax_inclusive,
            "delivered": delivered, "invoiced": invoiced,
        });
        let fields = printed(st, ctx, "sales", &o.doc.input.custom_fields).await?;
        orders.push((c, o.id, row, order_print(o, seller.clone(), o.customer(&b.customers).cloned(), fields)));
    }
    let locations = inventory::load_locations(st, ctx).await?;
    let mut notes = Vec::new();
    for n in b.notes.iter().filter(|n| n.status == "delivered") {
        let Some(c) = n.doc.customer_id else { continue };
        let row = json!({
            "id": n.id, "number": n.number, "date": n.doc.date, "status": n.status,
            "order_number": n.order_id.and_then(|o| b.order(o)).map(|o| &o.number),
            "received_by": n.doc.proof.as_ref().map(|p| &p.received_by),
            "received_at": n.doc.proof.as_ref().map(|p| &p.received_at),
        });
        let location =
            n.doc.location_id.and_then(|l| locations.iter().find(|x| x.id == l)).map(inventory::Location::label);
        let fields = printed(st, ctx, "delivery", &n.doc.custom_fields).await?;
        notes.push((c, n.id, row, note_print(n, &b, seller.clone(), location, fields)));
    }
    Ok((orders, notes))
}

async fn order_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<crate::sales::PrintQuery>,
) -> AppResult<Response> {
    let o = load_order(&st, &ctx, id).await?;
    let buyer = match (&o.doc.customer, o.doc.input.customer_id) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(c)) => customers::load(&st.db, &ctx, c).await.ok(),
        _ => None,
    };
    let fields = printed(&st, &ctx, "sales", &o.doc.input.custom_fields).await?;
    let doc = order_print(&o, ctx.profile(&st.db).await?, buyer, fields);
    crate::sales::pdf_response(pdf::Doc { proforma: q.proforma(), ..doc }).await
}

async fn note_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let b = Book::load(&st, &ctx).await?;
    let n = b.notes.iter().find(|n| n.id == id).ok_or_else(AppError::not_found)?;
    let location = location_name(&st, &ctx, n.doc.location_id).await?;
    let fields = printed(&st, &ctx, "delivery", &n.doc.custom_fields).await?;
    crate::sales::pdf_response(note_print(n, &b, ctx.profile(&st.db).await?, location, fields)).await
}

async fn order_share(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<crate::sales::PrintQuery>,
) -> AppResult<Response> {
    Ok(crate::sales::share(&st, &ctx, DocKind::Order, id, &q).await?.into_response())
}

async fn note_share(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<crate::sales::PrintQuery>,
) -> AppResult<Response> {
    Ok(crate::sales::share(&st, &ctx, DocKind::Delivery, id, &q).await?.into_response())
}

async fn order_email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    Ok(Json(crate::sales::send_document(&st, &ctx, DocKind::Order, id, &req).await?))
}

async fn note_email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    Ok(Json(crate::sales::send_document(&st, &ctx, DocKind::Delivery, id, &req).await?))
}

async fn order_whatsapp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(shown): InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    crate::sales::whatsapp(&st, &ctx, DocKind::Order, id, &shown).await
}

async fn note_whatsapp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(shown): InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    crate::sales::whatsapp(&st, &ctx, DocKind::Delivery, id, &shown).await
}

async fn order_card(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    load_order(&st, &ctx, id).await?;
    crate::sales::card(&st, &ctx, DocKind::Order, id).await
}

async fn note_card(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    load_note(&st, &ctx, id).await?;
    crate::sales::card(&st, &ctx, DocKind::Delivery, id).await
}

// ---------------------------------------------------------------------------
// Notifications, automation rules and reports
// ---------------------------------------------------------------------------

/// Orders (`key` "sales_order") or delivery notes as automation rules read them (`custom_fields::record_json`):
/// one, or all of them. A note's `days_to_deadline` counts down to its VAT invoice deadline (Art. 67(1)) while
/// delivered goods wait for an invoice (the `invoice_due` event).
pub async fn rule_json(st: &AppState, ctx: &CompanyCtx, key: &str, id: Option<Uuid>) -> AppResult<Vec<Value>> {
    let b = Book::load(st, ctx).await?;
    let (waiting, today) = (b.waiting(false), invoices::today());
    let wanted = |x: Uuid| id.is_none_or(|i| i == x);
    if key == "sales_order" {
        return Ok(b
            .orders
            .iter()
            .filter(|o| wanted(o.id))
            .map(|o| {
                let mut out = order_doc_json(o, &b);
                let due = order_deadline(o, &b, &waiting);
                out["to_invoice"] = json!(order_state(o, &b).2);
                out["deadline"] = json!(due.map(|d| d.to_string()));
                out
            })
            .collect());
    }
    Ok(b.notes
        .iter()
        .filter(|n| wanted(n.id))
        .map(|n| {
            let mut out = note_doc_json(n, &b, today);
            let due = b.note_state(n, &waiting).1;
            out["days_to_deadline"] = json!(due.map(|d| (d - today).whole_days()));
            out
        })
        .collect())
}

/// For the notification bell: delivered notes with goods still to invoice, and how many are past the VAT
/// invoice deadline.
pub async fn to_invoice(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let b = Book::load(st, ctx).await?;
    let (waiting, today) = (b.waiting(false), invoices::today());
    let dues: Vec<Date> = b.notes.iter().filter_map(|n| b.note_state(n, &waiting).1).collect();
    Ok(json!({ "count": dues.len(), "overdue": dues.iter().filter(|d| today > **d).count() }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    view: Option<String>,
    format: Option<String>,
}

/// Open orders, the backlog (ordered, not yet delivered goods and uninvoiced services, valued at the order
/// price excl. VAT) and deliveries not invoiced (with their VAT invoice deadline), as JSON or a download.
async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Response> {
    let b = Book::load(&st, &ctx).await?;
    let today = invoices::today();
    // Custom fields follow the fixed columns (`cf.<key>`), as in the report builder: an order's sales fields,
    // a delivery's fields.
    let defs = cf::load(&st, &ctx).await?;
    let custom = |record: &str| -> Vec<(String, String)> {
        defs.of(record).filter(|f| f.kind != "link").map(|f| (format!("cf.{}", f.key), f.label.clone())).collect()
    };
    let with_custom = |row: &mut Value, values: &Values, cols: &[(String, String)]| {
        for (k, _) in cols {
            row[k] = json!(values.get(&k[3..]).map(cf::text));
        }
    };
    let name = |o: &Order| o.customer(&b.customers).map(|c| c.data.name.clone()).unwrap_or_default();
    let view = q.view.unwrap_or_else(|| "open".into());
    // Deliveries are shown to members who see Inventory too, as the delivery note routes.
    if view == "uninvoiced" {
        ctx.need(crate::access::Area::Inventory, false)?;
    }
    let (sales_cols, note_cols) = (custom("sales"), custom("delivery"));
    let (rows, header, total): (Vec<Value>, Vec<(&str, &str)>, Decimal) = match view.as_str() {
        "open" => {
            let mut total = Decimal::ZERO;
            let rows = b
                .orders
                .iter()
                .filter(|o| o.status == "confirmed")
                .filter_map(|o| {
                    let (delivered, invoiced, _) = order_state(o, &b);
                    if delivered.is_none_or(|d| d == "full") && invoiced == "full" {
                        return None;
                    }
                    let t = o.totals();
                    total += t.tax_inclusive_aed;
                    let mut row = json!({ "order_id": o.id, "number": o.number, "customer_name": name(o), "issue_date": o.doc.input.issue_date,
                                 "delivery_date": o.doc.input.due_date, "currency": o.doc.input.currency, "total": t.tax_inclusive,
                                 "delivered": delivered, "invoiced": invoiced });
                    with_custom(&mut row, &o.doc.input.custom_fields, &sales_cols);
                    Some(row)
                })
                .collect();
            let mut header = vec![
                ("number", "Order"),
                ("customer_name", "Customer"),
                ("issue_date", "Date"),
                ("delivery_date", "Deliver by"),
                ("currency", "Currency"),
                ("total", "Total"),
                ("delivered", "Delivered"),
                ("invoiced", "Invoiced"),
            ];
            header.extend(sales_cols.iter().map(|(k, l)| (k.as_str(), l.as_str())));
            (rows, header, total)
        }
        "backlog" => {
            let mut total = Decimal::ZERO;
            let mut rows = Vec::new();
            for o in b.orders.iter().filter(|o| o.status == "confirmed") {
                let t = o.totals();
                for (i, l) in o.doc.input.lines.iter().enumerate() {
                    let tl = b.tally(o.key(i));
                    let left = if goods(l) { l.quantity - tl.delivered } else { l.quantity - tl.invoiced };
                    if left <= Decimal::ZERO {
                        continue;
                    }
                    let net = t.lines.get(i).map(|x| x.net).unwrap_or_default();
                    let value = round2(net * left / l.quantity);
                    let aed = round2(value * o.fx());
                    total += aed;
                    rows.push(json!({ "order_id": o.id, "number": o.number, "customer_name": name(o), "line": i,
                                      "description": l.description, "ordered": l.quantity, "delivered": tl.delivered,
                                      "to_deliver": left, "unit_code": l.unit_code, "value": value,
                                      "currency": o.doc.input.currency, "value_aed": aed }));
                }
            }
            let header = vec![
                ("number", "Order"),
                ("customer_name", "Customer"),
                ("description", "Description"),
                ("ordered", "Ordered"),
                ("delivered", "Delivered"),
                ("to_deliver", "Outstanding"),
                ("unit_code", "Unit"),
                ("value", "Value"),
                ("currency", "Currency"),
                ("value_aed", "Value (AED)"),
            ];
            (rows, header, total)
        }
        "progress" => {
            let mut total = Decimal::ZERO;
            let rows = b
                .orders
                .iter()
                .filter(|o| o.open())
                .filter(|o| o.doc.input.retention.is_some() || b.invoices.iter().any(|s| s.doc.input.sales_order_id == Some(o.id) && s.doc.input.certificate.is_some()))
                .map(|o| {
                    let (c, held) = contract(o, &b);
                    total += round2(held * o.fx());
                    let mut row = json!({ "order_id": o.id, "number": o.number, "customer_name": name(o), "currency": o.doc.input.currency });
                    row.as_object_mut().expect("object").extend(c.as_object().expect("object").clone());
                    row
                })
                .collect();
            let header = vec![
                ("number", "Order"),
                ("customer_name", "Customer"),
                ("currency", "Currency"),
                ("value", "Contract value"),
                ("certified", "Certified to date"),
                ("percent", "Complete %"),
                ("to_bill", "To bill"),
                ("retention_held", "Retention held"),
                ("advance_left", "Advance to recover"),
            ];
            (rows, header, total)
        }
        "uninvoiced" => {
            let mut rows = Vec::new();
            for Waiting { date, note, line: i, quantity: qty, .. } in b.waiting(false) {
                let Some(n) = b.notes.iter().find(|n| n.id == note) else { continue };
                let due = deadline(date, consumer(b.note_customer(n)));
                let order = n.order_id.and_then(|o| b.order(o));
                let mut row = json!({ "delivery_id": n.id, "number": n.number, "order_id": n.order_id,
                                  "order_number": order.map(|o| &o.number),
                                  "customer_name": b.note_customer(n).map(|c| c.data.name.clone()).unwrap_or_default(),
                                  "date": date.to_string(), "description": n.doc.lines[i].description, "quantity": qty,
                                  "unit_code": n.doc.lines[i].unit_code, "deadline": due.to_string(),
                                  "days_late": (today - due).whole_days().max(0) });
                with_custom(&mut row, &n.doc.custom_fields, &note_cols);
                rows.push(row);
            }
            let mut header = vec![
                ("number", "Delivery note"),
                ("order_number", "Order"),
                ("customer_name", "Customer"),
                ("date", "Delivered"),
                ("description", "Description"),
                ("quantity", "Quantity"),
                ("unit_code", "Unit"),
                ("deadline", "Invoice by (Art. 67)"),
                ("days_late", "Days late"),
            ];
            header.extend(note_cols.iter().map(|(k, l)| (k.as_str(), l.as_str())));
            (rows, header, Decimal::ZERO)
        }
        _ => return Err(AppError::field("view", "invalid")),
    };
    let Some(format) = q.format else {
        return Ok(Json(json!({ "view": view, "rows": rows, "total_aed": total })).into_response());
    };
    let cell = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    };
    let table: Vec<Vec<String>> = rows.iter().map(|r| header.iter().map(|(k, _)| cell(&r[*k])).collect()).collect();
    let title = match view.as_str() {
        "open" => "Open sales orders",
        "backlog" => "Order backlog",
        "progress" => "Progress billing",
        _ => "Deliveries not invoiced",
    };
    ctx.audit(&st.db, "sales_order.report_exported", json!({ "view": view, "format": format })).await;
    crate::io::table(
        &format,
        &format!("{}-{today}", view.replace('_', "-")),
        title,
        vec![format!("As at {today}")],
        header.iter().map(|(_, h)| h.to_string()).collect(),
        table,
    )
    .await
}

// ---------------------------------------------------------------------------
// Assistant and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_sales_orders",
        description: "List sales orders with number, status (draft, confirmed, closed, cancelled), customer, total, \
                      delivered and invoiced progress and the VAT invoice deadline of delivered goods.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "status": { "type": "string" } }), &[]),
    },
    Tool {
        name: "create_sales_order",
        description: "Create a sales order for a customer (find the id with search_customers); confirm it at once \
                      with confirm: true (stock is then reserved). Goods lines need item_type G and are delivered \
                      before they are invoiced.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "customer_id": { "type": "string" },
                    "lines": crate::sales::lines_schema(),
                    "deliver_by": { "type": "string", "description": "YYYY-MM-DD" },
                    "currency": { "type": "string" },
                    "exchange_rate": { "type": "string" },
                    "notes": { "type": "string" },
                    "confirm": { "type": "boolean" },
                    "custom_fields": { "type": "object", "description": "sales custom fields {key: value} (get_custom_fields, record sales)" }
                }),
                &["customer_id", "lines"],
            )
        },
    },
    Tool {
        name: "convert_quote_to_sales_order",
        description: "Turn an open quote into a draft sales order (by quote id or number, e.g. QUO-00003).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "quote": { "type": "string" }, "another": { "type": "boolean", "description": "true only after the user confirmed a further document for a sale that has an invoice or a sales order already" } }),
                &["quote"],
            )
        },
    },
    Tool {
        name: "deliver_sales_order",
        description: "Deliver goods of a confirmed sales order: makes a delivery note and marks it delivered, which \
                      takes the goods out of stock. Without lines, everything still to deliver.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "order": { "type": "string", "description": "id or number, e.g. SO-00002" },
                    "date": { "type": "string", "description": "YYYY-MM-DD, default today" },
                    "location": { "type": "string", "description": "stock location id or name; default the order's or the member's" },
                    "lines": { "type": "array", "items": obj(json!({
                        "line": { "type": "integer", "description": "order line number, from 1" },
                        "quantity": { "type": "string" },
                        "lots": { "type": "array", "description": "batches or serial numbers to take, else first expiry first out (serial items name every unit)",
                                  "items": obj(json!({ "lot": { "type": "string" }, "bin": { "type": "string" }, "quantity": { "type": "string" } }), &["quantity"]) } }),
                        &["line", "quantity"]) },
                    "custom_fields": { "type": "object", "description": "delivery note custom fields {key: value} (get_custom_fields, record delivery)" }
                }),
                &["order"],
            )
        },
    },
    Tool {
        name: "invoice_sales_order",
        description: "Create a draft invoice of what a sales order can bill now: delivered goods and services not \
                      yet invoiced, less its deposits; with `percent`, a progress certificate billing every line up to \
                      that cumulative percent complete. Issuing stays a separate step.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || obj(json!({ "order": { "type": "string" }, "percent": { "type": "number" } }), &["order"]),
    },
    Tool {
        name: "request_deposit",
        description: "Create a draft tax invoice for an advance payment on a sales order (percent of its net, or an \
                      amount excluding VAT). Issuing it makes the VAT on the advance due (Decree-Law Art. 25(7)).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "order": { "type": "string" }, "percent": { "type": "string" }, "amount": { "type": "string" } }),
                &["order"],
            )
        },
    },
    Tool {
        name: "list_deliveries_to_invoice",
        description: "Delivered goods not yet invoiced, with the delivery date and the last day to issue the tax \
                      invoice (14 days after delivery, Decree-Law Art. 67(1)).",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
];

/// Custom field values a tool was given (`custom_fields: {key: value}`), checked like a form's.
fn custom(input: &Value) -> Values {
    serde_json::from_value(input["custom_fields"].clone()).unwrap_or_default()
}

fn text(input: &Value, key: &str) -> Option<String> {
    match &input[key] {
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

async fn find_order(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Uuid> {
    if let Ok(id) = key.parse::<Uuid>() {
        return Ok(load_order(st, ctx, id).await?.id);
    }
    load_orders(st, ctx)
        .await?
        .into_iter()
        .find(|o| o.number.eq_ignore_ascii_case(key.trim()))
        .map(|o| o.id)
        .ok_or_else(AppError::not_found)
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let base = format!("/c/{}", ctx.id);
    let card =
        |summary: String, link: String| Some(ChatAction { tool: name.into(), ok: true, summary, link: Some(link) });
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_sales_orders" => {
                let b = Book::load(st, ctx).await?;
                let (waiting, today) = (b.waiting(false), invoices::today());
                let status = text(input, "status");
                let list: Vec<Value> = b
                    .orders
                    .iter()
                    .filter(|o| status.as_deref().is_none_or(|s| o.status == s))
                    .take(50)
                    .map(|o| order_summary(o, &b, &waiting, today))
                    .collect();
                Ok((json!({ "sales_orders": list }), None))
            }
            "create_sales_order" => {
                let mut inv = crate::sales::input_from_tool(st, ctx, input).await?;
                inv.due_date = text(input, "deliver_by");
                inv.custom_fields = custom(input);
                let id = insert_order(st, ctx, inv).await?;
                if input["confirm"] == true {
                    change_status(st, ctx, id, "confirmed").await?;
                }
                let o = load_order(st, ctx, id).await?;
                let summary = format!("Sales order {} · {} {}", o.number, o.doc.input.currency, o.totals().tax_inclusive);
                Ok((json!({ "created": { "id": id, "number": o.number, "status": o.status } }), card(summary, format!("{base}/orders/{id}"))))
            }
            "convert_quote_to_sales_order" => {
                let key = text(input, "quote").unwrap_or_default();
                let quotes = sqlx::query("SELECT id, number FROM quotes WHERE company_id = $1")
                    .bind(ctx.id)
                    .fetch_all(&st.db)
                    .await?;
                let q = quotes
                    .iter()
                    .find(|r| r.get::<Uuid, _>("id").to_string() == key || r.get::<String, _>("number").eq_ignore_ascii_case(&key))
                    .map(|r| r.get::<Uuid, _>("id"))
                    .ok_or_else(AppError::not_found)?;
                let (_, id) = crate::sales::convert_to_order(
                    st,
                    ctx,
                    q,
                    &crate::sales::ConvertIn { another: input["another"] == json!(true), updated_at: None },
                )
                .await?;
                let o = load_order(st, ctx, id).await?;
                Ok((json!({ "sales_order": { "id": id, "number": o.number } }), card(format!("Sales order {} from the quote", o.number), format!("{base}/orders/{id}"))))
            }
            "deliver_sales_order" => {
                let id = find_order(st, ctx, &text(input, "order").unwrap_or_default()).await?;
                let location = match text(input, "location") {
                    Some(l) => Some(inventory::find_location(st, ctx, &l).await?),
                    None => None,
                };
                let qty = |(i, l): (usize, &Value)| -> AppResult<QtyIn> {
                    let at = |k: &str| format!("lines.{i}.{k}");
                    let quantity = |v: &Value, at: &str| {
                        tool_decimal(v, "quantity", at)?.ok_or_else(|| AppError::field(at, "required"))
                    };
                    let lots = l["lots"].as_array().into_iter().flatten().enumerate();
                    let lots = lots.map(|(n, x)| {
                        Ok(LotLine {
                            lot: text(x, "lot"),
                            bin: text(x, "bin"),
                            quantity: quantity(x, &at(&format!("lots.{n}.quantity")))?,
                            expiry: None,
                        })
                    });
                    let line = l["line"].as_u64().and_then(|n| u32::try_from(n).ok()?.checked_sub(1));
                    Ok(QtyIn {
                        line: line.ok_or_else(|| AppError::field(at("line"), "invalid"))?,
                        quantity: quantity(l, &at("quantity"))?,
                        lots: lots.collect::<AppResult<_>>()?,
                    })
                };
                let lines =
                    input["lines"].as_array().map(|ls| ls.iter().enumerate().map(qty).collect::<AppResult<_>>());
                let req = DeliverIn {
                    date: text(input, "date"),
                    location_id: location,
                    lines: lines.transpose()?,
                    notes: None,
                    deliver: true,
                    custom_fields: custom(input),
                    updated_at: None,
                };
                let note = deliver_order(st, ctx, id, req).await?;
                let n = load_note(st, ctx, note).await?;
                Ok((json!({ "delivery_note": { "id": note, "number": n.number, "date": n.doc.date } }),
                    card(format!("Delivered: {}", n.number), format!("{base}/deliveries/{note}"))))
            }
            "invoice_sales_order" => {
                let id = find_order(st, ctx, &text(input, "order").unwrap_or_default()).await?;
                let req = ProgressIn { percent: tool_decimal(input, "percent", "percent")?, ..Default::default() };
                let inv = invoice_order(st, ctx, id, req).await?;
                Ok((json!({ "invoice_draft": { "id": inv } }), card("Invoice draft from the sales order".into(), format!("{base}/invoices/{inv}"))))
            }
            "request_deposit" => {
                let id = find_order(st, ctx, &text(input, "order").unwrap_or_default()).await?;
                let req = DepositIn {
                    percent: tool_decimal(input, "percent", "percent")?,
                    amount: tool_decimal(input, "amount", "amount")?,
                    updated_at: None,
                };
                let s = request_deposit(st, ctx, id, req).await?;
                let t = s.doc.totals();
                Ok((json!({ "deposit_invoice_draft": { "id": s.id, "total": t.tax_inclusive, "vat": t.tax_total } }),
                    card(format!("Deposit invoice draft · {} {}", s.doc.input.currency, t.tax_inclusive), format!("{base}/invoices/{}", s.id))))
            }
            "list_deliveries_to_invoice" => {
                let b = Book::load(st, ctx).await?;
                let today = invoices::today();
                let list: Vec<Value> = b
                    .waiting(false)
                    .into_iter()
                    .take(100)
                    .filter_map(|Waiting { date, note, line: i, quantity: qty, .. }| {
                        let n = b.notes.iter().find(|n| n.id == note)?;
                        let due = deadline(date, consumer(b.note_customer(n)));
                        Some(json!({ "delivery_note": n.number, "order": n.order_id.and_then(|o| b.order(o)).map(|o| &o.number),
                                     "delivered": date.to_string(), "description": n.doc.lines[i].description, "quantity": qty,
                                     "invoice_by": due.to_string(), "late": today > due }))
                    })
                    .collect();
                Ok((json!({ "to_invoice": list }), None))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn fixed_deposits_stay_nonnegative_and_add_up() {
        let mut breakdown: Vec<_> = ["S", "Z", "E", "O"]
            .into_iter()
            .map(|category| calc::Breakdown {
                category: category.into(),
                rate: calc::display_rate(category),
                taxable: d("1"),
                tax: Decimal::ZERO,
            })
            .collect();
        let parts: Vec<_> = breakdown.iter().collect();
        for cents in 1..=400 {
            let total = Decimal::new(cents, 2);
            let amounts = deposit_amounts(&parts, total / d("4"), Some(total));
            assert!(amounts.iter().all(|a| *a >= Decimal::ZERO), "{total}: {amounts:?}");
            assert_eq!(amounts.iter().copied().sum::<Decimal>(), total);
        }
        assert_eq!(deposit_amounts(&parts, d("0.005"), Some(d("0.02"))), vec![d("0.01"), d("0.01"), d("0"), d("0")]);
        assert_eq!(deposit_amounts(&parts, d("0.25"), None), vec![d("0.25"); 4]);
        // The same rounding matters on a large advance when the last category has a very small share.
        for (part, taxable) in breakdown.iter_mut().zip(["1000", "1000", "1000", "0.01"]) {
            part.taxable = d(taxable);
        }
        let parts: Vec<_> = breakdown.iter().collect();
        assert_eq!(
            deposit_amounts(&parts, d("1000.01") / d("3000.01"), Some(d("1000.01"))),
            vec![d("333.34"), d("333.34"), d("333.33"), d("0")]
        );
    }

    #[test]
    fn invoices_are_matched_to_the_earliest_deliveries() {
        let day = |n: u8| Date::from_calendar_date(2026, time::Month::December, n).unwrap();
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let wait = |date, note, quantity: &str, from: &str, again| Waiting {
            date,
            note,
            line: 0,
            quantity: d(quantity),
            from: d(from),
            again,
        };
        let deliveries = vec![wait(day(10), b, "4", "0", false), wait(day(2), a, "6", "0", false)];
        assert_eq!(waiting(deliveries.clone(), d("0")).len(), 2);
        // 7 drafted: the 2 Dec delivery is covered, 3 of the 10 Dec one wait.
        assert_eq!(waiting(deliveries.clone(), d("7")), vec![wait(day(10), b, "3", "1", false)]);
        // Units given back go first, whenever they were delivered.
        let back = vec![wait(day(10), b, "4", "0", true), wait(day(2), a, "6", "0", false)];
        assert_eq!(waiting(back, d("4")), vec![wait(day(2), a, "6", "0", false)]);
        assert!(waiting(deliveries, d("10")).is_empty());
    }

    /// One of two units is delivered on 3 December and invoiced; the other is recorded later, dated the 2nd. The invoice
    /// keeps the unit of the 3rd, whether it was issued before the deliveries it bills were kept or after.
    #[test]
    fn a_later_record_displaces_no_billed_delivery() {
        let order = OrderLine { id: Uuid::now_v7(), line: 0 };
        let at = OffsetDateTime::UNIX_EPOCH;
        let note = |date: &str, recorded: &str| Note {
            id: Uuid::now_v7(),
            number: String::new(),
            status: "delivered".into(),
            order_id: Some(order.id),
            doc: NoteDoc {
                date: date.into(),
                delivered_at: Some(recorded.into()),
                lines: vec![DeliveryLine { line: Some(0), quantity: Decimal::ONE, ..Default::default() }],
                ..Default::default()
            },
            created_at: at,
            updated_at: at,
        };
        let notes = [note("2026-12-03", "2026-12-03T08:00:00Z"), note("2026-12-02", "2026-12-05T08:00:00Z")];
        let invoice = |issued: &str, kept: Vec<BilledDelivery>| {
            let line = Line { quantity: Decimal::ONE, order_line: Some(order), ..Default::default() };
            Stored {
                id: Uuid::now_v7(),
                kind: "invoice".into(),
                status: "issued".into(),
                number: None,
                doc: invoices::InvoiceDoc {
                    input: InvoiceInput { kind: "invoice".into(), lines: vec![line], ..Default::default() },
                    issued_at: Some(issued.into()),
                    billed_deliveries: kept,
                    ..Default::default()
                },
                imported: None,
                created_at: at,
                updated_at: at,
            }
        };
        let of = |docs: &[Stored]| billed(&notes, docs).into_iter().map(|(_, _, b)| b.note).collect::<Vec<_>>();
        let first = || invoice("2026-12-04T08:00:00Z", Vec::new());
        assert_eq!(of(&[first()]), [notes[0].id]);
        // The next invoice takes the other one, in the order they were issued.
        assert_eq!(of(&[invoice("2026-12-06T08:00:00Z", Vec::new()), first()]), [notes[0].id, notes[1].id]);
        let kept = BilledDelivery { order_line: order, note: notes[0].id, line: 0, quantity: Decimal::ONE, from: None };
        assert_eq!(of(&[invoice("2026-12-06T08:00:00Z", vec![kept])]), [notes[0].id]);
        // Until a delivery displaces it, an invoice bills the earliest one, as it was matched.
        let early = [note("2026-12-03", "2026-12-03T08:00:00Z"), note("2026-12-02", "2026-12-03T09:00:00Z")];
        assert_eq!(billed(&early, &[first()])[0].2.note, early[1].id);
    }

    /// An issued document of `lines`: `(order line, item type, quantity, price)`; a credit note of `of` for a reason.
    fn issued(at: u8, lines: &[(Option<OrderLine>, &str, &str, &str)], of: Option<(Uuid, &str)>) -> Stored {
        let lines = lines.iter().map(|(order_line, kind, quantity, price)| Line {
            order_line: *order_line,
            item_type: (*kind).into(),
            quantity: d(quantity),
            unit_price: d(price),
            tax_category: "S".into(),
            ..Default::default()
        });
        let kind = if of.is_some() { "credit_note" } else { "invoice" };
        let credit_note = of.map(|(sale, reason)| invoices::CreditNoteRef {
            original_invoice_id: Some(sale),
            reason_code: reason.into(),
            ..Default::default()
        });
        let input = InvoiceInput { kind: kind.into(), lines: lines.collect(), credit_note, ..Default::default() };
        let moves = invoices::goods_move(kind, &input);
        Stored {
            id: Uuid::now_v7(),
            kind: kind.into(),
            status: "issued".into(),
            number: None,
            doc: invoices::InvoiceDoc {
                input,
                issued_at: Some(format!("2026-12-04T08:00:{at:02}Z")),
                moves_goods: Some(moves),
                ..Default::default()
            },
            imported: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn copy(s: &Stored) -> Stored {
        Stored {
            id: s.id,
            kind: s.kind.clone(),
            status: s.status.clone(),
            number: None,
            doc: s.doc.clone(),
            imported: None,
            created_at: s.created_at,
            updated_at: s.updated_at,
        }
    }

    #[test]
    fn credit_notes_give_back_what_is_billed_again() {
        let key = Some(OrderLine { id: Uuid::now_v7(), line: 0 });
        let (consideration, returned) = ("DL8.61.1.C", "DL8.61.1.D");
        let given = |sale: &Stored, notes: Vec<Stored>| {
            let docs: Vec<Stored> = notes.into_iter().chain([copy(sale)]).collect();
            given_back(&docs).iter().fold((d("0"), d("0")), |(q, n), b| (q + b.quantity, n + b.net))
        };
        // Works of 100,000 billed at 60%: 10,000 credited is a tenth, however it is written.
        let works = issued(1, &[(key, "S", "0.6", "100000")], None);
        for line in [(key, "S", "0.1", "100000"), (key, "S", "1", "10000"), (None, "G", "1", "10000")] {
            for reason in [consideration, returned] {
                let note = issued(2, &[line], Some((works.id, reason)));
                assert_eq!(given(&works, vec![note]), (d("0.1"), d("10000")), "{line:?} {reason}");
            }
        }
        // Ten pumps at 100: at their price they are billed again, at a lower one not, nor when they came back.
        let pumps = issued(1, &[(key, "G", "10", "100")], None);
        let note = |at, quantity: &str, price: &str, reason| {
            issued(at, &[(key, "G", quantity, price)], Some((pumps.id, reason)))
        };
        assert_eq!(given(&pumps, vec![note(2, "4", "100", consideration)]), (d("4"), d("400")));
        assert_eq!(given(&pumps, vec![note(2, "10", "30", consideration)]), (d("0"), d("0")));
        assert_eq!(given(&pumps, vec![note(2, "10", "100", returned)]), (d("0"), d("0")));
        let rest = vec![note(2, "3", "100", returned), note(3, "7", "100", consideration)];
        assert_eq!(given(&pumps, rest), (d("7"), d("700")));
        // Credited in full in two parts of the price.
        let parts = vec![note(2, "10", "30", consideration), note(3, "10", "70", consideration)];
        assert_eq!(given(&pumps, parts), (d("10"), d("1000")));
        // Charged again with its VAT by a debit note: the order stays billed.
        let mut charge = issued(3, &[(None, "G", "10", "100")], None);
        charge.doc.replaces = Some(pumps.id);
        charge.doc.input.debit_note = Some(invoices::CreditNoteRef::default());
        assert_eq!(given(&pumps, vec![note(2, "10", "100", "DL8.61.1.B"), charge]), (d("0"), d("0")));
    }

    /// What one invoice and its credit notes leave to bill of ten pumps at 100 (P) and works of 1,000 (W): units and net.
    #[test]
    fn an_invoice_and_its_credit_notes_on_paper() {
        let id = Uuid::now_v7();
        let (p, w) = (Some(OrderLine { id, line: 0 }), Some(OrderLine { id, line: 1 }));
        let (pumps, works) = ((p, "G", "10", "100"), (w, "S", "1", "1000"));
        // Takes `amount` off a document: an advance deducted, or retention left off.
        let less = |mut s: Stored, amount: &str, retention: bool| {
            s.doc.input.lines.push(Line {
                item_type: "S".into(),
                quantity: d("-1"),
                unit_price: d(amount),
                tax_category: "S".into(),
                deposit_id: (!retention).then_some(id),
                retention,
                ..Default::default()
            });
            s
        };
        let (c, back) = ("DL8.61.1.C", "DL8.61.1.D");
        let check = |what: &str, sale: Stored, notes: Vec<Stored>, pumps: (&str, &str), works: (&str, &str)| {
            let docs: Vec<Stored> = notes.into_iter().chain([sale]).collect();
            for (key, (quantity, net)) in [(p, pumps), (w, works)] {
                let of = given_back(&docs).into_iter().filter(|b| Some(b.order_line) == key);
                let got = of.fold((d("0"), d("0")), |(q, n), b| (q + b.quantity, n + b.net));
                assert_eq!(got, (d(quantity), d(net)), "{what}");
            }
        };
        let (none, all) = (("0", "0"), ("1", "1000"));
        // 1,000 less an advance of 400: the 600 asked is credited, the advance still pays for 0.4 of the work.
        let sale = || less(issued(1, &[works], None), "400", false);
        let of = sale();
        let part = |of: &Stored| issued(2, &[(w, "S", "1", "600")], Some((of.id, c)));
        let rest = |of: &Stored| less(issued(3, &[(w, "S", "1", "400")], Some((of.id, c))), "400", false);
        check("the balance after an advance", copy(&of), vec![part(&of)], none, ("0.6", "600"));
        check("then the advance", copy(&of), vec![part(&of), rest(&of)], none, all);
        // 1,000 less 100 of retention: the 900 asked is credited, the retention is held for 0.1 of the work.
        let of = less(issued(1, &[works], None), "100", true);
        let note = issued(2, &[(w, "S", "1", "900")], Some((of.id, c)));
        check("the balance after a retention", copy(&of), vec![note], none, ("0.9", "900"));
        let note = less(issued(2, &[works], Some((of.id, c))), "100", true);
        check("with its retention", copy(&of), vec![note], none, all);
        // 400 off the whole credit note is six tenths of the work, as 40% off its line is; of the pumps it is a lower price.
        let off = |mut s: Stored, amount: &str| {
            let amount = Some(d(amount));
            s.doc.input.adjustments = vec![calc::Adjustment { amount, tax_category: "S".into(), ..Default::default() }];
            s
        };
        let of = issued(1, &[works], None);
        let note = off(issued(2, &[works], Some((of.id, c))), "400");
        check("a discount on the note", copy(&of), vec![note], none, ("0.6", "600"));
        let of = issued(1, &[pumps], None);
        let note = off(issued(2, &[pumps], Some((of.id, c))), "400");
        check("a discount on the note for goods", copy(&of), vec![note], none, none);
        // Ten days at 100: four credited with 100 on top for the trouble are five.
        let of = issued(1, &[(w, "S", "10", "100")], None);
        let mut note = off(issued(2, &[(w, "S", "4", "100")], Some((of.id, c))), "100");
        note.doc.input.adjustments[0].charge = true;
        check("a charge on the note", copy(&of), vec![note], none, ("5", "500"));
        // 200 off an invoice of 2,000: 900 each. A copy gives back all, four pumps less their 40 are four, and half of the
        // work less its 50 is half.
        let of = off(issued(1, &[pumps, works], None), "200");
        let note = off(issued(2, &[pumps, works], Some((of.id, c))), "200");
        check("a discounted invoice", copy(&of), vec![note], ("10", "1000"), all);
        let note = off(issued(2, &[(p, "G", "4", "100")], Some((of.id, c))), "40");
        let rest = off(issued(3, &[(p, "G", "6", "100"), (w, "S", "0.5", "1000")], Some((of.id, c))), "110");
        check("four of a discounted invoice", copy(&of), vec![copy(&note)], ("4", "400"), none);
        check("then six and half of the work", copy(&of), vec![note, rest], ("10", "1000"), ("0.5", "500"));
        // Goods and services together. Three pumps come back, the other seven are credited as one amount.
        let of = issued(1, &[pumps, works], None);
        let note =
            |at, lines: &[(Option<OrderLine>, &str, &str, &str)], reason| issued(at, lines, Some((of.id, reason)));
        let returned = || note(2, &[(p, "G", "3", "100")], back);
        let seven = (p, "G", "1", "700");
        check("a return and a credit", copy(&of), vec![returned(), note(3, &[seven], c)], ("7", "700"), none);
        let both = note(3, &[seven, (w, "S", "1", "200")], c);
        check("and of the work", copy(&of), vec![returned(), both], ("7", "700"), ("0.2", "200"));
        // Taken back at 80 each (60 kept for restocking): 700 is still all that is asked for the seven.
        let restocked = note(2, &[(p, "G", "3", "80")], back);
        check("a restocking fee", copy(&of), vec![restocked, note(3, &[seven], c)], ("7", "700"), none);
        // 30 off each: the price stands at 70. Four credited at 70 are billed again, then the other six.
        let cut = || note(2, &[(p, "G", "10", "30")], c);
        let four = || note(3, &[(p, "G", "4", "70")], c);
        check("a lower price", copy(&of), vec![cut()], none, none);
        check("four at the lower price", copy(&of), vec![cut(), four()], ("4", "400"), none);
        check("all of them", copy(&of), vec![cut(), four(), note(4, &[(p, "G", "6", "70")], c)], ("10", "1000"), none);
        // The order line on two lines of the invoice: 60 off each unit; or all of it as one amount.
        let five = (p, "G", "5", "100");
        let split = issued(1, &[five, five, works], None);
        let note =
            |at, lines: &[(Option<OrderLine>, &str, &str, &str)], reason| issued(at, lines, Some((split.id, reason)));
        check("a lower price on both", copy(&split), vec![note(2, &[(p, "G", "10", "60")], c)], none, none);
        check("one amount for both", copy(&split), vec![note(2, &[(p, "G", "1", "1000")], c)], ("10", "1000"), none);
        let note =
            |at, lines: &[(Option<OrderLine>, &str, &str, &str)], reason| issued(at, lines, Some((of.id, reason)));
        // The whole invoice as one amount, whatever it names; goods that came back so are not billed again.
        let whole = (None, "G", "1", "2000");
        check("one amount", copy(&of), vec![note(2, &[whole], c)], ("10", "1000"), all);
        check("one amount returned", copy(&of), vec![note(2, &[whole], back)], none, all);
        // Three pumps back, then the 1,700 left as one amount.
        let left = note(3, &[(None, "G", "1", "1700")], c);
        check("the rest as one amount", copy(&of), vec![returned(), left], ("7", "700"), all);

        // An invoice credited and re-issued twice: one of the three stands.
        let sale = |at| issued(at, &[pumps, works], None);
        let (first, second, third) = (sale(1), sale(3), sale(5));
        let credit = |at, of: &Stored| issued(at, &[pumps, works], Some((of.id, c)));
        let docs = [credit(2, &first), credit(4, &second), first, second, third];
        let tally = tallies(&[], &docs, None);
        let of = |k: Option<OrderLine>| (tally[&k.unwrap()].invoiced, tally[&k.unwrap()].invoiced_net);
        assert_eq!((of(p), of(w)), ((d("10"), d("1000")), (d("1"), d("1000"))));
    }

    /// A delivered note of order line `key` on `date`: units with a serial each.
    fn delivered(key: OrderLine, date: &str, serials: &[&str]) -> Note {
        let unit = |lot: &&str| LotLine { lot: Some(lot.to_string()), bin: None, quantity: d("1"), expiry: None };
        let lots: Vec<LotLine> = serials.iter().map(unit).collect();
        let line = DeliveryLine { line: Some(0), quantity: LotLine::total(&lots), lots, ..Default::default() };
        Note {
            id: Uuid::now_v7(),
            number: String::new(),
            status: "delivered".into(),
            order_id: Some(key.id),
            doc: NoteDoc { date: date.into(), lines: vec![line], ..Default::default() },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// Serials X and Y on one invoice. Y comes back, X is credited at its price: X is billed again.
    #[test]
    fn a_returned_serial_is_not_billed_again() {
        let key = OrderLine { id: Uuid::now_v7(), line: 0 };
        let notes = [delivered(key, "2026-12-03", &["X", "Y"])];
        let mut sale = issued(1, &[(Some(key), "G", "2", "100")], None);
        let billed = BilledDelivery { order_line: key, note: notes[0].id, line: 0, quantity: d("2"), from: None };
        sale.doc.billed_deliveries = vec![billed];
        for returned in ["X", "Y"] {
            let mut back = issued(2, &[(Some(key), "G", "1", "100")], Some((sale.id, "DL8.61.1.D")));
            back.doc.input.lines[0].lots =
                vec![LotLine { lot: Some(returned.into()), bin: None, quantity: d("1"), expiry: None }];
            let credit = issued(3, &[(Some(key), "G", "1", "100")], Some((sale.id, "DL8.61.1.C")));
            let runs = runs(&notes, &[credit, back, copy(&sale)]);
            let open: Vec<bool> = runs[&(notes[0].id, 0)].iter().map(|r| r.open).collect();
            assert_eq!(open, [returned == "Y", returned == "X"], "{returned} came back");
        }
    }

    /// Serials X and Y of one delivery. X is billed and credited, then a draft of Y is issued: X still waits, not Y. An
    /// invoice that does not say which unit it took has the first that waited.
    #[test]
    fn an_invoice_keeps_the_units_it_took() {
        let key = OrderLine { id: Uuid::now_v7(), line: 0 };
        let notes = [delivered(key, "2026-12-03", &["X", "Y"])];
        let bill = |at, from| {
            let mut s = issued(at, &[(Some(key), "G", "1", "100")], None);
            let (note, quantity) = (notes[0].id, d("1"));
            s.doc.billed_deliveries = vec![BilledDelivery { order_line: key, note, line: 0, quantity, from }];
            s
        };
        for (from, open) in [(Some(d("1")), [true, false]), (None, [false, true])] {
            let first = bill(1, Some(d("0")));
            let credit = issued(2, &[(Some(key), "G", "1", "100")], Some((first.id, "DL8.61.1.C")));
            let docs = [bill(3, from), credit, first];
            let runs = runs(&notes, &docs);
            assert_eq!(runs[&(notes[0].id, 0)].iter().map(|r| r.open).collect::<Vec<_>>(), open, "{from:?}");
        }
    }

    /// One unit each for projects A and B on one invoice; A's is credited and billed to C.
    #[test]
    fn a_unit_billed_again_leaves_the_project_of_its_line() {
        let key = OrderLine { id: Uuid::now_v7(), line: 0 };
        let notes = [delivered(key, "2026-12-03", &["X", "Y"])];
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let unit = (Some(key), "G", "1", "60");
        let bill = |at, projects: &[Uuid], of| {
            let mut s = issued(at, &vec![unit; projects.len()], of);
            s.doc.input.lines.iter_mut().zip(projects).for_each(|(l, p)| l.project_id = Some(*p));
            if of.is_none() {
                let part = BilledDelivery { order_line: key, note: notes[0].id, line: 0, quantity: d("1"), from: None };
                s.doc.billed_deliveries = vec![part; projects.len()];
            }
            s
        };
        for (credited, left) in [(a, [c, b]), (b, [a, c])] {
            let first = bill(1, &[a, b], None);
            let note = bill(2, &[credited], Some((first.id, "DL8.61.1.C")));
            let docs = [note, bill(3, &[c], None), first];
            let runs = runs(&notes, &docs);
            let project = |r: &Run| {
                let sale = docs.iter().find(|s| Some(s.id) == r.sale).unwrap();
                sale.doc.input.lines[r.line].project_id.unwrap()
            };
            assert_eq!(runs[&(notes[0].id, 0)].iter().map(project).collect::<Vec<_>>(), left);
        }
    }

    /// Two invoices issued before their deliveries were kept billed X and Y. X is credited and its new invoice keeps X:
    /// the second still bills Y, and nothing waits.
    #[test]
    fn a_new_invoice_displaces_no_delivery_of_an_older_one() {
        let key = OrderLine { id: Uuid::now_v7(), line: 0 };
        let notes = [delivered(key, "2026-12-02", &["X"]), delivered(key, "2026-12-03", &["Y"])];
        let one = |at, of| issued(at, &[(Some(key), "G", "1", "100")], of);
        let (first, second, mut again) = (one(1, None), one(2, None), one(4, None));
        let x = BilledDelivery { order_line: key, note: notes[0].id, line: 0, quantity: d("1"), from: None };
        again.doc.billed_deliveries = vec![x];
        let docs = [again, one(3, Some((first.id, "DL8.61.1.C"))), second, first];
        let runs = runs(&notes, &docs);
        let of = |n: usize| runs[&(notes[n].id, 0)].iter().map(|r| (r.sale, r.open)).collect::<Vec<_>>();
        assert_eq!((of(0), of(1)), (vec![(Some(docs[0].id), false)], vec![(Some(docs[2].id), false)]));
    }

    /// Five units each on invoices A and B; A is credited and C bills five: they are A's, before B's.
    #[test]
    fn units_given_back_are_billed_again_in_their_place() {
        let key = OrderLine { id: Uuid::now_v7(), line: 0 };
        let note = Note {
            id: Uuid::now_v7(),
            number: String::new(),
            status: "delivered".into(),
            order_id: Some(key.id),
            doc: NoteDoc {
                date: "2026-12-03".into(),
                lines: vec![DeliveryLine { line: Some(0), quantity: d("10"), ..Default::default() }],
                ..Default::default()
            },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let five = |at| {
            let mut s = issued(at, &[(Some(key), "G", "5", "100")], None);
            s.doc.billed_deliveries =
                vec![BilledDelivery { order_line: key, note: note.id, line: 0, quantity: d("5"), from: None }];
            s
        };
        let (a, b, c) = (five(1), five(2), five(4));
        let credit = issued(3, &[(Some(key), "G", "5", "100")], Some((a.id, "DL8.61.1.C")));
        let notes = [note];
        let of = |docs: &[Stored]| -> Vec<(Option<Uuid>, bool)> {
            runs(&notes, docs)[&(notes[0].id, 0)].iter().map(|r| (r.sale, r.open)).collect()
        };
        let before = [credit, copy(&b), copy(&a)];
        assert_eq!(of(&before), [(Some(a.id), true), (Some(b.id), false)]);
        assert_eq!(tallies(&notes, &before, None)[&key].invoiced, d("5"));
        let after: Vec<Stored> = before.into_iter().chain([copy(&c)]).collect();
        assert_eq!(of(&after), [(Some(c.id), false), (Some(b.id), false)]);
    }

    #[test]
    fn a_certificate_bills_the_work_to_date_less_what_was_billed() {
        let line = Line { quantity: d("2"), unit_price: d("10.005"), ..Default::default() };
        assert_eq!(certified_rounding(&line, (d("0"), d("0")), d("1")), None);
        assert_eq!(certified_rounding(&line, (d("1"), d("10.01")), d("1")), Some(d("-0.01")));
        // Earlier invoices five fils off: an e-invoice line takes two of them at most.
        assert_eq!(certified_rounding(&line, (d("1"), d("10.06")), d("1")), Some(d("-0.02")));
        // Never below nothing.
        let tiny = Line { quantity: d("4"), unit_price: d("0.005"), ..Default::default() };
        assert_eq!(certified_rounding(&tiny, (d("1"), d("0.01")), d("1")), Some(d("-0.01")));
        assert_eq!(certified_rounding(&tiny, (d("1"), d("0.03")), d("1")), Some(d("-0.01")));
    }

    #[test]
    fn invoices_take_the_delivered_units_in_order() {
        let lot = |l: Option<&str>, bin: Option<&str>, q: &str| LotLine {
            lot: l.map(str::to_string),
            bin: bin.map(str::to_string),
            quantity: d(q),
            expiry: None,
        };
        let line = [lot(Some("A"), Some("B1"), "6"), lot(Some("B"), None, "4")];
        // 7 billed already: the next 3 are B's.
        assert_eq!(slice(&line, d("7"), d("3")), vec![lot(Some("B"), None, "3")]);
        assert_eq!(slice(&line, d("4"), d("4")), vec![lot(Some("A"), Some("B1"), "2"), lot(Some("B"), None, "2")]);
        assert!(slice(&line, d("10"), d("2")).is_empty(), "units without a lot have none");
        let l = DeliveryLine {
            quantity: d("3"),
            lots: vec![lot(Some("S1"), None, "1"), lot(Some("L9"), Some("A1"), "2")],
            ..Default::default()
        };
        let printed: Vec<(String, String)> = lot_attributes(&l).into_iter().map(|a| (a.name, a.value)).collect();
        assert_eq!(printed[0].1, "S1, L9 × 2");
        assert_eq!(printed[1].1, "A1");
        assert!(lot_attributes(&DeliveryLine::default()).is_empty());
    }

    #[test]
    fn invoice_deadline_is_fourteen_days_or_the_day_for_consumers() {
        let day = Date::from_calendar_date(2026, time::Month::December, 20).unwrap();
        assert_eq!(deadline(day, false).to_string(), "2027-01-03");
        assert_eq!(deadline(day, true), day);
        assert_eq!((fill(d("0"), d("5")), fill(d("2"), d("5")), fill(d("5"), d("5"))), ("none", "partial", "full"));
    }
}
