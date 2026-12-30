//! Marketplace settlements (docs/MARKETPLACES.md).
//!
//! A seller's settlement or statement report from noon, Amazon.ae or another marketplace is mapped in the
//! browser to rows of one kind each (customer money, fees, VAT on fees, other) plus the payouts, and
//! booked once:
//! - **summary mode** (the marketplace invoiced the customers on the seller's behalf, or the seller did
//!   outside Fiscenvo): per calendar month, and per VAT return within it, one simplified tax invoice for the
//!   sales and one credit note for the refunds, to a consumer customer, so the output VAT reaches the return
//!   of the supplies;
//! - **orders mode** (each order is already an invoice here, e.g. from the Amazon.ae plugin): no sales are
//!   booked; the order money pays those invoices, found by order number;
//! - always one expense from the marketplace for its fees, input VAT recoverable only with its tax invoice; a fee
//!   invoice recorded already is paid instead.
//!
//! Everything is paid through 1160 Marketplace clearing; the payout empties it once its bank line is
//! matched in reconciliation (`bank.rs`, kind `payout`). What the report holds back or does not explain
//! (reserves, unclassified lines, rounding) stays in 1160 for the accountant to see.
use std::collections::{BTreeMap, HashMap};

use axum::extract::State;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::{self, CustomerData};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData};
use crate::invoices::{self, CreditNoteRef, InvoiceInput, Line, PaymentIn};
use crate::registry::Rotated;
use crate::validate::{self as v, Input};
use crate::{AppState, crypto, rfc3339};

pub const MARKETPLACES: [&str; 3] = ["noon", "amazon", "other"];
/// Row kinds, amounts signed from the seller's side (positive: money to the seller). `sale`: what customers
/// paid, VAT included (refunds negative); `fee`: the marketplace's fees without VAT; `fee_vat`: the VAT on
/// them; `other`: anything else (reserves, compensation, balance transfers), left in 1160.
const KINDS: [&str; 4] = ["sale", "fee", "fee_vat", "other"];
/// The payment method of everything a marketplace collects or keeps: posts to 1160 (`ledger`).
const METHOD: &str = "marketplace";
const AMAZON_PLUGIN: &str = "ae.fiscenvo.amazon";
const MAX_ROWS: usize = 50_000;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "marketplace_settings.data",
        aad: "marketplace_settings",
        select: "SELECT company_id AS id, data FROM marketplace_settings WHERE company_id = $1",
        update: "UPDATE marketplace_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "marketplace_settlements.data",
        aad: "marketplace_settlements",
        select: "SELECT id, data FROM marketplace_settlements WHERE company_id = $1",
        update: "UPDATE marketplace_settlements SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Settings {
    /// Salt of the report fingerprints, so the plaintext fingerprint reveals nothing about the report.
    salt: String,
    profiles: BTreeMap<String, Profile>,
}

/// What is remembered per marketplace for the next report.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Profile {
    supplier_name: Option<String>,
    supplier_trn: Option<String>,
    /// The consumer customer the summaries are billed to (created on the first import).
    customer_id: Option<Uuid>,
    /// Orders mode: each order is already an invoice in Fiscenvo.
    orders_invoiced: bool,
    /// The browser's column mapping, kept as it was sent.
    mapping: Option<Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub(crate) struct Row {
    date: String,
    order: Option<String>,
    emirate: Option<String>,
    kind: String,
    amount: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Payout {
    pub id: Uuid,
    pub date: String,
    pub amount: Decimal,
    pub reference: Option<String>,
}

/// One document (or payment) the import books, saved with its id as soon as it exists so an interrupted
/// import resumes where it stopped and never books anything twice.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Step {
    /// `invoice`, `credit_note`, `expense`, or `payment` (orders mode: the order money paid on an invoice).
    kind: String,
    date: String,
    /// VAT-inclusive for documents to customers and payments, net for the fee expense.
    amount: Decimal,
    vat: Decimal,
    /// What the document totals (customers' documents with the engine's VAT; the expense with its VAT).
    total: Decimal,
    month: Option<String>,
    ecommerce: bool,
    emirate: Option<String>,
    from: Option<String>,
    order: Option<String>,
    /// Original summary invoice (once it exists; the newest of several), or original fee expense for a fee credit.
    original: Option<Uuid>,
    /// Fees: the fee invoice (`Settlement::fee_invoice`) was recorded before: this settlement paid it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    recorded: bool,
    /// A fee credit that lowers what is still deferred of its original fee (`fee_credits`). Credits booked without it took
    /// their share by what the fee had recovered by then, and keep it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    undefers: bool,
    id: Option<Uuid>,
    number: Option<String>,
    done: bool,
    /// Refunds of orders sold before the VAT registration: credited on the summaries of those days, without VAT.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    before_registration: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Settlement {
    marketplace: String,
    reference: Option<String>,
    start: String,
    end: String,
    orders_mode: bool,
    sales: Decimal,
    refunds: Decimal,
    fees: Decimal,
    fee_vat: Decimal,
    other: Decimal,
    recoverable: bool,
    /// A fee credit's recoverable share, mirrored from the linked expense (`None`: 100 or 0 by `recoverable`).
    recoverable_percent: Option<Decimal>,
    fee_invoice: Option<String>,
    /// The person confirmed that a purchase recorded under the fee invoice's number is another document.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    allow_duplicate: bool,
    supplier_name: String,
    supplier_trn: Option<String>,
    payouts: Vec<Payout>,
    steps: Vec<Step>,
    rows: usize,
    orders: usize,
    /// Orders mode: money of orders with no open invoice here, and refunds; left in 1160.
    unbooked: Decimal,
    /// What stays in 1160 once every payout is matched.
    left: Decimal,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportIn {
    marketplace: String,
    reference: Option<String>,
    rows: Vec<Row>,
    payouts: Vec<Payout>,
    /// The original marketplace fee expense a VAT-bearing fee credit corrects.
    fee_expense_id: Option<Uuid>,
    /// The marketplace's tax invoice for the fees: its number makes the input VAT recoverable.
    fee_invoice: Option<String>,
    supplier_name: Option<String>,
    supplier_trn: Option<String>,
    orders_invoiced: bool,
    /// Book a report whose period overlaps an earlier one of the same marketplace.
    overlap_ok: bool,
    /// The fee invoice's number is recorded already, on another document (`Settlement::allow_duplicate`).
    allow_duplicate: bool,
    /// The refunded orders (`Row::order`; refunds without one: their day) that were sold before the VAT registration. Asked
    /// (`422 required`) while a summary of those days has something left, and in the first months of a registration.
    before_registration: Option<Vec<String>>,
    mapping: Option<Value>,
}

fn label(marketplace: &str) -> &'static str {
    match marketplace {
        "noon" => "noon",
        "amazon" => "Amazon.ae",
        _ => "Marketplace",
    }
}

/// Who bills the fees. noon: the site operator named in its seller terms; Amazon.ae: the contracting party
/// of its Business Solutions Agreement. Both editable: the fee invoice names the entity that counts.
fn default_supplier(marketplace: &str) -> Option<&'static str> {
    match marketplace {
        "noon" => Some("noon E Commerce (Noon AD Holdings One Person Company LLC)"),
        "amazon" => Some("Souq.com FZ LLC (Amazon.ae)"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pure planning
// ---------------------------------------------------------------------------

/// The first day of a part of a month (`part_start`) and the destination.
type DestinationPart = (Date, Option<String>);

/// The first day of the part of its month `d` is in: a VAT return can start within a month (a calendar the FTA changed, a
/// registration, a VAT group joined or left on a day the FTA set), and one document belongs to one return.
fn part_start(cal: Option<&crate::filings::Settings>, membership: &crate::vat_group::Membership, d: Date) -> Date {
    let group = membership.others.iter().flat_map(|(first, last)| [Some(*first), last.next_day()]);
    let starts = group.flatten().chain(cal.map(|c| crate::filings::vat_period(c, d).start));
    starts.filter(|s| *s <= d).fold(d.replace_day(1).expect("a first day"), |a, b| a.max(b))
}

/// The report's sums. Customer money is netted per order, destination and part of a month: an order whose money in the report is
/// negative was refunded, so a promotion inside an order lowers its sale instead of becoming a refund.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Sums {
    start: Option<Date>,
    end: Option<Date>,
    /// Per part of a month: first and last day with customer money, sales and refunds (VAT included).
    parts: BTreeMap<DestinationPart, (Date, Date, Decimal, Decimal)>,
    /// Per order (any month), for orders mode.
    by_order: BTreeMap<String, Decimal>,
    /// Per part and order (refunds without one: their day): what was refunded.
    refunded: BTreeMap<(DestinationPart, String), Decimal>,
    fees: Decimal,
    fee_vat: Decimal,
    other: Decimal,
}

pub(crate) fn validate_rows(rows: &[Row]) -> AppResult<Vec<Date>> {
    if rows.is_empty() {
        return Err(AppError::field("rows", "required"));
    }
    if rows.len() > MAX_ROWS {
        return Err(AppError::field("rows", "too_long"));
    }
    let max = Decimal::from(1_000_000_000);
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let date =
                v::parse_date(&r.date).ok_or_else(|| AppError::field(format!("rows.{i}.date"), "invalid_date"))?;
            if !KINDS.contains(&r.kind.as_str()) {
                return Err(AppError::field(format!("rows.{i}.kind"), "invalid"));
            }
            if r.emirate.as_deref().is_some_and(|em| !v::EMIRATES.contains(&em)) {
                return Err(AppError::field(format!("rows.{i}.emirate"), "invalid"));
            }
            if r.amount.abs() > max || r.amount.scale() > 4 {
                return Err(AppError::field(format!("rows.{i}.amount"), "out_of_range"));
            }
            if r.order.as_ref().is_some_and(|o| o.chars().count() > 100) {
                return Err(AppError::field(format!("rows.{i}.order"), "too_long"));
            }
            Ok(date)
        })
        .collect()
}

/// `part`: the first day of the part of a month a day is in (`part_start`).
pub(crate) fn sums(rows: &[Row], dates: &[Date], part: impl Fn(Date) -> Date) -> Sums {
    let mut s = Sums::default();
    let mut nets: BTreeMap<(DestinationPart, String), Decimal> = BTreeMap::new();
    for (r, d) in rows.iter().zip(dates) {
        s.start = Some(s.start.map_or(*d, |x| x.min(*d)));
        s.end = Some(s.end.map_or(*d, |x| x.max(*d)));
        match r.kind.as_str() {
            "fee" => s.fees -= r.amount,
            "fee_vat" => s.fee_vat -= r.amount,
            "other" => s.other += r.amount,
            _ => {
                let part = (part(*d), r.emirate.clone());
                // Without an order number nothing says which sale came back: a refund is one of its own, known by its day.
                let key = match &r.order {
                    None if r.amount < Decimal::ZERO => d.to_string(),
                    order => order.clone().unwrap_or_default(),
                };
                *nets.entry((part.clone(), key)).or_default() += r.amount;
                if let Some(order) = r.order.clone() {
                    *s.by_order.entry(order).or_default() += r.amount;
                }
                let m = s.parts.entry(part).or_insert((*d, *d, Decimal::ZERO, Decimal::ZERO));
                m.0 = m.0.min(*d);
                m.1 = m.1.max(*d);
            }
        }
    }
    for ((part, order), net) in nets {
        let m = s.parts.get_mut(&part).expect("part seen");
        if net > Decimal::ZERO {
            m.2 += net;
        } else {
            m.3 -= net;
            if !net.is_zero() {
                s.refunded.insert((part, order), -net);
            }
        }
    }
    let r2 = |d: &mut Decimal| *d = round2(*d);
    for m in s.parts.values_mut() {
        r2(&mut m.2);
        r2(&mut m.3);
    }
    for v in s.by_order.values_mut() {
        r2(v);
    }
    r2(&mut s.fees);
    r2(&mut s.fee_vat);
    r2(&mut s.other);
    s
}

/// The net of a VAT-inclusive amount on one standard-rated line, such that the engine's net + round(5% × net)
/// gives the amount back; one in 21 amounts cannot be reached and ends one fil above or below.
pub(crate) fn net_of(gross: Decimal, standard: bool) -> Decimal {
    if !standard {
        return gross;
    }
    let vat = |n: Decimal| round2(n * Decimal::from(5) / Decimal::ONE_HUNDRED);
    let n = round2(gross * Decimal::ONE_HUNDRED / Decimal::from(105));
    let fil = Decimal::new(1, 2);
    [n, n - fil, n + fil].into_iter().find(|x| *x + vat(*x) == gross).unwrap_or(n)
}

fn summary_line(description: String, gross: Decimal, standard: bool) -> Line {
    Line {
        description,
        item_type: "G".into(),
        quantity: Decimal::ONE,
        unit_code: "C62".into(),
        unit_price: net_of(gross, standard),
        tax_category: if standard { "S" } else { "O" }.into(),
        summary: true,
        ..Default::default()
    }
}

fn totals_of(line: &Line) -> calc::Totals {
    calc::compute(std::slice::from_ref(line), &[], Decimal::ONE)
}

#[cfg(test)]
fn total_of(line: &Line) -> Decimal {
    totals_of(line).tax_inclusive
}

/// The invoices a credit note can name after its original (`CreditNoteRef::references`).
const MAX_REFERENCES: usize = 50;

/// How a refund of `gross` is credited on the summaries it corrects, given the net and VAT earlier credit notes left on
/// each (newest first): how many of them it needs, and the credit note's net and VAT as it is issued with them
/// (`invoices::credits::settled_vat`). It never exceeds either (Decree-Law Arts. 61-62).
fn creditable(rooms: &[(Decimal, Decimal)], gross: Decimal, standard: bool) -> (usize, Decimal, Decimal) {
    let fil = Decimal::new(1, 2);
    let (mut net, mut vat) = (Decimal::ZERO, Decimal::ZERO);
    let mut best = (0, Decimal::ZERO, Decimal::ZERO);
    for (n, room) in rooms.iter().take(1 + MAX_REFERENCES).enumerate() {
        (net, vat) = (net + room.0, vat + room.1);
        if !standard {
            best = (n + 1, gross.min(net), Decimal::ZERO);
        } else {
            let tax = |x: Decimal| invoices::credits::settled_vat(round2(x / Decimal::from(20)), x, (net, vat));
            // The net of the whole refund, or the most both limits allow; the fils around it find the closest total.
            let top = net.min(net_of(gross, true) + fil + fil).min(round2((vat + fil + fil) * Decimal::from(20)));
            let near = (0..50).map(|i| top - fil * Decimal::from(i)).filter(|x| *x > Decimal::ZERO);
            let fits = near.map(|x| (x, tax(x))).filter(|(x, v)| *v <= vat && x + v <= gross + fil);
            // As much as fits, of two as close the one that does not go over.
            if let Some((x, v)) = fits.min_by_key(|(x, v)| ((gross - x - v).abs(), x + v))
                && x + v > best.1 + best.2
            {
                best = (n + 1, x, v);
            }
        }
        if net + vat >= gross && best.1 + best.2 >= gross - fil {
            break;
        }
    }
    best
}

/// A summary refunds can still correct: its date, its id once issued, the net and VAT left on it, and what one credit
/// note and all it names must share (`invoices::credit_references`).
struct Room {
    date: String,
    id: Option<Uuid>,
    left: (Decimal, Decimal),
    alike: Alike,
}

/// Emirate of the establishment (`invoices::credit_location`), the e-commerce flag, B2C, deemed, within a VAT group,
/// e-invoicing exclusion, voluntary, destination.
type Alike = (String, bool, bool, bool, bool, Option<String>, bool, Option<String>);

/// The issued summaries of `customer` up to `until` with something left to credit, newest first: of one destination, or of
/// any (`None`).
fn summaries(
    docs: &[invoices::Stored],
    customer: Uuid,
    emirate: Option<Option<&str>>,
    until: &str,
    standard: bool,
    establishment: Option<&str>,
) -> Vec<Room> {
    let left = invoices::credits::left(docs, Some(customer), if standard { "S" } else { "O" });
    let mut out: Vec<_> = docs
        .iter()
        .filter(|s| s.issued() && s.kind == "invoice" && s.imported.is_none() && s.doc.input.currency == "AED")
        .filter(|s| s.doc.input.customer_id == Some(customer) && s.doc.input.issue_date.as_str() <= until)
        .filter(|s| emirate.is_none_or(|e| crate::filings::delivery(s) == e))
        .filter(|s| s.doc.input.debit_note.is_none() && !s.doc.input.deposit)
        .filter(|s| s.doc.bad_debts().unrecovered.is_zero())
        .filter_map(|s| left.get(&s.id).filter(|room| room.0 > Decimal::ZERO).map(|room| (s, *room)))
        .collect();
    out.sort_by(|(a, _), (b, _)| {
        (&b.doc.input.issue_date, b.created_at, b.id).cmp(&(&a.doc.input.issue_date, a.created_at, a.id))
    });
    out.into_iter()
        .map(|(s, left)| {
            let (location, online, _) = invoices::credit_location(s, establishment);
            Room {
                date: s.doc.input.issue_date.clone(),
                id: Some(s.id),
                left,
                alike: (
                    location.into(),
                    online,
                    s.doc.b2c,
                    s.doc.deemed,
                    s.doc.intra_group,
                    s.doc.excluded().map(str::to_string),
                    s.doc.einvoice_voluntary,
                    crate::filings::delivery(s).map(str::to_string),
                ),
            }
        })
        .collect()
}

/// The summaries for `emirate` first, each part from the newest.
fn nearest(rooms: &mut [Room], emirate: Option<&str>) {
    let far = |r: &Room| r.alike.7.as_deref() != emirate;
    rooms.sort_by(|a, b| (far(a), &b.date).cmp(&(far(b), &a.date)));
}

/// One credit note of a refund.
struct Note {
    /// The part of the refund it covers.
    amount: Decimal,
    net: Decimal,
    vat: Decimal,
    /// The e-commerce flag and the establishment of the summaries it corrects: `original` first, then `references`.
    online: bool,
    emirate: String,
    /// The summaries' destination.
    delivery: Option<String>,
    original: Option<Uuid>,
    references: Vec<Uuid>,
}

/// A refund of `gross` on `date` as credit notes: over the summaries in `rooms` from the newest, one note for those next
/// to each other that are alike, up to what is left on them, which it takes.
fn refund_notes(rooms: &mut [Room], date: &str, gross: Decimal, standard: bool) -> Vec<Note> {
    let mut open: Vec<_> = rooms.iter_mut().filter(|r| r.date.as_str() <= date && r.left.0 > Decimal::ZERO).collect();
    let (mut rest, mut notes) = (gross, Vec::new());
    for group in open.chunk_by_mut(|a, b| a.alike == b.alike).flat_map(|g| g.chunks_mut(1 + MAX_REFERENCES)) {
        let left: Vec<_> = group.iter().map(|r| r.left).collect();
        let (n, net, vat) = creditable(&left, rest, standard);
        if n == 0 {
            continue;
        }
        let (mut x, mut y) = (net, vat);
        for room in group[..n].iter_mut().map(|r| &mut r.left) {
            let (a, b) = (x.min(room.0), y.min(room.1));
            (x, y) = (x - a, y - b);
            *room = (room.0 - a, room.1 - b);
        }
        // One total in 21 is not a net and its 5%: the note then ends one fil beside the refund and covers it.
        let amount = if (rest - net - vat).abs() <= Decimal::new(1, 2) { rest } else { net + vat };
        rest -= amount;
        notes.push(Note {
            amount,
            net,
            vat,
            online: group[0].alike.1,
            emirate: group[0].alike.0.clone(),
            delivery: group[0].alike.7.clone(),
            original: group[0].id,
            references: group[1..n].iter().filter_map(|r| r.id).collect(),
        });
        if rest.is_zero() {
            break;
        }
    }
    notes
}

/// Salted, order-independent fingerprint of a report: its settlement id when it has one, else its rows.
fn fingerprint(salt: &str, marketplace: &str, reference: Option<&str>, rows: &[Row]) -> Vec<u8> {
    let body = match reference {
        Some(r) => format!("ref|{}", r.trim().to_uppercase()),
        None => {
            let mut lines: Vec<String> = rows
                .iter()
                .map(|r| format!("{}|{}|{}|{}", r.date, r.order.as_deref().unwrap_or(""), r.kind, r.amount.normalize()))
                .collect();
            lines.sort();
            lines.join("\n")
        }
    };
    crypto::sha256(format!("{salt}|{marketplace}|{body}").as_bytes()).to_vec()
}

/// Periods overlap when they share more than a boundary day (consecutive reports often end and start on
/// the same day).
fn overlaps(a: (&str, &str), b: (&str, &str)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// One explicit marketplace/order reference per line. The Amazon integration writes
/// "Amazon.ae order X (id X).". A word in an unrelated memo does not identify a sale.
fn order_links(marketplace: &str, input: &InvoiceInput) -> std::collections::BTreeSet<String> {
    let market = label(marketplace).to_uppercase();
    let mut links = std::collections::BTreeSet::new();
    let fields = [&input.notes, &input.purchase_order, &input.buyer_reference];
    for line in fields.into_iter().flatten().flat_map(|text| text.lines()) {
        let line = line.trim().trim_end_matches('.').to_uppercase();
        let Some(order) = line.strip_prefix(&market).and_then(|s| s.strip_prefix(" ORDER")) else { continue };
        let single = order.strip_prefix(' ');
        let Some(ids) = single.or_else(|| order.strip_prefix("S ")) else { continue };
        let ids = if let Some((id, suffix)) = ids.split_once(" (ID ") {
            if suffix.strip_suffix(')') != Some(id) {
                continue;
            }
            id
        } else {
            ids
        };
        let list = ids.replace(" AND ", ",");
        let ids: Vec<_> = list.split(',').map(str::trim).collect();
        if (single.is_some() && ids.len() != 1)
            || ids.iter().any(|id| {
                id.is_empty() || !id.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
            })
        {
            continue;
        }
        links.extend(ids.into_iter().map(str::to_string));
    }
    links
}

fn order_invoices<'a>(
    marketplace: &str,
    docs: &'a [invoices::Stored],
) -> HashMap<String, Option<&'a invoices::Stored>> {
    let mut orders = HashMap::new();
    for s in docs
        .iter()
        .filter(|s| s.issued() && s.kind == "invoice" && s.imported.is_none() && s.doc.input.currency == "AED")
    {
        for order in order_links(marketplace, &s.doc.input) {
            orders.entry(order).and_modify(|candidate| *candidate = None).or_insert(Some(s));
        }
    }
    orders
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Settings, bool)> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM marketplace_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    match row {
        Some(d) => Ok((open_doc(&ctx.dek, "marketplace_settings", ctx.id, &d)?, true)),
        None => Ok((Settings { salt: crypto::hex(&crypto::random_bytes::<16>()), ..Default::default() }, false)),
    }
}

async fn save_settings(st: &AppState, ctx: &CompanyCtx, s: &Settings) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO marketplace_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "marketplace_settings", ctx.id, s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

struct StoredSettlement {
    id: Uuid,
    status: String,
    created_at: OffsetDateTime,
    data: Settlement,
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<StoredSettlement>> {
    let rows = sqlx::query(
        "SELECT id, status, data, created_at FROM marketplace_settlements WHERE company_id = $1 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(StoredSettlement {
                id,
                status: r.get("status"),
                created_at: r.get("created_at"),
                data: open_doc(&ctx.dek, "marketplace_settlements", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

async fn save(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, s: &Settlement, status: &str) -> AppResult<()> {
    sqlx::query("UPDATE marketplace_settlements SET data = $3, status = $4 WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "marketplace_settlements", id, s))
        .bind(status)
        .execute(db)
        .await?;
    Ok(())
}

async fn save_step(st: &AppState, ctx: &CompanyCtx, id: Uuid, s: &Settlement) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, ctx, id, s, "importing").await?;
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Building a settlement from a report
// ---------------------------------------------------------------------------

struct Built {
    data: Settlement,
    credited: FeeCredits,
    /// The purchase recorded under the fee invoice's number already, and whether this settlement can pay it.
    fee_document: Option<(expenses::StoredExpense, bool)>,
    /// Per refunded order, what came back, while summaries without VAT from before the registration can still be credited.
    refunds_to_date: BTreeMap<String, Decimal>,
    fingerprint: Vec<u8>,
    duplicate: Option<StoredSettlement>,
    overlaps: Vec<StoredSettlement>,
    warnings: Vec<String>,
    settings: Settings,
}

async fn amazon_plugin(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM plugin_installs WHERE company_id = $1 AND plugin_id = $2)")
        .bind(ctx.id)
        .bind(AMAZON_PLUGIN)
        .fetch_one(&st.db)
        .await?)
}

async fn build(st: &AppState, ctx: &CompanyCtx, req: &ImportIn) -> AppResult<Built> {
    if !MARKETPLACES.contains(&req.marketplace.as_str()) {
        return Err(AppError::field("marketplace", "invalid"));
    }
    let clean = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let reference = clean(&req.reference);
    let fee_invoice = clean(&req.fee_invoice);
    let mut e = v::Errors::default();
    e.opt_text("reference", &reference, 100);
    e.opt_text("fee_invoice", &fee_invoice, 100);
    e.opt_text("supplier_name", &req.supplier_name, 200);
    let trn = clean(&req.supplier_trn).map(|t| v::compact_upper(&t));
    e.opt("supplier_trn", &trn, v::is_trn, "invalid_trn");
    if req.payouts.len() > 100 {
        e.add("payouts", "too_long");
    }
    for (i, p) in req.payouts.iter().enumerate() {
        if v::parse_date(&p.date).is_none() {
            e.add(format!("payouts.{i}.date"), "invalid_date");
        }
        if p.amount.is_zero() || p.amount.abs() > Decimal::from(1_000_000_000) || p.amount.scale() > 2 {
            e.add(format!("payouts.{i}.amount"), "out_of_range");
        }
        e.opt_text(&format!("payouts.{i}.reference"), &p.reference, 100);
    }
    if req.mapping.as_ref().is_some_and(|m| m.to_string().len() > 20_000) {
        e.add("mapping", "too_long");
    }
    e.finish()?;
    let rows: Vec<Row> =
        req.rows.iter().map(|r| Row { order: clean(&r.order), kind: r.kind.trim().to_string(), ..r.clone() }).collect();
    let dates = validate_rows(&rows)?;
    let cal = crate::filings::settings(&st.db, ctx.id).await?;
    let membership = crate::vat_group::Membership::load(st, ctx).await?;
    let sums = sums(&rows, &dates, |d| part_start(cal.as_ref(), &membership, d));
    let (settings, settings_saved) = load_settings(st, ctx).await?;
    let fingerprint = fingerprint(&settings.salt, &req.marketplace, reference.as_deref(), &rows);
    let mut previous = Vec::new();
    let mut duplicate = None;
    if settings_saved {
        let fp: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM marketplace_settlements WHERE company_id = $1 AND fingerprint = $2")
                .bind(ctx.id)
                .bind(&fingerprint)
                .fetch_optional(&st.db)
                .await?;
        for s in load_all(st, ctx).await? {
            if Some(s.id) == fp {
                duplicate = Some(s);
            } else if s.data.marketplace == req.marketplace {
                previous.push(s);
            }
        }
    }
    let profile = settings.profiles.get(&req.marketplace).cloned().unwrap_or_default();
    let supplier_name = clean(&req.supplier_name)
        .or(profile.supplier_name.clone())
        .or_else(|| default_supplier(&req.marketplace).map(str::to_string))
        .ok_or_else(|| AppError::field("supplier_name", "required"))?;
    let company = ctx.profile(&st.db).await?;
    let registered = company.vat_registered;
    let registered_on = crate::filings::purchase_registration(st, ctx).await?;
    let plugin = req.marketplace == "amazon" && amazon_plugin(st, ctx).await?;
    let orders_mode = req.orders_invoiced || plugin;
    // Sales made while registered are taxable whenever they are booked, and a summary with VAT is issued only while the
    // profile says registered. A report already booked is only shown.
    if !registered
        && !orders_mode
        && duplicate.as_ref().is_none_or(|s| s.status != "booked")
        && rows.iter().zip(&dates).any(|(r, d)| r.kind == "sale" && !r.amount.is_zero() && registered_on(*d))
    {
        return Err(AppError::field("rows", "final_vat_period"));
    }
    // And the other way round: no summary with VAT for sales outside the registration (`invoices::sale_registration`).
    if registered
        && !orders_mode
        && duplicate.as_ref().is_none_or(|s| s.status != "booked")
        && rows.iter().zip(&dates).any(|(r, d)| r.kind == "sale" && r.amount > Decimal::ZERO && !registered_on(*d))
    {
        return Err(AppError::field("rows", "outside_vat_registration"));
    }
    if registered && !orders_mode {
        let split = crate::filings::ecommerce_dates(st, ctx).await?;
        for (i, (r, d)) in rows.iter().zip(&dates).enumerate() {
            if r.kind == "sale" && !r.amount.is_zero() && r.emirate.is_none() && split(*d) {
                return Err(AppError::field(format!("rows.{i}.emirate"), "required"));
            }
        }
    }
    let mut warnings: Vec<String> = Vec::new();
    if plugin {
        warnings.push("plugin".into());
    }
    let fee_registered = registered_on(sums.end.expect("rows"));
    if !registered && !fee_registered {
        warnings.push("not_vat_registered".into());
    }
    let (start, end) = (sums.start.expect("rows").to_string(), sums.end.expect("rows").to_string());
    let name = label(&req.marketplace);
    let mut steps = Vec::new();
    let mut unbooked = Decimal::ZERO;
    let mut refunds_to_date: BTreeMap<String, Decimal> = BTreeMap::new();
    let docs = invoices::load_all(st, ctx).await?;
    let sales: Decimal = sums.parts.values().map(|m| m.2).sum();
    let refunds: Decimal = sums.parts.values().map(|m| m.3).sum();
    if orders_mode {
        // Keep ambiguous orders in clearing. A second invoice never wins by sort order.
        let orders = order_invoices(&req.marketplace, &docs);
        // Per invoice, so an invoice for several orders gets all their money in one payment, capped at its due.
        let mut per_invoice: BTreeMap<Uuid, (&invoices::Stored, Vec<&str>, Decimal)> = BTreeMap::new();
        for (order, net) in sums.by_order.iter().filter(|(_, n)| **n > Decimal::ZERO) {
            let Some(Some(inv)) = orders.get(&order.to_uppercase()) else { continue };
            let e = per_invoice.entry(inv.id).or_insert((inv, Vec::new(), Decimal::ZERO));
            e.1.push(order);
            e.2 += *net;
        }
        let mut paid_total = Decimal::ZERO;
        for (inv, orders, money) in per_invoice.into_values() {
            let paid = money.min(inv.doc.totals().due);
            if paid > Decimal::ZERO {
                paid_total += paid;
                steps.push(Step {
                    kind: "payment".into(),
                    date: end.clone(),
                    amount: paid,
                    total: paid,
                    order: Some(orders.join(", ")),
                    id: Some(inv.id),
                    number: inv.number.clone(),
                    ..Default::default()
                });
            }
        }
        let money: Decimal = rows.iter().filter(|r| r.kind == "sale").map(|r| r.amount).sum();
        unbooked = round2(money) - paid_total;
        if !unbooked.is_zero() {
            warnings.push("orders_unbooked".into());
        }
    } else {
        // VATP033: a refund corrects a supply to the same destination. Per destination, what is left on the summaries,
        // newest first.
        let establishment = company.address.emirate.as_deref();
        let mut rooms: BTreeMap<&Option<String>, Vec<Room>> = BTreeMap::new();
        // What was sold without VAT before the registration and can still come back, whatever its destination (no box splits
        // it). A refund of it takes back no VAT (Decree-Law Art. 61: that lowers output tax that was due), so whoever sends
        // the report says which refunds are of those days.
        let mut untaxed = match profile.customer_id.filter(|_| registered) {
            Some(c) => summaries(&docs, c, None, &end, false, establishment),
            None => Vec::new(),
        };
        // Those sales can be in another app: goods come back within months of a registration (its day is known when its
        // first period is).
        let new = |c: &crate::filings::Settings| {
            c.vat_first_end.is_some() && sums.start.is_some_and(|d| (d - c.vat_anchor).whole_days() < 183)
        };
        if !untaxed.is_empty() || (registered && cal.as_ref().is_some_and(new)) {
            for ((_, order), amount) in &sums.refunded {
                *refunds_to_date.entry(order.clone()).or_default() += *amount;
            }
        }
        let sold_before: std::collections::HashSet<&String> = req.before_registration.iter().flatten().collect();
        for ((part, emirate), (from, to, gross_sales, gross_refunds)) in &sums.parts {
            let month = part.to_string()[..7].to_string();
            let period = format!("{name} sales {from} – {to}");
            let rooms = rooms.entry(emirate).or_insert_with(|| match profile.customer_id {
                Some(c) => summaries(&docs, c, Some(emirate.as_deref()), &end, registered, establishment),
                None => Vec::new(),
            });
            if *gross_sales > Decimal::ZERO {
                let t = totals_of(&summary_line(period.clone(), *gross_sales, registered));
                rooms.insert(
                    0,
                    Room {
                        date: to.to_string(),
                        id: None,
                        left: (t.tax_exclusive, t.tax_total),
                        alike: (
                            establishment.unwrap_or("DXB").into(),
                            true,
                            true,
                            false,
                            false,
                            None,
                            false,
                            emirate.clone(),
                        ),
                    },
                );
                let total = t.tax_inclusive;
                steps.push(Step {
                    kind: "invoice".into(),
                    date: to.to_string(),
                    amount: *gross_sales,
                    total,
                    month: Some(month.clone()),
                    ecommerce: true,
                    emirate: emirate.clone(),
                    from: Some(from.to_string()),
                    ..Default::default()
                });
            }
            if *gross_refunds > Decimal::ZERO {
                // A refund corrects the summaries this import makes (of its part of the month or before) and the earlier ones of
                // these customers, up to what is left on them; `run` works it out again on the issued documents.
                let date = to.to_string();
                let here = (*part, emirate.clone());
                let before =
                    sums.refunded.range((here.clone(), String::new())..).take_while(|((to, _), _)| *to == here);
                let before = before.filter(|((_, order), _)| registered && sold_before.contains(order));
                let before = round2(before.map(|(_, x)| *x).sum::<Decimal>()).min(*gross_refunds);
                nearest(&mut untaxed, emirate.as_deref());
                let mut amount = Decimal::ZERO;
                for (rooms, refunded, earlier) in
                    [(&mut untaxed, before, true), (rooms, *gross_refunds - before, false)]
                {
                    if refunded.is_zero() {
                        continue;
                    }
                    let notes = refund_notes(rooms, &date, refunded, registered && !earlier);
                    amount += notes.iter().map(|n| n.amount).sum::<Decimal>();
                    steps.extend(notes.into_iter().map(|n| Step {
                        kind: "credit_note".into(),
                        date: date.clone(),
                        amount: n.amount,
                        total: n.net + n.vat,
                        month: Some(month.clone()),
                        ecommerce: n.online,
                        emirate: n.delivery,
                        from: Some(from.to_string()),
                        original: n.original,
                        before_registration: earlier,
                        ..Default::default()
                    }));
                }
                if amount < *gross_refunds {
                    unbooked += *gross_refunds - amount;
                    if !warnings.iter().any(|w| w == "refunds_without_invoice") {
                        warnings.push("refunds_without_invoice".into());
                    }
                }
            }
        }
    }
    // The fees: one expense (a supplier credit note when the report gives more back than it charges).
    let supplier_trn = trn.or_else(|| {
        let same = profile.supplier_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&supplier_name));
        if same { profile.supplier_trn.clone() } else { None }
    });
    let supplier = FeeSupplier { name: &supplier_name, trn: supplier_trn.as_deref() };
    let mut recoverable = fee_registered && fee_invoice.is_some() && supplier.trn.is_some();
    let mut percent = None;
    let mut credited = FeeCredits::default();
    let mut fee_document = None;
    if !sums.fees.is_zero() || !sums.fee_vat.is_zero() {
        let credit = sums.fees < Decimal::ZERO || (sums.fees.is_zero() && sums.fee_vat < Decimal::ZERO);
        let sign = if credit { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        let (net, vat) = (sums.fees * sign, sums.fee_vat * sign);
        if vat < Decimal::ZERO {
            return Err(AppError::field("rows", "fee_vat_sign"));
        }
        let mut original = None;
        if credit && fee_registered && vat > Decimal::ZERO {
            let existing = duplicate.as_ref().and_then(|s| s.data.steps.iter().find(|x| x.kind == "expense_credit"));
            if let Some(done) = existing.filter(|x| x.id.is_some()) {
                // A re-import never tries to credit the same amount a second time.
                original = done.original;
                percent = duplicate.as_ref().and_then(|s| s.data.recoverable_percent);
                recoverable = duplicate.as_ref().is_some_and(|s| s.data.recoverable);
            } else {
                let chosen = existing.and_then(|x| x.original).or(req.fee_expense_id);
                let id = fee_origin(&previous, chosen, &end, net, vat, supplier)?;
                let expense = expenses::load_one(st, ctx, id).await.map_err(fee_error)?;
                credited = FeeCredits::for_expense(&previous, id);
                let p = fee_share(st, ctx, expense, &end, (net, vat), supplier, credited).await?;
                (original, recoverable, percent) = (Some(id), p > Decimal::ZERO, Some(p));
            }
        }
        if duplicate.is_none() && fee_invoice.is_some() && !req.allow_duplicate {
            let all = expenses::load_range_all(st, ctx, None, None).await?;
            let used = fee_documents(&previous);
            let end = sums.end.expect("rows");
            fee_document = recorded_fee(&all, supplier, fee_invoice.clone(), credit, net + vat, end, &used)
                .map(|(e, pays)| (e.clone(), pays));
        }
        if let Some((e, true)) = &fee_document {
            // Its input tax is the recorded purchase's own.
            (recoverable, percent) = (e.data.claims_input_tax(), credit.then_some(e.data.recoverable_percent));
        }
        if vat.is_zero() {
            warnings.push("no_fee_vat".into());
        } else if !recoverable {
            warnings.push("fee_vat_not_recoverable".into());
        }
        steps.push(Step {
            kind: if credit { "expense_credit" } else { "expense" }.into(),
            date: end.clone(),
            amount: net,
            vat,
            total: (net + vat) * sign,
            original,
            ..Default::default()
        });
    }
    if req.payouts.is_empty() {
        warnings.push("no_payout".into());
    }
    let payouts: Vec<Payout> =
        req.payouts.iter().map(|p| Payout { id: Uuid::now_v7(), amount: round2(p.amount), ..p.clone() }).collect();
    // 1160: debited by what the customers' documents (or payments) bring in, credited by refunds and fees,
    // and by the payouts once matched.
    let flow: Decimal = steps
        .iter()
        .map(|s| match s.kind.as_str() {
            "invoice" | "payment" => s.total,
            _ => -s.total,
        })
        .sum();
    let left = flow - payouts.iter().map(|p| p.amount).sum::<Decimal>();
    // Nothing may land in a filed VAT period, payments included (they post on their date): checked before
    // anything is booked, so a settlement never stops halfway.
    for s in &steps {
        if let Some(d) = v::parse_date(&s.date) {
            if crate::filings::is_locked(&st.db, ctx.id, Some(d)).await? {
                warnings.push(format!("period_locked:{d}"));
            }
        }
    }
    let data = Settlement {
        marketplace: req.marketplace.clone(),
        reference: reference.clone(),
        start,
        end,
        orders_mode,
        sales: round2(sales),
        refunds: round2(refunds),
        fees: sums.fees,
        fee_vat: sums.fee_vat,
        other: sums.other,
        recoverable: recoverable && !sums.fee_vat.is_zero(),
        recoverable_percent: percent,
        fee_invoice,
        allow_duplicate: req.allow_duplicate,
        supplier_name,
        supplier_trn,
        payouts,
        steps,
        rows: rows.len(),
        orders: rows.iter().filter_map(|r| r.order.as_deref()).collect::<std::collections::HashSet<_>>().len(),
        unbooked: round2(unbooked),
        left: round2(left),
    };
    let overlapping =
        previous.into_iter().filter(|s| overlaps((&s.data.start, &s.data.end), (&data.start, &data.end))).collect();
    Ok(Built {
        data,
        credited,
        fee_document,
        refunds_to_date,
        fingerprint,
        duplicate,
        overlaps: overlapping,
        warnings,
        settings,
    })
}

#[derive(Clone, Copy)]
struct FeeSupplier<'a> {
    name: &'a str,
    trn: Option<&'a str>,
}

impl FeeSupplier<'_> {
    fn matches(self, name: &str, trn: Option<&str>) -> bool {
        match (self.trn, trn) {
            (Some(a), Some(b)) => a == b,
            _ => self.name.eq_ignore_ascii_case(name),
        }
    }
}

/// The purchases earlier settlements booked or paid their fees with.
fn fee_documents(settlements: &[StoredSettlement]) -> Vec<Uuid> {
    let steps = settlements.iter().flat_map(|s| &s.data.steps);
    steps.filter(|x| matches!(x.kind.as_str(), "expense" | "expense_credit")).filter_map(|x| x.id).collect()
}

/// The purchase that records the fee invoice (a credit note: `credit`) `number` of `supplier` already, whichever way it
/// came (`expenses::same_document`), and whether a settlement that kept `total` for it on `day` can pay it: a bill in
/// the books with as much open, or one entered as kept by the marketplace that no settlement (`used`) booked.
fn recorded_fee<'a>(
    all: &'a [expenses::StoredExpense],
    supplier: FeeSupplier<'_>,
    number: Option<String>,
    credit: bool,
    total: Decimal,
    day: Date,
    used: &[Uuid],
) -> Option<(&'a expenses::StoredExpense, bool)> {
    let fee = ExpenseData {
        supplier_name: supplier.name.into(),
        supplier_trn: supplier.trn.map(str::to_string),
        document_number: number,
        credit_note: credit,
        ..Default::default()
    };
    let kept = |e: &expenses::StoredExpense| {
        e.booked()
            && e.data.payment_method.as_deref() == Some(METHOD)
            && e.data.gross() == total
            && !used.contains(&e.id)
    };
    let pays = |e: &expenses::StoredExpense| {
        e.data.currency == "AED"
            && (kept(e) || (expenses::ensure_payable_on(e, day).is_ok() && e.open_balance() >= total))
    };
    let mut recorded: Vec<_> = all
        .iter()
        .filter(|e| e.data.reversal.is_none() && expenses::same_purchase(&fee, &e.data))
        .map(|e| (e, pays(e)))
        .collect();
    recorded.sort_by_key(|(_, pays)| !pays);
    recorded.into_iter().next()
}

/// `409 duplicate`: the fee invoice is recorded, and what is open on it is not what the marketplace kept.
fn fee_recorded(e: &expenses::StoredExpense) -> AppError {
    AppError::conflict(
        "duplicate",
        format!(
            "The fee invoice is already recorded on {} and cannot be paid from this settlement ({}): it is paid, \
             waiting for approval, or less is open than the marketplace kept",
            e.data.date, e.id
        ),
    )
}

/// The fee credits that lower what is still deferred of the fee they correct (`Step::undefers`): the fee, the credit and
/// the fee's part of it, for `filings::deferrals`. One credit note paid by several settlements counts once.
pub(crate) async fn fee_credits(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Uuid, Decimal)>> {
    let all = load_all(st, ctx).await?;
    let steps = all.iter().flat_map(|s| &s.data.steps).filter(|x| x.undefers);
    Ok(credit_shares(steps.filter_map(|x| Some((x.original?, x.id?, x.vat)))))
}

/// Each credit document once per fee, with the part of its VAT the settlements took back of that fee.
fn credit_shares(steps: impl Iterator<Item = (Uuid, Uuid, Decimal)>) -> Vec<(Uuid, Uuid, Decimal)> {
    let (mut taken, mut whole) = (BTreeMap::new(), BTreeMap::new());
    for (fee, credit, vat) in steps {
        *taken.entry((fee, credit)).or_insert(Decimal::ZERO) += vat;
        *whole.entry(credit).or_insert(Decimal::ZERO) += vat;
    }
    let share = |credit, vat: Decimal| vat.checked_div(whole[&credit]).unwrap_or_default();
    taken.into_iter().map(|((fee, credit), vat)| (fee, credit, share(credit, vat))).collect()
}

/// Match only this marketplace's original charges. Earlier credits and interrupted imports reserve
/// their shares. A single exact match can be selected automatically, a partial credit needs a link.
fn fee_origin(
    previous: &[StoredSettlement],
    chosen: Option<Uuid>,
    end: &str,
    net: Decimal,
    vat: Decimal,
    supplier: FeeSupplier<'_>,
) -> AppResult<Uuid> {
    let steps = || {
        previous
            .iter()
            .filter(|s| supplier.matches(&s.data.supplier_name, s.data.supplier_trn.as_deref()))
            .flat_map(|s| &s.data.steps)
    };
    let mut available = HashMap::new();
    for x in steps().filter(|x| x.kind == "expense" && x.date.as_str() <= end) {
        if let Some(id) = x.id {
            // One fee invoice can be paid by several settlements.
            let a = available.entry(id).or_insert((Decimal::ZERO, Decimal::ZERO));
            *a = (a.0 + x.amount, a.1 + x.vat);
        }
    }
    for x in steps().filter(|x| x.kind == "expense_credit") {
        if let Some((n, v)) = x.original.and_then(|id| available.get_mut(&id)) {
            *n -= x.amount;
            *v -= x.vat;
        }
    }
    if let Some(id) = chosen {
        if available.get(&id).is_some_and(|&(n, v)| net <= n && vat <= v) {
            return Ok(id);
        }
        return Err(AppError::field("fee_expense_id", "invalid"));
    }
    let mut candidates = available.into_iter().filter(|(_, (n, v))| *n >= net && *v >= vat);
    match (candidates.next(), candidates.next()) {
        (Some((id, left)), None) if left == (net, vat) => Ok(id),
        _ => Err(AppError::field("fee_expense_id", "required")),
    }
}

fn fee_error(e: AppError) -> AppError {
    match e {
        AppError::Api { code: "not_found", .. } => AppError::field("fee_expense_id", "invalid"),
        _ => e,
    }
}

/// Earlier credit steps whose purchase was saved, including interrupted settlements.
/// Import holds the company's marketplace lease from planning through posting.
#[derive(Default, Clone, Copy)]
struct FeeCredits {
    vat: Decimal,
    reversed: Decimal,
}

impl FeeCredits {
    fn for_expense(previous: &[StoredSettlement], id: Uuid) -> Self {
        let mut credited = Self::default();
        for s in previous {
            for step in &s.data.steps {
                if step.kind == "expense_credit" && step.original == Some(id) && step.id.is_some() {
                    let percent = s.data.recoverable_percent.unwrap_or(if s.data.recoverable {
                        Decimal::ONE_HUNDRED
                    } else {
                        Decimal::ZERO
                    });
                    credited.vat += step.vat;
                    credited.reversed += round2(step.vat * percent / Decimal::ONE_HUNDRED);
                }
            }
        }
        credited
    }
}

/// VAT Decree-Law Art. 63(2). Compute the share of the linked tax, including the original period's
/// residual allocation. A deferral until verified only moves the tax to a later return: the credit takes it back in full,
/// and what is still held follows it (`Step::undefers`).
async fn fee_share(
    st: &AppState,
    ctx: &CompanyCtx,
    e: expenses::StoredExpense,
    end: &str,
    (net, vat): (Decimal, Decimal),
    supplier: FeeSupplier<'_>,
    credited: FeeCredits,
) -> AppResult<Decimal> {
    let totals = e.data.totals();
    if !e.booked()
        || !supplier.matches(&e.data.supplier_name, e.data.supplier_trn.as_deref())
        || totals.net_aed < net
        || e.data.credit_note
        || e.data.currency != "AED"
        || e.data.date.as_str() > end
        || vat <= Decimal::ZERO
        || totals.vat_aed < vat
    {
        return Err(AppError::field("fee_expense_id", "invalid"));
    }
    let day = v::parse_date(end).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    let windows = Box::pin(crate::filings::deferrals(st, ctx, None)).await?;
    let residual = if totals.residual_vat_aed.is_zero() {
        (Decimal::ZERO, Decimal::ZERO)
    } else {
        Box::pin(crate::ledger::residual(st, ctx, &windows, &[&e])).await?.of(e.id)
    };
    let changes: Decimal = e.input_vat_changes_with(residual).iter().filter(|c| c.date <= day).map(|c| c.box9).sum();
    let paid = totals.recoverable_vat_aed + residual.0 + changes;
    let percent =
        if e.data.lines.is_empty() && e.data.attribution == "taxable" && changes.is_zero() && !e.data.cash_blocked() {
            e.data.recoverable_percent
        } else {
            round2(paid * Decimal::ONE_HUNDRED / totals.vat_aed).clamp(Decimal::ZERO, Decimal::ONE_HUNDRED)
        };
    // Allocate the tax actually recovered on the invoice cumulatively. Rounding each credit's
    // share separately could reverse a fil twice. Keep the original rate whenever it fits.
    let cumulative = round2((credited.vat + vat) * paid / totals.vat_aed);
    let this = (cumulative - credited.reversed).clamp(Decimal::ZERO, vat);
    if round2(vat * percent / Decimal::ONE_HUNDRED) == this {
        return Ok(percent);
    }
    Ok((this * Decimal::ONE_HUNDRED / vat).round_dp(12).normalize())
}

// ---------------------------------------------------------------------------
// Booking
// ---------------------------------------------------------------------------

/// The consumer customer of a marketplace's summaries, created on the first import with the company's own
/// address (a simplified tax invoice needs none of the buyer's, Executive Regulation Art. 59(2)).
async fn customer_for(st: &AppState, ctx: &CompanyCtx, marketplace: &str, profile: &mut Profile) -> AppResult<Uuid> {
    if let Some(id) = profile.customer_id {
        if customers::load(&st.db, ctx, id).await.is_ok() {
            return Ok(id);
        }
    }
    let address = ctx.profile(&st.db).await?.address;
    let data = CustomerData {
        kind: "individual".into(),
        name: format!("{} customers", label(marketplace)),
        address,
        notes: Some(format!(
            "Consumers buying through {}: marketplace settlements are billed here.",
            label(marketplace)
        )),
        ..Default::default()
    };
    let c = customers::insert(st, ctx, data, true).await?;
    profile.customer_id = Some(c.id);
    Ok(c.id)
}

/// The reference every payment of this settlement carries: recognises a payment an interrupted import made.
fn payment_reference(s: &Settlement, id: Uuid) -> String {
    let short = id.simple().to_string();
    let r = s.reference.clone().unwrap_or_else(|| format!("{}–{}", s.start, s.end));
    format!(
        "{} settlement {} #{}",
        label(&s.marketplace),
        r.chars().take(60).collect::<String>(),
        &short[short.len() - 8..]
    )
}

/// `409` for a payment an import recorded (`payment_reference`): the settlement is booked with it, and importing the report
/// again would not bring it back.
pub(crate) fn ensure_not_settled(method: &str, reference: Option<&str>) -> AppResult<()> {
    let named = reference.and_then(|r| r.rsplit_once(" #")).filter(|(r, _)| r.contains(" settlement "));
    if method == METHOD && named.is_some_and(|(_, id)| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(AppError::conflict(
            "settlement_payment",
            "A marketplace settlement recorded this payment and keeps it: correct the document with a credit note",
        ));
    }
    Ok(())
}

/// `net`: what its line charges before VAT.
fn document_input(s: &Settlement, step: &Step, customer: Uuid, net: Decimal, registered: bool) -> InvoiceInput {
    let name = label(&s.marketplace);
    let from = step.from.clone().unwrap_or_else(|| step.date.clone());
    let what = if step.kind == "credit_note" { "refunds" } else { "sales" };
    let description = format!("{name} {what} {from} – {}", step.date);
    let reference = s.reference.as_deref().map(|r| format!(", settlement {r}")).unwrap_or_default();
    InvoiceInput {
        kind: step.kind.clone(),
        transaction_flags: if step.ecommerce { "00000010" } else { "00000000" }.into(),
        delivery: step
            .emirate
            .as_ref()
            .map(|emirate| invoices::Delivery { emirate: Some(emirate.clone()), ..Default::default() }),
        customer_id: Some(customer),
        issue_date: step.date.clone(),
        due_date: (step.kind == "invoice").then(|| step.date.clone()),
        period_start: Some(from.clone()),
        period_end: Some(step.date.clone()),
        lines: vec![Line { unit_price: net, ..summary_line(description, step.amount, registered) }],
        notes: Some(format!(
            "Summary of the {what} to consumers through {name} from {from} to {}{reference}, invoiced to the customers by the \
             marketplace on the seller's behalf or outside Fiscenvo. Collected by the marketplace (1160 Marketplace clearing).",
            step.date
        )),
        ..Default::default()
    }
}

/// Records what the marketplace kept for its own invoice as the payment of that bill, out of 1160.
async fn pay_fee(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    bill: Uuid,
    date: Date,
    amount: Decimal,
    reference: &str,
) -> AppResult<()> {
    let id = Uuid::now_v7();
    expenses::lock_unbatched(&mut *tx, ctx, &[bill]).await?;
    expenses::change_payments(st, &mut *tx, ctx, bill, false, |e, list| {
        if expenses::ensure_payable_on(e, date).is_err() || amount > e.open_balance() {
            return Err(fee_recorded(e));
        }
        list.push(expenses::BillPayment {
            id,
            date: date.to_string(),
            amount,
            method: METHOD.into(),
            reference: Some(reference.into()),
            ..Default::default()
        });
        Ok(())
    })
    .await?;
    ctx.audit_tx(tx, "expense.payment_recorded", json!({ "expense_id": bill, "payment_id": id })).await
}

async fn run(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    s: &mut Settlement,
    customer: Option<Uuid>,
    resume: bool,
    credited: FeeCredits,
) -> AppResult<()> {
    // An interrupted plan may predate a second invoice for an order, or the explicit reference format.
    let docs = if resume && s.orders_mode { invoices::load_all(st, ctx).await? } else { Vec::new() };
    let current = order_invoices(&s.marketplace, &docs);
    let company = ctx.profile(&st.db).await?;
    let registered = company.vat_registered;
    let reference = payment_reference(s, id);
    let ours = |p: &invoices::Payment| p.method == METHOD && p.reference.as_deref() == Some(reference.as_str());
    let mut i = 0;
    // A refund planned as one credit note may need several (`refund_notes`), so the list can grow.
    while i < s.steps.len() {
        if s.steps[i].done {
            i += 1;
            continue;
        }
        let step = s.steps[i].clone();
        match step.kind.as_str() {
            "invoice" | "credit_note" => {
                let customer = customer.ok_or_else(|| AppError::internal("marketplace customer missing"))?;
                let draft = match step.id {
                    Some(id) => Some(invoices::load(st, ctx, id).await?).filter(|d| !d.issued()),
                    None => None,
                };
                // A credit note not issued yet is planned on what the summaries have left now: something can have been
                // credited since the report was checked, and an interrupted import resumes with a draft.
                if step.id.is_none() || (draft.is_some() && step.kind == "credit_note") {
                    let registered = registered && !step.before_registration;
                    let mut input = document_input(s, &step, customer, net_of(step.amount, registered), registered);
                    if step.kind == "credit_note" {
                        let docs = invoices::load_all(st, ctx).await?;
                        let (to, establishment) = (step.emirate.as_deref(), company.address.emirate.as_deref());
                        let only = (!step.before_registration).then_some(to);
                        let mut open = summaries(&docs, customer, only, &step.date, registered, establishment);
                        nearest(&mut open, to);
                        let notes = refund_notes(&mut open, &step.date, step.amount, registered);
                        let short = step.total - notes.iter().map(|n| n.net + n.vat).sum::<Decimal>();
                        s.unbooked += short;
                        s.left += short;
                        let planned = |n: &Note, id: Option<Uuid>| Step {
                            id,
                            amount: n.amount,
                            total: n.net + n.vat,
                            ecommerce: n.online,
                            emirate: n.delivery.clone(),
                            original: n.original,
                            ..step.clone()
                        };
                        let Some(note) = notes.first() else {
                            (s.steps[i].amount, s.steps[i].total) = (Decimal::ZERO, Decimal::ZERO);
                            s.steps[i].id = None;
                            s.steps[i].done = true;
                            save_step(st, ctx, id, s).await?;
                            if let Some(d) = draft {
                                crate::trash::move_to_trash(st, ctx, "invoice", d.id).await?;
                            }
                            continue;
                        };
                        s.steps[i] = planned(note, step.id);
                        s.steps.splice(i + 1..i + 1, notes[1..].iter().map(|n| planned(n, None)));
                        input = document_input(s, &s.steps[i], customer, note.net, registered);
                        input.emirate = Some(note.emirate.clone());
                        let named = |id: &Uuid| {
                            let o = docs.iter().find(|o| o.id == *id).expect("one of `docs`");
                            invoices::InvoiceRef {
                                invoice_id: Some(o.id),
                                number: o.number.clone().unwrap_or_default(),
                                issue_date: o.doc.input.issue_date.clone(),
                            }
                        };
                        let original = named(&note.original.expect("issued"));
                        input.credit_note = Some(CreditNoteRef {
                            original_invoice_id: original.invoice_id,
                            original_number: Some(original.number),
                            original_issue_date: Some(original.issue_date),
                            // Goods returned or the supply cancelled: Federal Decree-Law 8/2017 Art. 61(1).
                            reason_code: "DL8.61.1.D".into(),
                            reason: Some(format!("Refunds to {} customers", label(&s.marketplace))),
                            event_date: None,
                            references: note.references.iter().map(named).collect(),
                            previous_aed: None,
                            values: Vec::new(),
                        });
                    }
                    let mut tx = ctx.begin(&st.db).await?;
                    if let Some(mut d) = draft {
                        invoices::normalize(&mut input);
                        invoices::validate(&input)?;
                        d.doc.input = input;
                        invoices::save_in(&mut tx, ctx, &mut [&mut d]).await?;
                    } else {
                        let doc = invoices::insert_draft_in(ctx, &mut tx, input).await?;
                        crate::review::consider_in(&mut tx, ctx, "invoice", doc, Some("import")).await?;
                        s.steps[i].id = Some(doc);
                    }
                    save(&mut tx, ctx, id, s, "importing").await?;
                    tx.commit().await?;
                }
                let doc = s.steps[i].id.expect("saved");
                let mut d = invoices::load(st, ctx, doc).await?;
                if !d.issued() {
                    d = Box::pin(invoices::issue_one(st, ctx, doc)).await?;
                }
                s.steps[i].number = d.number.clone();
                if step.kind == "credit_note" {
                    // An import interrupted after issue, or planned by another rounding, follows the note as issued.
                    let short = s.steps[i].total - d.doc.totals().tax_inclusive;
                    s.steps[i].total -= short;
                    s.unbooked += short;
                    s.left += short;
                }
                // An invoice is paid, a credit note refunded, by the marketplace.
                let due = d.doc.totals().due;
                if due > Decimal::ZERO && !d.doc.payments.iter().any(ours) {
                    let pay = PaymentIn {
                        date: d.doc.input.issue_date.clone(),
                        amount: due,
                        method: METHOD.into(),
                        reference: Some(reference.clone()),
                        allow_duplicate: true, // `ours` recognises a payment this settlement recorded already
                        ..Default::default()
                    };
                    invoices::record_payment(st, ctx, doc, pay).await?;
                }
            }
            "payment" => {
                let doc = step.id.expect("planned with its invoice");
                let d = invoices::load(st, ctx, doc).await?;
                let amount = step.amount.min(d.doc.totals().due);
                let linked = !resume
                    || step.order.as_deref().is_some_and(|orders| {
                        orders.split(", ").all(|order| {
                            current.get(&order.to_uppercase()).copied().flatten().is_some_and(|s| s.id == doc)
                        })
                    });
                let recorded = if let Some(p) = d.doc.payments.iter().find(|p| ours(p)) {
                    // The payment committed before the import checkpoint.
                    p.amount
                } else if linked && d.issued() && amount > Decimal::ZERO {
                    let pay = PaymentIn {
                        date: step.date.clone(),
                        amount,
                        method: METHOD.into(),
                        reference: Some(reference.clone()),
                        ..Default::default()
                    };
                    invoices::record_payment_on(st, ctx, d, pay).await?;
                    amount
                } else {
                    Decimal::ZERO
                };
                // The invoice may have been partly or fully paid elsewhere since planning. Persist
                // the executed amount and both sides of the shortfall with this step.
                let short = step.total - recorded;
                s.unbooked += short;
                s.left -= short;
                s.steps[i].total = recorded;
                s.steps[i].amount = recorded;
            }
            _ if step.id.is_none() => {
                // The fees, paid by the marketplace keeping them. Input VAT only with the marketplace's tax
                // invoice (Federal Decree-Law 8/2017 Art. 55(1)(a)); without it the VAT is part of the cost.
                let date = v::parse_date(&step.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
                let credit = step.kind == "expense_credit";
                let what = if credit { "fee credits" } else { "fees" };
                let reference = s.reference.as_deref().map(|r| format!(", settlement {r}")).unwrap_or_default();
                let total = step.amount + step.vat;
                let used = fee_documents(&load_all(st, ctx).await?);
                let mut tx = ctx.begin(&st.db).await?;
                crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?;
                s.steps[i].undefers = step.original.is_some();
                // One supplier document is one purchase, under the lock every save of a numbered one takes.
                if s.fee_invoice.is_some() && !s.allow_duplicate {
                    let all = expenses::documents_locked(&mut tx, ctx).await?;
                    let supplier = FeeSupplier { name: &s.supplier_name, trn: s.supplier_trn.as_deref() };
                    if let Some((e, pays)) =
                        recorded_fee(&all, supplier, s.fee_invoice.clone(), credit, total, date, &used)
                    {
                        if !pays {
                            return Err(fee_recorded(e));
                        }
                        if e.is_bill() {
                            pay_fee(st, ctx, &mut tx, e.id, date, total, &payment_reference(s, id)).await?;
                        }
                        (s.steps[i].id, s.steps[i].recorded) = (Some(e.id), true);
                        s.recoverable = e.data.claims_input_tax();
                        s.recoverable_percent = credit.then_some(e.data.recoverable_percent);
                        s.steps[i].done = true;
                        save(&mut tx, ctx, id, s, "importing").await?;
                        tx.commit().await?;
                        continue;
                    }
                }
                let mut original_document = None;
                if let Some(origin) = step.original {
                    let expense = expenses::load_locked(&mut tx, ctx, origin, false).await.map_err(fee_error)?;
                    original_document = expense.data.document_number.clone();
                    let supplier = FeeSupplier { name: &s.supplier_name, trn: s.supplier_trn.as_deref() };
                    let p =
                        fee_share(st, ctx, expense, &step.date, (step.amount, step.vat), supplier, credited).await?;
                    s.recoverable_percent = Some(p);
                    s.recoverable = p > Decimal::ZERO;
                }
                let data = ExpenseData {
                    original_document,
                    date: step.date.clone(),
                    supplier_name: s.supplier_name.clone(),
                    supplier_trn: s.supplier_trn.clone(),
                    document_number: s.fee_invoice.clone(),
                    description: format!("{} {what} {} – {}{reference}", label(&s.marketplace), s.start, s.end),
                    net_amount: step.amount,
                    vat_amount: step.vat,
                    treatment: if step.vat.is_zero() { "out_of_scope" } else { "standard" }.into(),
                    recoverable_percent: s.recoverable_percent.unwrap_or(if s.recoverable {
                        Decimal::ONE_HUNDRED
                    } else {
                        Decimal::ZERO
                    }),
                    payment_method: Some(METHOD.into()),
                    credit_note: credit,
                    ..Default::default()
                };
                let mut data = data;
                data.normalize();
                data.validate()?;
                // Kept from the payout by the marketplace, not a member's purchase: booked without approval.
                let e = expenses::insert_row(&mut tx, ctx, data, date, None, None, Some(ctx.auth.user_id)).await?;
                crate::review::consider_in(&mut tx, ctx, "expense", e.id, Some("import")).await?;
                s.steps[i].id = Some(e.id);
                save(&mut tx, ctx, id, s, "importing").await?;
                tx.commit().await?;
                expenses::inserted(st, ctx, &e).await;
            }
            _ => {}
        }
        s.steps[i].done = true;
        save_step(st, ctx, id, s).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/marketplaces", get(list))
        .route("/api/companies/{cid}/marketplaces/preview", post(preview))
        .route("/api/companies/{cid}/marketplaces/import", post(import))
}

fn payments_booked(s: &Settlement) -> usize {
    s.steps.iter().filter(|x| x.kind == "payment" && x.done && x.total > Decimal::ZERO).count()
}

fn settlement_json(s: &StoredSettlement, lines: &HashMap<Uuid, (Uuid, Date)>) -> Value {
    let d = &s.data;
    let payouts: Vec<Value> = d
        .payouts
        .iter()
        .map(|p| {
            let line = lines.get(&p.id).map(|(id, date)| json!({ "id": id, "date": date.to_string() }));
            json!({ "id": p.id, "date": p.date, "amount": p.amount, "reference": p.reference, "bank_line": line })
        })
        .collect();
    json!({
        "id": s.id, "status": s.status, "created_at": rfc3339(s.created_at),
        "marketplace": d.marketplace, "reference": d.reference, "start": d.start, "end": d.end,
        "orders_mode": d.orders_mode, "rows": d.rows, "orders": d.orders,
        "sales": d.sales, "refunds": d.refunds, "fees": d.fees, "fee_vat": d.fee_vat, "other": d.other,
        "recoverable": d.recoverable, "fee_invoice": d.fee_invoice, "supplier_name": d.supplier_name,
        "unbooked": d.unbooked, "left": d.left, "payouts": payouts,
        "documents": d.steps.iter().filter(|x| x.kind != "payment" && !(x.done && x.id.is_none())).map(step_json).collect::<Vec<_>>(),
        "payments": payments_booked(d),
    })
}

fn step_json(x: &Step) -> Value {
    json!({ "kind": x.kind, "date": x.date, "month": x.month, "emirate": x.emirate, "amount": x.amount, "vat": x.vat, "total": x.total,
            "id": x.id, "number": x.number, "done": x.done, "original": x.original, "recorded": x.recorded })
}

fn plan_json(b: &Built) -> Value {
    let d = &b.data;
    let brief = |s: &StoredSettlement| json!({ "id": s.id, "reference": s.data.reference, "start": s.data.start, "end": s.data.end, "status": s.status });
    json!({
        "marketplace": d.marketplace, "reference": d.reference, "start": d.start, "end": d.end,
        "orders_mode": d.orders_mode, "rows": d.rows, "orders": d.orders,
        "sales": d.sales, "refunds": d.refunds, "fees": d.fees, "fee_vat": d.fee_vat, "other": d.other,
        "recoverable": d.recoverable, "supplier_name": d.supplier_name, "supplier_trn": d.supplier_trn,
        "unbooked": d.unbooked, "left": d.left, "payouts": d.payouts,
        "documents": d.steps.iter().filter(|x| x.kind != "payment").map(step_json).collect::<Vec<_>>(),
        "payments": d.steps.iter().filter(|x| x.kind == "payment").map(|x| json!({ "order": x.order, "amount": x.amount, "invoice": x.number })).collect::<Vec<_>>(),
        "warnings": b.warnings,
        "refunds_to_date": b.refunds_to_date.iter().map(|(order, x)| match v::parse_date(order) {
            Some(day) => json!({ "order": order, "date": day.to_string(), "amount": round2(*x) }),
            None => json!({ "order": order, "amount": round2(*x) }),
        }).collect::<Vec<_>>(),
        "fee_document": b.fee_document.as_ref().map(|(e, pays)| json!({ "id": e.id, "date": e.data.date,
            "number": e.data.document_number, "open": e.open_balance(), "pays": pays })),
        "duplicate": b.duplicate.as_ref().map(brief),
        "overlaps": b.overlaps.iter().map(brief).collect::<Vec<_>>(),
    })
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    let (settings, _) = load_settings(&st, &ctx).await?;
    let lines = crate::bank::payout_lines(&st, &ctx).await?;
    let settlements: Vec<Value> = load_all(&st, &ctx).await?.iter().map(|s| settlement_json(s, &lines)).collect();
    let profiles: BTreeMap<&str, Value> = MARKETPLACES
        .iter()
        .map(|m| {
            let p = settings.profiles.get(*m).cloned().unwrap_or_default();
            let supplier = p.supplier_name.or_else(|| default_supplier(m).map(str::to_string));
            (
                *m,
                json!({ "supplier_name": supplier, "supplier_trn": p.supplier_trn, "orders_invoiced": p.orders_invoiced,
                         "customer_id": p.customer_id, "mapping": p.mapping }),
            )
        })
        .collect();
    let plugin = amazon_plugin(&st, &ctx).await?;
    Ok(Json(json!({ "settlements": settlements, "profiles": profiles, "amazon_plugin": plugin })))
}

async fn preview(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ImportIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(plan_json(&build(&st, &ctx, &req).await?)))
}

async fn import(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ImportIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    // One import at a time per company: two tabs sending the same report must not both book it.
    let lease = crate::try_lock(&st.db, &format!("marketplace-import:{}", ctx.id))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "Another settlement is being imported; try again in a moment"))?;
    let done = import_locked(&st, &ctx, req).await;
    lease.release().await;
    done.map(Json)
}

async fn import_locked(st: &AppState, ctx: &CompanyCtx, req: ImportIn) -> AppResult<Value> {
    let mut b = build(st, ctx, &req).await?;
    let lines = crate::bank::payout_lines(st, ctx).await?;
    // The same report again changes nothing; one interrupted halfway continues where it stopped.
    let (id, mut data, resume) = match b.duplicate.take() {
        Some(s) if s.status == "booked" => {
            return Ok(json!({ "duplicate": true, "settlement": settlement_json(&s, &lines) }));
        }
        Some(s) => (s.id, s.data, true),
        None => (Uuid::now_v7(), b.data.clone(), false),
    };
    if !resume {
        if !b.overlaps.is_empty() && !req.overlap_ok {
            return Err(AppError::conflict(
                "overlap",
                "This report's period overlaps a settlement already imported for this marketplace",
            ));
        }
        if !b.refunds_to_date.is_empty() && req.before_registration.is_none() {
            return Err(AppError::field("before_registration", "required"));
        }
        if let Some((e, false)) = &b.fee_document {
            return Err(fee_recorded(e));
        }
        if let Some(w) = b.warnings.iter().find(|w| w.starts_with("period_locked:")) {
            let day = w.trim_start_matches("period_locked:");
            return Err(AppError::conflict(
                "period_locked",
                format!("{day} is in a closed period (a filed VAT return or closed books)"),
            ));
        }
    }
    let mut profile = b.settings.profiles.get(&req.marketplace).cloned().unwrap_or_default();
    let customer = if data.steps.iter().any(|s| matches!(s.kind.as_str(), "invoice" | "credit_note")) {
        Some(customer_for(st, ctx, &req.marketplace, &mut profile).await?)
    } else {
        profile.customer_id
    };
    profile.supplier_name = Some(data.supplier_name.clone());
    profile.supplier_trn = data.supplier_trn.clone();
    profile.orders_invoiced = req.orders_invoiced;
    if req.mapping.is_some() {
        profile.mapping = req.mapping.clone();
    }
    b.settings.profiles.insert(req.marketplace.clone(), profile);
    // Saved before the settlement: its fingerprint is salted with the salt kept here.
    save_settings(st, ctx, &b.settings).await?;
    if !resume {
        let mut tx = ctx.begin(&st.db).await?;
        let inserted = sqlx::query(
            "INSERT INTO marketplace_settlements (id, company_id, fingerprint, status, data) \
             VALUES ($1, $2, $3, 'importing', $4) ON CONFLICT (company_id, fingerprint) DO NOTHING",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(&b.fingerprint)
        .bind(seal_doc(&ctx.dek, "marketplace_settlements", id, &data))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if inserted == 0 {
            return Err(AppError::conflict("busy", "This report is being imported right now; reload in a moment"));
        }
    }
    if resume {
        data.allow_duplicate |= req.allow_duplicate;
        // A pre-link import that stopped before booking its credit still needs the original fee.
        for x in data
            .steps
            .iter_mut()
            .filter(|x| x.kind == "expense_credit" && x.id.is_none() && x.original.is_none() && x.vat > Decimal::ZERO)
        {
            let matched = b
                .data
                .steps
                .iter()
                .find(|s| s.kind == x.kind && s.amount == x.amount && s.vat == x.vat)
                .ok_or_else(|| AppError::field("fee_expense_id", "invalid"))?;
            x.original = matched.original;
        }
    }
    finish(st, ctx, id, &mut data, customer, resume, b.credited).await?;
    let stored = StoredSettlement { id, status: "booked".into(), created_at: OffsetDateTime::now_utc(), data };
    Ok(json!({ "duplicate": false, "settlement": settlement_json(&stored, &lines) }))
}

/// Runs the steps not done yet and marks the settlement booked.
async fn finish(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    data: &mut Settlement,
    customer: Option<Uuid>,
    resume: bool,
    credited: FeeCredits,
) -> AppResult<()> {
    run(st, ctx, id, data, customer, resume, credited).await?;
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, ctx, id, data, "booked").await?;
    let documents = data.steps.iter().filter(|s| s.kind != "payment").count();
    let details = json!({ "settlement_id": id, "marketplace": data.marketplace, "documents": documents,
                          "payments": payments_booked(data) });
    ctx.audit_tx(&mut tx, "marketplace.settlement_imported", details).await?;
    tx.commit().await?;
    Ok(())
}

/// Imports cut off in the middle continue where they stopped, without waiting for the report to be sent again. One that
/// cannot go on (a period filed meanwhile, an original fee to choose) stays for the member, who sends it again.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let resumed = |id: Uuid| async move {
        let all = load_all(st, ctx).await?;
        let Some(s) = all.iter().find(|s| s.id == id && s.status == "importing") else { return Ok(false) };
        let original = s.data.steps.iter().find_map(|x| x.original);
        let credited = original.map(|o| FeeCredits::for_expense(&all, o)).unwrap_or_default();
        let customer = load_settings(st, ctx).await?.0.profiles.get(&s.data.marketplace).and_then(|p| p.customer_id);
        finish(st, ctx, id, &mut s.data.clone(), customer, true, credited).await.map(|()| true)
    };
    let mut done = 0;
    for s in load_all(st, ctx).await?.iter().filter(|s| s.status == "importing") {
        // Under the lease of an import, so never beside the one at work on it.
        match crate::with_lease(&st.db, &format!("marketplace-import:{}", ctx.id), resumed(s.id)).await? {
            Some(Ok(true)) => done += 1,
            Some(Err(e)) => tracing::warn!("marketplace settlement {} not finished: {e:?}", s.id),
            _ => {}
        }
    }
    Ok(json!({ "resumed": done }))
}

// ---------------------------------------------------------------------------
// Bank reconciliation
// ---------------------------------------------------------------------------

/// A payout to match with a bank line: its settlement's marketplace and period as the label.
pub struct PayoutRef {
    pub id: Uuid,
    pub label: String,
    pub marketplace: &'static str,
    pub reference: Option<String>,
    pub amount: Decimal,
    pub date: Date,
}

/// Every payout of a booked settlement (the bank leaves out those a line already matched).
pub async fn payouts(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<PayoutRef>> {
    let rows = sqlx::query("SELECT id, data FROM marketplace_settlements WHERE company_id = $1 AND status = 'booked'")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut out = Vec::new();
    for r in rows {
        let id: Uuid = r.get("id");
        let s: Settlement = open_doc(&ctx.dek, "marketplace_settlements", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        for p in &s.payouts {
            out.push(PayoutRef {
                id: p.id,
                label: format!("{} payout {} – {}", label(&s.marketplace), s.start, s.end),
                marketplace: label(&s.marketplace),
                reference: p.reference.clone().or(s.reference.clone()),
                amount: p.amount,
                date: v::parse_date(&p.date).unwrap_or(Date::MIN),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn row(date: &str, order: Option<&str>, kind: &str, amount: &str) -> Row {
        Row { date: date.into(), order: order.map(str::to_string), kind: kind.into(), amount: d(amount), emirate: None }
    }

    fn sums_of(rows: &[Row]) -> Sums {
        let dates = validate_rows(rows).unwrap();
        sums(rows, &dates, |d| part_start(None, &Default::default(), d))
    }

    #[test]
    fn customer_money_is_netted_per_order_and_month() {
        let rows = [
            // An order with a promotion inside it: one sale of 95.
            row("2027-01-03", Some("A1"), "sale", "100"),
            row("2027-01-03", Some("A1"), "sale", "-5"),
            // A refund of an order sold earlier: a refund of 52.50.
            row("2027-01-10", Some("B7"), "sale", "-52.50"),
            // An order sold and fully refunded in the same report: nothing.
            row("2027-01-12", Some("C3"), "sale", "21"),
            row("2027-01-14", Some("C3"), "sale", "-21"),
            // The next month: a sale of its own.
            row("2027-02-01", Some("D4"), "sale", "210"),
            row("2027-01-31", None, "fee", "-30"),
            row("2027-01-31", None, "fee_vat", "-1.50"),
            row("2027-01-31", None, "other", "-40"),
        ];
        let s = sums_of(&rows);
        assert_eq!(s.start.unwrap().to_string(), "2027-01-03");
        assert_eq!(s.end.unwrap().to_string(), "2027-02-01");
        let feb = &s.parts[&(time::macros::date!(2027 - 02 - 01), None)];
        let jan = &s.parts[&(time::macros::date!(2027 - 01 - 01), None)];
        assert_eq!(
            (jan.0.to_string(), jan.1.to_string(), jan.2, jan.3),
            ("2027-01-03".into(), "2027-01-14".into(), d("95.00"), d("52.50"))
        );
        assert_eq!((feb.2, feb.3), (d("210.00"), d("0.00")));
        assert_eq!((s.fees, s.fee_vat, s.other), (d("30.00"), d("1.50"), d("-40.00")));
        assert_eq!(s.by_order["A1"], d("95.00"));
        assert_eq!(s.by_order["C3"], d("0.00"));
    }

    /// Without order numbers a sale of 10,500 and refunds of 2,100 and 105 are not one sale of 8,295: each day's refund is
    /// asked about, also one on the day of the sale.
    #[test]
    fn refunds_without_an_order_are_no_part_of_a_sale() {
        let rows = [
            row("2026-04-04", None, "sale", "10500"),
            row("2026-04-04", None, "sale", "-105"),
            row("2026-04-10", None, "sale", "-2100"),
        ];
        let s = sums_of(&rows);
        let april = &s.parts[&(time::macros::date!(2026 - 04 - 01), None)];
        assert_eq!((april.2, april.3), (d("10500"), d("2205")));
        let refunded: Vec<_> = s.refunded.iter().map(|((_, order), x)| (order.as_str(), *x)).collect();
        assert_eq!(refunded, [("2026-04-04", d("105")), ("2026-04-10", d("2100"))]);
        assert!(s.by_order.is_empty());
    }

    /// Days a VAT group's representative reports are another return's, though the month and the company are the same.
    #[test]
    fn a_month_is_split_where_another_return_starts() {
        use time::macros::date;
        let group = crate::vat_group::Membership {
            days: Vec::new(),
            others: vec![(date!(2026 - 10 - 08), date!(2026 - 10 - 19)), (date!(2026 - 11 - 16), Date::MAX)],
        };
        let start = |d: Date| part_start(None, &group, d);
        for (day, part) in [
            (date!(2026 - 10 - 07), date!(2026 - 10 - 01)),
            (date!(2026 - 10 - 08), date!(2026 - 10 - 08)),
            (date!(2026 - 10 - 19), date!(2026 - 10 - 08)),
            (date!(2026 - 10 - 20), date!(2026 - 10 - 20)),
            (date!(2026 - 11 - 15), date!(2026 - 11 - 01)),
            (date!(2026 - 12 - 31), date!(2026 - 12 - 01)),
        ] {
            assert_eq!(start(day), part, "{day}");
        }
    }

    #[test]
    fn rows_are_validated() {
        assert!(validate_rows(&[]).is_err());
        assert!(validate_rows(&[row("2027-02-30", None, "sale", "1")]).is_err());
        assert!(validate_rows(&[row("2027-02-01", None, "payout", "1")]).is_err());
        assert!(validate_rows(&[row("2027-02-01", None, "sale", "1.00001")]).is_err());
        assert!(validate_rows(&[row("2027-02-01", Some("A"), "other", "-1.5")]).is_ok());
    }

    #[test]
    fn vat_inclusive_amounts_split_back_exactly() {
        for gross in ["105.00", "95.00", "1234.56", "0.21", "52.50", "99999.99"] {
            let g = d(gross);
            let line = summary_line("x".into(), g, true);
            let total = total_of(&line);
            assert!((total - g).abs() <= d("0.01"), "{gross} → {total}");
        }
        assert_eq!(net_of(d("105.00"), true), d("100.00"));
        assert_eq!(total_of(&summary_line("x".into(), d("95.00"), true)), d("95.00"));
        // Not registered: out of scope, the amount as it is.
        let line = summary_line("x".into(), d("95.00"), false);
        assert_eq!((line.unit_price, line.tax_category.as_str(), total_of(&line)), (d("95.00"), "O", d("95.00")));
        // Most amounts are reached exactly.
        let exact = (1..=2100).filter(|c| {
            let g = Decimal::new(*c, 2);
            total_of(&summary_line("x".into(), g, true)) == g
        });
        assert!(exact.count() >= 1990);
    }

    #[test]
    fn refunds_take_what_the_summaries_have_left() {
        let room = |net: &str, vat: &str| (d(net), d(vat));
        let took = |n: usize, net: &str, vat: &str| (n, d(net), d(vat));
        assert_eq!(creditable(&[], d("52.50"), true), took(0, "0", "0"));
        assert_eq!(creditable(&[room("900", "45")], d("52.50"), true), took(1, "50", "2.50"));
        // 100 net is left on the newest, so 315 needs the one before too; the third is not named.
        let rooms = [room("100", "5"), room("1000", "50"), room("1000", "50")];
        assert_eq!(creditable(&rooms, d("315"), true), took(2, "300", "15"));
        assert_eq!(creditable(&rooms[..1], d("315"), true), took(1, "100", "5"));
        // Two summaries of 0.30 carry 0.01 of VAT each, though 5% of 0.58 is 0.03: never more than either limit.
        assert_eq!(creditable(&[room("0.29", "0.01"), room("0.29", "0.01")], d("5"), true), took(2, "0.58", "0.02"));
        assert_eq!(creditable(&[room("80", "0")], d("95"), false), took(1, "80", "0"), "not registered: no VAT");
        // 52.61 (50.10 and 2.51) refunded as 26.30 and 26.31: the last note takes the VAT left, a fil above its 5%.
        assert_eq!(creditable(&[room("50.10", "2.51")], d("26.30"), true), took(1, "25.05", "1.25"));
        assert_eq!(creditable(&[room("25.05", "1.26")], d("26.31"), true), took(1, "25.05", "1.26"));
    }

    #[test]
    fn a_refund_is_split_where_its_summaries_differ() {
        let room = |emirate: &str, net: &str, vat: &str| Room {
            date: "2027-01-31".into(),
            id: Some(Uuid::now_v7()),
            left: (d(net), d(vat)),
            alike: (emirate.into(), true, true, false, false, None, false, None),
        };
        let mut rooms = [room("AUH", "100", "5"), room("DXB", "200", "10"), room("DXB", "200", "10")];
        let ids = rooms.each_ref().map(|r| r.id);
        let notes = refund_notes(&mut rooms, "2027-02-28", d("420"), true);
        let seen: Vec<_> = notes.iter().map(|n| (n.amount, n.original, n.references.len())).collect();
        assert_eq!(seen, [(d("105"), ids[0], 0), (d("315"), ids[1], 1)]);
        assert_eq!(rooms.map(|r| r.left.0), [d("0"), d("0"), d("100")]);
        assert!(refund_notes(&mut [room("DXB", "200", "10")], "2027-01-30", d("50"), true).is_empty(), "sold later");
    }

    #[test]
    fn a_settlement_keeps_its_payments() {
        let s = Settlement { marketplace: "noon".into(), reference: Some("W #1".into()), ..Default::default() };
        let ours = payment_reference(&s, Uuid::from_u128(0x1234));
        assert!(ensure_not_settled(METHOD, Some(&ours)).is_err(), "{ours}");
        for (method, reference) in [(METHOD, None), (METHOD, Some("Order #12345678")), ("30", Some(ours.as_str()))] {
            assert!(ensure_not_settled(method, reference).is_ok(), "{method} {reference:?}");
        }
    }

    #[test]
    fn a_fee_credit_paid_twice_counts_once() {
        let [fee, other, credit, second] = [1, 2, 3, 4].map(Uuid::from_u128);
        let shares = |steps: &[(Uuid, Uuid, &str)]| credit_shares(steps.iter().map(|x| (x.0, x.1, d(x.2))));
        assert_eq!(shares(&[(fee, credit, "200"), (fee, credit, "200")]), [(fee, credit, d("1"))]);
        // One credit note for two fees, and another one: 100 and 300 of 400.
        assert_eq!(
            shares(&[(fee, credit, "100"), (other, credit, "300"), (fee, second, "50")]),
            [(fee, credit, d("0.25")), (fee, second, d("1")), (other, credit, d("0.75"))]
        );
    }

    #[test]
    fn fingerprints_ignore_row_order_and_use_the_settlement_id() {
        let a = [row("2027-01-03", Some("A1"), "sale", "100"), row("2027-01-04", None, "fee", "-5")];
        let b = [a[1].clone(), a[0].clone()];
        assert_eq!(fingerprint("s", "noon", None, &a), fingerprint("s", "noon", None, &b));
        assert_ne!(fingerprint("s", "noon", None, &a), fingerprint("t", "noon", None, &a));
        assert_ne!(fingerprint("s", "noon", None, &a), fingerprint("s", "amazon", None, &a));
        assert_eq!(fingerprint("s", "amazon", Some("123 "), &a), fingerprint("s", "amazon", Some("123"), &b[..1]));
    }

    #[test]
    fn consecutive_periods_do_not_overlap() {
        assert!(!overlaps(("2027-01-01", "2027-01-15"), ("2027-01-15", "2027-01-29")));
        assert!(!overlaps(("2027-01-01", "2027-01-15"), ("2027-01-16", "2027-01-31")));
        assert!(overlaps(("2027-01-01", "2027-01-15"), ("2027-01-10", "2027-01-20")));
        assert!(overlaps(("2027-01-01", "2027-01-31"), ("2027-01-01", "2027-01-31")));
    }

    #[test]
    fn order_references_are_scoped_to_the_marketplace() {
        let i = InvoiceInput {
            notes: Some("Amazon.ae order 171-1234567-7654321 (id 171-1234567-7654321).".into()),
            purchase_order: Some("noon order NAEH4001".into()),
            buyer_reference: Some("Reference 171-0000000-0000000".into()),
            ..Default::default()
        };
        assert_eq!(order_links("amazon", &i), ["171-1234567-7654321".to_string()].into());
        assert_eq!(order_links("noon", &i), ["NAEH4001".to_string()].into());
        assert!(order_links("other", &i).is_empty());
    }
}
