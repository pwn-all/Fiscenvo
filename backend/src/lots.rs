//! Batches (lots with expiry dates), serial numbers and bins (docs/ITEMS.md "Batches, serials and bins"):
//! which units a document moves, first-expiry-first-out suggestions, availability and uniqueness checks,
//! expiry alerts, the trace of a batch or serial, and what a scanned code identifies (GS1 element strings).
//!
//! Lots are not a table of their own: like stock itself they are read from the documents. Each stock
//! movement, invoice line and transfer line names its units (`items::LotLine`); the valuation keeps units
//! per location, bin and lot (`Valuation::places`) and each batch's expiry date (`Valuation::lot_info`).
use std::collections::{BTreeMap, BTreeSet, HashSet};

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Date, Duration, Month};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::CompanyCtx;
use crate::error::{AppError, AppResult};
use crate::items::{self, EventKind, Item, LotInfo, LotLine, Valuation};
use crate::validate as v;
use crate::{AppState, inventory, invoices};

pub(crate) type Key = (Option<String>, Option<String>);

/// What each (bin, lot) at `location` can still give on `date`: the least it holds from the end of that day
/// on, so a back-dated document never takes units a later one already took.
pub fn availability(val: &Valuation, location: Uuid, date: Date) -> BTreeMap<Key, Decimal> {
    let mut bal: BTreeMap<Key, Decimal> = BTreeMap::new();
    let mut low: Option<BTreeMap<Key, Decimal>> = None;
    for a in val.history.iter().filter(|a| a.location_id == location) {
        if a.date > date && low.is_none() {
            low = Some(bal.clone());
        }
        for (bin, lot, q) in a.parts() {
            let k = (bin.map(str::to_string), lot.map(str::to_string));
            let b = bal.entry(k.clone()).or_default();
            *b += q;
            if let Some(low) = &mut low {
                let m = low.entry(k).or_insert(Decimal::ZERO);
                *m = (*m).min(*b);
            }
        }
    }
    low.unwrap_or(bal)
}

/// Units of each (bin, lot) at `location` at the end of `date`.
pub(crate) fn held_at(val: &Valuation, location: Uuid, date: Date) -> BTreeMap<Key, Decimal> {
    let mut out: BTreeMap<Key, Decimal> = BTreeMap::new();
    for a in val.history.iter().filter(|a| a.location_id == location && a.date <= date) {
        for (bin, lot, q) in a.parts() {
            *out.entry((bin.map(str::to_string), lot.map(str::to_string))).or_default() += q;
        }
    }
    out
}

/// Units of one lot the company holds (all locations and transit), at the end of every day from `date` on:
/// the most of them. A new serial may come in only while it is nowhere (`peak` ≤ 0).
pub fn peak(val: &Valuation, lot: &str, date: Date) -> Decimal {
    let (mut bal, mut top) = (Decimal::ZERO, None::<Decimal>);
    for a in val.history.iter().filter(|a| !matches!(a.kind, EventKind::Transfer | EventKind::Move)) {
        if a.date > date && top.is_none() {
            top = Some(bal);
        }
        bal += a.parts().iter().filter(|p| p.1 == Some(lot)).map(|p| p.2).sum::<Decimal>();
        if let Some(t) = &mut top {
            *t = (*t).max(bal);
        }
    }
    top.unwrap_or(bal)
}

/// The least each batch or serial number holds at a place at the end of any day, below nothing only.
fn shortfalls(val: &Valuation) -> BTreeMap<items::Place, Decimal> {
    let (mut held, mut low) = (BTreeMap::<items::Place, Decimal>::new(), BTreeMap::new());
    for (i, a) in val.history.iter().enumerate() {
        for (bin, lot, q) in a.parts() {
            let place = (a.location_id, bin.map(str::to_string), lot.map(str::to_string));
            *held.entry(place).or_default() += q;
        }
        if val.history.get(i + 1).is_some_and(|next| next.date == a.date) {
            continue;
        }
        for (place, q) in held.iter().filter(|(p, q)| p.2.is_some() && **q < Decimal::ZERO) {
            let least = low.entry(place.clone()).or_insert(*q);
            *least = (*least).min(*q);
        }
    }
    low
}

/// The first of `lots`, units of a movement of `day` that is taken back, which other documents need: without it (`will`;
/// `was`: with it) a place gave out more of a batch or serial than it had, or a serial that left is in stock twice.
pub(crate) fn missing(was: &Valuation, will: &Valuation, lots: &[LotLine], serial: bool, day: Date) -> Option<String> {
    let (before, after) = (shortfalls(was), shortfalls(will));
    let worse = |lot: &str| {
        after.iter().any(|(p, q)| p.2.as_deref() == Some(lot) && before.get(p).is_none_or(|b| q < b))
            || serial && peak(will, lot, day) > Decimal::ONE
    };
    lots.iter().filter_map(|l| l.lot.as_deref()).find(|lot| worse(lot)).map(str::to_string)
}

/// Units of each lot the company holds now, transit included.
pub fn totals(val: &Valuation) -> BTreeMap<String, Decimal> {
    let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
    for a in val.history.iter().filter(|a| !matches!(a.kind, EventKind::Transfer | EventKind::Move)) {
        for (_, lot, q) in a.parts() {
            if let Some(l) = lot {
                *out.entry(l.to_string()).or_default() += q;
            }
        }
    }
    out
}

fn expired(info: &BTreeMap<String, LotInfo>, lot: &str, date: Date) -> bool {
    info.get(lot).and_then(|i| i.expiry).is_some_and(|x| x < date)
}

/// Batches in first-expiry-first-out order: the earliest expiry first (none last), then the oldest receipt;
/// stock without a batch last of all. Expired batches are never suggested.
fn fefo_order(
    avail: &BTreeMap<Key, Decimal>,
    info: &BTreeMap<String, LotInfo>,
    date: Date,
    bin: Option<&str>,
) -> Vec<Key> {
    let mut keys: Vec<&Key> = avail
        .iter()
        .filter(|((b, l), a)| {
            **a > Decimal::ZERO
                && bin.is_none_or(|x| b.as_deref() == Some(x))
                && l.as_deref().is_none_or(|l| !expired(info, l, date))
        })
        .map(|(k, _)| k)
        .collect();
    keys.sort_by_key(|(b, l)| {
        let i = l.as_ref().and_then(|l| info.get(l));
        (
            l.is_none(),
            i.and_then(|i| i.expiry).is_none(),
            i.and_then(|i| i.expiry),
            i.map(|i| i.received),
            l.clone(),
            b.clone(),
        )
    });
    keys.into_iter().cloned().collect()
}

/// A field error of one lot line (`Some(i)`) or of the line's lots as a whole.
pub type LotError = (Option<usize>, &'static str, &'static str);

/// Resolves the units an outbound line takes into places (bin, lot), taking them from `avail`. Named batches
/// and serials must be there (`short`, `not_in_stock`); the rest of a batch line is taken first expiry first
/// out; what no stock covers stays without a batch (stock may go negative, as for untracked items). Serial
/// items name every unit. `lenient` (a sale that already happened offline) keeps what it can and leaves the
/// rest unassigned instead of refusing.
pub fn allocate(
    avail: &mut BTreeMap<Key, Decimal>,
    info: &BTreeMap<String, LotInfo>,
    tracking: &str,
    date: Date,
    quantity: Decimal,
    wanted: &[LotLine],
    lenient: bool,
) -> Result<Vec<LotLine>, LotError> {
    let serial = tracking == "serial";
    // Untracked items name bins only; what they leave unnamed is picked from the bins that hold it.
    if let Some(i) = wanted.iter().position(|w| w.lot.is_some()).filter(|_| tracking == "none") {
        return Err((Some(i), "lot", "invalid"));
    }
    let mut out: Vec<LotLine> = Vec::new();
    let mut open: Vec<(Option<String>, Decimal)> = Vec::new();
    let mut rest = quantity;
    for (i, w) in wanted.iter().enumerate() {
        rest -= w.quantity;
        let Some(lot) = &w.lot else {
            match serial {
                true if !lenient => return Err((Some(i), "lot", "required")),
                true => {}
                false => open.push((w.bin.clone(), w.quantity)),
            }
            continue;
        };
        if serial && w.quantity != Decimal::ONE {
            return Err((Some(i), "quantity", "invalid"));
        }
        let mut need = w.quantity;
        for ((bin, l), a) in avail.iter_mut() {
            if need.is_zero() {
                break;
            }
            if l.as_deref() != Some(lot.as_str())
                || *a <= Decimal::ZERO
                || w.bin.as_ref().is_some_and(|x| Some(x) != bin.as_ref())
            {
                continue;
            }
            let take = need.min(*a);
            *a -= take;
            need -= take;
            out.push(LotLine { lot: Some(lot.clone()), bin: bin.clone(), quantity: take, expiry: None });
        }
        if !need.is_zero() {
            match (lenient, serial) {
                (false, true) => return Err((Some(i), "lot", "not_in_stock")),
                (false, false) => return Err((Some(i), "lot", "short")),
                (true, true) => {}
                (true, false) => open.push((w.bin.clone(), need)),
            }
        }
    }
    if rest < Decimal::ZERO {
        return Err((None, "", "mismatch"));
    }
    if serial {
        return match rest.is_zero() || lenient {
            true => Ok(out),
            false => Err((None, "", "required")),
        };
    }
    open.push((None, rest));
    for (bin, mut need) in open {
        for k in fefo_order(avail, info, date, bin.as_deref()) {
            if need.is_zero() {
                break;
            }
            let a = avail.get_mut(&k).expect("listed");
            let take = need.min(*a);
            *a -= take;
            need -= take;
            out.push(LotLine { lot: k.1, bin: k.0, quantity: take, expiry: None });
        }
        if !need.is_zero() && bin.is_some() {
            out.push(LotLine { lot: None, bin, quantity: need, expiry: None }); // the rest of a named bin
        }
    }
    // One line per place; units with neither a lot nor a bin need no line.
    let mut merged: Vec<LotLine> = Vec::new();
    for l in out.into_iter().filter(|l| l.lot.is_some() || l.bin.is_some()) {
        match merged.iter_mut().find(|m| m.lot == l.lot && m.bin == l.bin) {
            Some(m) => m.quantity += l.quantity,
            None => merged.push(l),
        }
    }
    Ok(merged)
}

/// The units an inbound line brings: a batch line names its batches (with the expiry already known for a
/// batch, if any), a serial line one serial per unit that the company does not hold already; untracked
/// lines name bins only. `partial` (goods coming back on a credit note) lets units come back without a batch
/// or serial: sold before tracking, or offline without one. `earlier`: what the document's earlier lines of
/// the item bring (a serial comes in once, a batch with one expiry date), and, below zero, what its lines take.
pub fn check_in(
    val: Option<&Valuation>,
    tracking: &str,
    date: Date,
    quantity: Decimal,
    lots: &[LotLine],
    partial: bool,
    earlier: &[LotLine],
) -> Result<(), LotError> {
    let sum: Decimal = lots.iter().map(|l| l.quantity).sum();
    if sum > quantity {
        return Err((None, "", "mismatch"));
    }
    if tracking == "none" {
        return match lots.iter().position(|l| l.lot.is_some()) {
            Some(i) => Err((Some(i), "lot", "invalid")),
            None => Ok(()),
        };
    }
    if lots.is_empty() && !partial {
        return Err((None, "", "required"));
    }
    if let Some(i) = lots.iter().position(|l| l.lot.is_none()).filter(|_| !partial) {
        return Err((Some(i), "lot", "required"));
    }
    if sum < quantity && !partial {
        return Err((None, "", "mismatch"));
    }
    let info = val.map(|v| &v.lot_info);
    let expiry = |l: &LotLine| l.expiry.as_deref().and_then(v::parse_date);
    for (i, l) in lots.iter().enumerate() {
        let Some(lot) = l.lot.as_deref() else { continue };
        let before = || earlier.iter().chain(&lots[..i]).filter(|x| x.lot == l.lot);
        let known = info.and_then(|m| m.get(lot)).and_then(|x| x.expiry).or_else(|| before().find_map(expiry));
        if let (Some(k), Some(given)) = (known, expiry(l))
            && k != given
        {
            return Err((Some(i), "expiry", "invalid")); // one batch, one expiry date
        }
        if tracking == "serial" {
            if l.quantity != Decimal::ONE {
                return Err((Some(i), "quantity", "invalid"));
            }
            let held = val.map_or(Decimal::ZERO, |v| peak(v, lot, date).max(Decimal::ZERO));
            if held + before().map(|x| x.quantity).sum::<Decimal>() > Decimal::ZERO {
                return Err((Some(i), "lot", "duplicate"));
            }
        }
    }
    Ok(())
}

/// One stock line of a document: its item, signed quantity (+ in, − out) and the lots it names, resolved
/// in place. `field` prefixes errors (`lines.0.lots`).
pub struct Want<'a> {
    pub item_id: Uuid,
    pub quantity: Decimal,
    pub lots: &'a mut Vec<LotLine>,
    pub field: String,
}

/// The company's lot lock, held until `conn`'s transaction ends: documents naming batches or serials are
/// checked one at a time, each seeing those committed before, so two tills never sell one serial.
pub async fn lock(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("stock_lots:{}", ctx.id))
        .execute(conn)
        .await?;
    Ok(())
}

/// Checks and resolves the lots of a document's stock lines at `location` on `date`, on the caller's
/// transaction (which holds the lot lock when a line has batch or serial tracking): bins must be the
/// location's, outbound lines get their batches, serials and bins (`allocate`), inbound ones are checked
/// (`check_in`). Lines of untracked or unknown items keep no lots. `lenient`: an offline sale keeps the lots it
/// can, a return may bring units back without a batch or serial.
pub async fn resolve(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    location: Uuid,
    date: Date,
    wants: Vec<Want<'_>>,
    lenient: bool,
) -> AppResult<()> {
    resolve_with(st, ctx, conn, location, date, wants, lenient, None).await
}

/// `resolve` for units that come or go `instead` of those of a movement taken back in the same transaction.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_with(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    location: Uuid,
    date: Date,
    mut wants: Vec<Want<'_>>,
    lenient: bool,
    instead: Option<&items::StoredMovement>,
) -> AppResult<()> {
    let catalogue = items::load_items(st, ctx).await?;
    let find = |id: Uuid| catalogue.iter().find(|i| i.id == id && i.data.track_stock);
    for w in wants.iter_mut().filter(|w| find(w.item_id).is_none()) {
        w.lots.clear();
    }
    wants.retain(|w| find(w.item_id).is_some());
    let tracked = |w: &Want| find(w.item_id).is_some_and(|i| i.data.tracking != "none");
    let bins = inventory::load_locations(st, ctx)
        .await?
        .into_iter()
        .find(|l| l.id == location)
        .map(|l| l.data.bins)
        .unwrap_or_default();
    if bins.is_empty() && wants.iter().all(|w| w.lots.is_empty() && !tracked(w)) {
        return Ok(());
    }
    let mut bad = crate::validate::Errors::default();
    for w in &wants {
        for (i, l) in w.lots.iter().enumerate() {
            if l.bin.as_ref().is_some_and(|b| !bins.contains(b)) {
                bad.add(format!("{}.{i}.bin", w.field), "invalid");
            }
        }
    }
    bad.finish()?;
    let mut e = crate::validate::Errors::default();
    if wants.iter().any(tracked) {
        lock(conn, ctx).await?;
    }
    let involved: Vec<Item> = catalogue.iter().filter(|i| wants.iter().any(|w| w.item_id == i.id)).cloned().collect();
    let edits = instead.map_or(&[][..], std::slice::from_ref);
    let vals = items::valuations_with(st, ctx, &involved, None, edits).await?;
    let mut avail: BTreeMap<Uuid, BTreeMap<Key, Decimal>> = BTreeMap::new();
    // What earlier inbound lines bring, per item: each line is checked against the stock before the document, less what
    // the document itself takes (a count that finds a serial in another bin).
    let mut incoming: BTreeMap<Uuid, Vec<LotLine>> = BTreeMap::new();
    for w in wants.iter().filter(|w| w.quantity < Decimal::ZERO) {
        let taken = w.lots.iter().map(|l| LotLine { quantity: -l.quantity, ..l.clone() });
        incoming.entry(w.item_id).or_default().extend(taken);
    }
    for w in wants {
        let item = find(w.item_id).expect("kept");
        let val = vals.get(&w.item_id);
        let tracking = item.data.tracking.as_str();
        let result = if w.quantity < Decimal::ZERO {
            let a = avail
                .entry(w.item_id)
                .or_insert_with(|| val.map(|v| availability(v, location, date)).unwrap_or_default());
            let info = val.map(|v| v.lot_info.clone()).unwrap_or_default();
            allocate(a, &info, tracking, date, -w.quantity, w.lots, lenient).map(|l| *w.lots = l)
        } else {
            w.lots.iter_mut().for_each(|l| {
                if tracking == "none" {
                    l.expiry = None;
                }
            });
            let earlier = incoming.entry(w.item_id).or_default();
            let checked = check_in(val, tracking, date, w.quantity, w.lots, lenient, earlier);
            earlier.extend(w.lots.iter().cloned());
            checked
        };
        if let Err((i, field, code)) = result {
            let name = match i {
                Some(i) => format!("{}.{i}.{field}", w.field),
                None => w.field.clone(),
            };
            e.add(name, code);
        }
    }
    e.finish()
}

/// Kits an invoice sold that are still available to return, in invoice and delivery order.
struct SoldKit {
    invoice: Uuid,
    item: Uuid,
    line: Option<invoices::OrderLine>,
    units: Decimal,
    components: Vec<items::Component>,
}

impl SoldKit {
    fn of(s: &invoices::Stored) -> impl Iterator<Item = Self> + '_ {
        let kits = |l: &&invoices::Line| !l.components.is_empty() || !l.kit_deliveries.is_empty();
        s.doc.input.lines.iter().filter(kits).filter_map(|l| Some((l, l.item_id?))).flat_map(move |(l, item)| {
            l.kit_units().map(move |(units, components)| Self {
                invoice: s.id,
                item,
                line: l.order_line,
                units,
                components: components.to_vec(),
            })
        })
    }
}

/// `left` kits off what the invoices `from` sold, the first of them first. Returns how many they lack.
fn take_kits(
    sold: &mut [SoldKit],
    from: &[Uuid],
    item: Uuid,
    line: Option<invoices::OrderLine>,
    mut left: Decimal,
    composition: Option<&[items::Component]>,
    parts: &mut Vec<invoices::KitDelivery>,
) -> Decimal {
    for invoice in from {
        for k in sold.iter_mut().filter(|k| {
            k.invoice == *invoice
                && k.item == item
                && (line.is_none() || line == k.line)
                && composition.is_none_or(|c| c == k.components)
                && !k.units.is_zero()
        }) {
            let take = left.min(k.units);
            if composition.is_none() {
                invoices::KitDelivery::add(parts, take, &k.components);
            }
            k.units -= take;
            left -= take;
            if left.is_zero() {
                return left;
            }
        }
    }
    left
}

/// What the invoices `ids` of a credit note sold as kits, less what earlier goods returns took back. Previously returned
/// compositions stay frozen, even when a later credit is backdated. Price adjustments do not take any units.
async fn kits_left(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<Vec<SoldKit>> {
    let mut sold = Vec::new();
    for id in ids {
        sold.extend(SoldKit::of(&invoices::load_in(conn, ctx, *id).await?));
    }
    if sold.is_empty() {
        return Ok(sold);
    }
    let mut docs = invoices::load_kinds(&mut *conn, ctx, false).await?;
    docs.retain(|s| s.issued());
    let sent = invoices::dispatches(&docs);
    let from = |n: &invoices::Stored| -> Vec<Uuid> {
        invoices::credits::references(n).into_iter().map(|id| sent.get(&id).copied().unwrap_or(id)).collect()
    };
    let mut notes: Vec<_> = docs
        .iter()
        .filter(|n| n.kind == "credit_note" && crate::excise::moves_goods(n))
        .map(|n| (n.doc.issued_at.clone(), n.id, from(n), &n.doc.input.lines))
        .collect();
    notes.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    // Which of its invoices an earlier note took a kit from can depend on others that note, or one before it, names.
    let mut known = ids.to_vec();
    loop {
        let more: BTreeSet<Uuid> = notes
            .iter()
            .filter(|n| n.2.iter().any(|id| known.contains(id)))
            .flat_map(|n| &n.2)
            .filter(|id| !known.contains(id))
            .copied()
            .collect();
        if more.is_empty() {
            break;
        }
        known.extend(more);
    }
    for s in docs.iter().filter(|s| known[ids.len()..].contains(&s.id)) {
        sold.extend(SoldKit::of(s));
    }
    for (_, _, from, lines) in &notes {
        for l in lines.iter() {
            let Some(item) = l.item_id else { continue };
            for (units, components) in l.kit_units() {
                take_kits(&mut sold, from, item, l.order_line, units, Some(components), &mut Vec::new());
            }
        }
    }
    Ok(sold)
}

/// The day an invoice or credit note moves stock, as issuing it would; `None` when it moves none: a catalogue line
/// alone dispatches nothing, and delivered goods it bills left with their delivery note.
pub(crate) fn movement_day(s: &invoices::Stored, catalogue: &[Item]) -> Option<Date> {
    let moves = crate::excise::moves_goods(s)
        && s.doc.input.lines.iter().any(|l| {
            !(s.kind == "invoice" && l.order_line.is_some())
                && catalogue.iter().any(|i| Some(i.id) == l.item_id && (i.data.track_stock || i.data.is_kit()))
        });
    v::parse_date(invoices::stock_day(s)).filter(|_| moves)
}

/// Units per item and batch or serial number that `s` moves, or would; the bin within the location does not matter here.
fn goods(s: &invoices::Stored, catalogue: &[Item]) -> BTreeMap<(Uuid, Option<String>), Decimal> {
    let kept = |i: &Item| i.data.track_stock || i.data.is_kit() || i.data.excise.is_some();
    let mut out = BTreeMap::new();
    for l in s.doc.input.lines.iter().filter(|l| !(s.kind == "invoice" && l.order_line.is_some())) {
        let Some(item) = l.item_id.filter(|id| catalogue.iter().any(|i| i.id == *id && kept(i))) else { continue };
        let named = l.lots.iter().filter(|x| x.lot.is_some());
        let rest = l.quantity - named.clone().map(|x| x.quantity).sum::<Decimal>();
        for (lot, quantity) in named.map(|x| (x.lot.clone(), x.quantity)).chain([(None, rest)]) {
            *out.entry((item, lot)).or_default() += quantity;
        }
    }
    out.retain(|_, q: &mut Decimal| !q.is_zero());
    out
}

/// "Credit and re-issue" with the same goods is a correction on paper: for the copy `s` of a re-issued invoice, being
/// issued, that bills the items, units, batches and serial numbers its credit note takes back, at the same location, that
/// credit note and the invoice whose dispatch stands. `None`: other goods, which come back and leave again. The copy then
/// names the goods as they went out ([`take_over`]).
pub(crate) async fn on_paper(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    s: &mut invoices::Stored,
) -> AppResult<Option<(invoices::Stored, Uuid)>> {
    let Some(old) = s.doc.replaces.filter(|_| s.kind == "invoice" && s.doc.input.debit_note.is_none()) else {
        return Ok(None);
    };
    let docs = invoices::load_kinds(&mut *conn, ctx, false).await?;
    if !docs.iter().any(|d| d.id == old && d.doc.reissued_as == Some(s.id)) {
        return Ok(None);
    }
    let sent = invoices::dispatches(&docs).remove(&old).unwrap_or(old);
    // The last one credited all that was left of the invoice (`einvoices::reissue`).
    let note = docs
        .into_iter()
        .filter(|n| n.issued() && n.kind == "credit_note" && invoices::credits::references(n) == [old])
        .max_by_key(crate::orders::issued_in_order);
    let catalogue = items::load_items(st, ctx).await?;
    let Some(note) = note.filter(|n| same_goods(n, s, &catalogue)) else { return Ok(None) };
    take_over(s, &note, &catalogue);
    Ok(Some((note, sent)))
}

/// A batch or serial number the copy names is one the credit note took back; units it names none for are any of the others.
fn same_goods(note: &invoices::Stored, copy: &invoices::Stored, catalogue: &[Item]) -> bool {
    let (back, again) = (goods(note, catalogue), goods(copy, catalogue));
    let units = |of: &BTreeMap<(Uuid, Option<String>), Decimal>| {
        let mut out = BTreeMap::<Uuid, Decimal>::new();
        of.iter().for_each(|((item, _), q)| *out.entry(*item).or_default() += q);
        out
    };
    crate::excise::moves_goods(note)
        && !back.is_empty()
        && note.doc.input.location_id == copy.doc.input.location_id
        && units(&back) == units(&again)
        && again.iter().all(|(k, q)| k.1.is_none() || back.get(k).is_some_and(|had| q <= had))
}

/// Lines of the copy `s` without a batch or serial number get those its credit note took back, and a kit the components it
/// was sold with, whatever its recipe is now.
fn take_over(s: &mut invoices::Stored, note: &invoices::Stored, catalogue: &[Item]) {
    let mut left = goods(note, catalogue);
    let mut kits: Vec<SoldKit> = SoldKit::of(note).collect();
    for l in &s.doc.input.lines {
        for x in l.lots.iter().filter(|x| x.lot.is_some()) {
            let Some(q) = l.item_id.and_then(|item| left.get_mut(&(item, x.lot.clone()))) else { continue };
            *q -= x.quantity;
        }
    }
    for l in s.doc.input.lines.iter_mut() {
        let Some(item) = l.item_id else { continue };
        if kits.iter().any(|k| k.item == item) {
            let mut parts = Vec::new();
            take_kits(&mut kits, &[note.id], item, None, l.quantity, None, &mut parts);
            l.freeze_kits(parts);
        } else if l.lots.is_empty() {
            let mut open = l.quantity;
            for ((_, lot), q) in left.iter_mut().filter(|((i, lot), _)| *i == item && lot.is_some()) {
                let quantity = open.min(*q);
                if quantity > Decimal::ZERO {
                    l.lots.push(LotLine { lot: lot.clone(), bin: None, quantity, expiry: None });
                    (open, *q) = (open - quantity, *q - quantity);
                }
            }
        }
    }
}

/// The serial numbers the invoices `ids` sent and no credit note took back yet, by item, of `items`; an item one of them sold
/// without its numbers is left out.
async fn serials_left(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    ids: &[Uuid],
    items: &BTreeSet<Uuid>,
) -> AppResult<BTreeMap<Uuid, BTreeSet<String>>> {
    let mut docs = invoices::load_kinds(conn, ctx, false).await?;
    docs.retain(|d| d.issued());
    let sent = invoices::dispatches(&docs);
    let mut left = BTreeMap::<Uuid, BTreeSet<String>>::new();
    let mut unnamed = BTreeSet::new();
    for (d, l) in docs.iter().flat_map(|d| d.doc.input.lines.iter().map(move |l| (d, l))) {
        let Some(item) = l.item_id.filter(|i| items.contains(i) && ids.contains(&d.id)) else { continue };
        let named = l.lots.iter().filter_map(|x| x.lot.clone());
        if Decimal::from(named.clone().count()) < l.quantity {
            unnamed.insert(item);
        }
        left.entry(item).or_default().extend(named);
    }
    let of = |n: &invoices::Stored| {
        invoices::credits::references(n).iter().any(|id| ids.contains(sent.get(id).unwrap_or(id)))
    };
    for n in docs.iter().filter(|n| n.kind == "credit_note" && crate::excise::moves_goods(n) && of(n)) {
        for l in &n.doc.input.lines {
            let Some(out) = l.item_id.and_then(|item| left.get_mut(&item)) else { continue };
            l.lots.iter().filter_map(|x| x.lot.as_ref()).for_each(|lot| _ = out.remove(lot));
        }
    }
    left.retain(|item, _| !unnamed.contains(item));
    Ok(left)
}

/// The lots of an invoice or credit note being issued (`invoices::issue_in_series`): a sale takes its units
/// from the document's location (first expiry first out where none are named), a credit note that takes
/// goods back names what comes back; a kit line freezes its components (a credit note takes those of the
/// invoices it corrects, the first it names first).
pub async fn resolve_invoice(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    s: &mut invoices::Stored,
) -> AppResult<()> {
    if !crate::excise::moves_goods(s) {
        return Ok(());
    }
    let catalogue = items::load_items(st, ctx).await?;
    let mut originals = Vec::new();
    for id in if s.kind == "credit_note" { invoices::credits::references(s) } else { Vec::new() } {
        // Billed again on a copy: they left with the invoice that sent them.
        let sale = invoices::load_in(&mut *conn, ctx, id).await?;
        let id = invoices::dispatches(std::slice::from_ref(&sale)).remove(&id).unwrap_or(id);
        if !originals.contains(&id) {
            originals.push(id);
        }
    }
    // A serial number comes back from whom it was sold to. One brought in while the network was away stays as scanned.
    let serial = |id: &Uuid| catalogue.iter().any(|i| i.id == *id && i.data.tracking == "serial");
    let numbered = |l: &&invoices::Line| l.lots.iter().any(|x| x.lot.is_some());
    let named: BTreeSet<Uuid> =
        s.doc.input.lines.iter().filter(numbered).filter_map(|l| l.item_id).filter(serial).collect();
    if !named.is_empty() && !originals.is_empty() && !s.doc.offline {
        let left = serials_left(conn, ctx, &originals, &named).await?;
        let mut e = v::Errors::default();
        for (i, l) in s.doc.input.lines.iter().enumerate() {
            let Some(out) = l.item_id.and_then(|item| left.get(&item)) else { continue };
            for (k, x) in l.lots.iter().enumerate() {
                if x.lot.as_ref().is_some_and(|number| !out.contains(number)) {
                    e.add(format!("lines.{i}.lots.{k}.lot"), "not_sold");
                }
            }
        }
        e.finish()?;
    }
    let mut sold = kits_left(conn, ctx, &originals).await?;
    // Delivered goods an invoice bills left with their delivery note, which froze their lots and components
    // (`orders::check_invoice`): the invoice moves nothing.
    let sale = s.kind == "invoice";
    for (i, l) in s.doc.input.lines.iter_mut().enumerate().filter(|(_, l)| !(sale && l.order_line.is_some())) {
        let Some(item) = l.item_id else { continue };
        if !originals.is_empty() {
            if !sold.iter().any(|k| k.item == item && originals.contains(&k.invoice)) {
                continue;
            }
            let mut parts = Vec::new();
            let left = take_kits(&mut sold, &originals, item, l.order_line, l.quantity, None, &mut parts);
            if !left.is_zero() {
                return Err(AppError::field(format!("lines.{i}.quantity"), "out_of_range"));
            }
            l.freeze_kits(parts);
        } else if let Some(kit) = catalogue.iter().find(|i| i.id == item && i.data.is_kit()) {
            // A copy of a re-issued invoice has those of the first sale already (`take_over`).
            if l.kit_units().all(|(_, components)| components.is_empty()) {
                l.components.clone_from(&kit.data.components);
            }
        } else {
            continue;
        }
        l.lots.clear();
    }
    let (Some(location), Some(date)) = (s.doc.input.location_id, v::parse_date(invoices::stock_day(s))) else {
        return Ok(());
    };
    let moved = movement_day(s, &catalogue);
    if let Some(day) = moved {
        items::ensure_after_locked(st, ctx, day).await?;
    }
    // Without a movement, the delivery date must neither close a period to invoicing nor create a release on restore.
    s.doc.input.stock_release_date = moved.filter(|_| sale).map(|day| day.to_string());
    let sign = if s.kind == "credit_note" { Decimal::ONE } else { -Decimal::ONE };
    // A sale made offline keeps what it can; goods coming back may have been sold without a batch or serial.
    let lenient = s.doc.offline || s.kind == "credit_note";
    let wants = s
        .doc
        .input
        .lines
        .iter_mut()
        .enumerate()
        .filter(|(_, l)| !(sale && l.order_line.is_some()))
        .filter_map(|(i, l)| {
            Some(Want {
                item_id: l.item_id?,
                quantity: sign * l.quantity,
                lots: &mut l.lots,
                field: format!("lines.{i}.lots"),
            })
        })
        .collect();
    resolve(st, ctx, conn, location, date, wants, lenient).await
}

// ---------------------------------------------------------------------------
// Scanning: GS1 element strings
// ---------------------------------------------------------------------------

/// What a GS1 barcode (DataMatrix, GS1-128, QR) carries: the GTIN (01), batch (10), expiry (17) and serial (21).
#[derive(Debug, Default, PartialEq)]
pub struct Gs1 {
    pub gtin: Option<String>,
    pub lot: Option<String>,
    pub expiry: Option<Date>,
    pub serial: Option<String>,
}

/// YYMMDD; day 00 is the month's last day (GS1 General Specifications 3.4.2–3.4.5).
fn gs1_date(s: &str) -> Option<Date> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u8>().ok();
    let (y, m, d) = (n(0..2)?, n(2..4)?, n(4..6)?);
    let month = Month::try_from(m).ok()?;
    let year = 2000 + i32::from(y);
    match d {
        0 => Some(Date::from_calendar_date(year, month, time::util::days_in_month(month, year)).ok()?),
        _ => Date::from_calendar_date(year, month, d).ok(),
    }
}

/// Parses `(01)…(17)…(10)…(21)…` or the raw element string a scanner sends (`]d2`/`]C1`/`]Q3` prefix,
/// variable fields ended by the GS character). `None` when the code is not a GS1 string with a GTIN.
pub fn parse_gs1(code: &str) -> Option<Gs1> {
    let code = code.trim();
    let mut fields: Vec<(String, String)> = Vec::new();
    if code.starts_with('(') {
        for part in code.split('(').skip(1) {
            let (ai, value) = part.split_once(')')?;
            fields.push((ai.to_string(), value.to_string()));
        }
    } else {
        let prefixed = ["]d2", "]C1", "]Q3"].iter().find_map(|p| code.strip_prefix(p));
        let raw = prefixed.unwrap_or(code);
        // `get` keeps a multi-byte character from splitting (a panic): such a code is simply not GS1.
        if prefixed.is_none()
            && !(raw.starts_with("01") && raw.as_bytes().get(2..16).is_some_and(|b| b.iter().all(u8::is_ascii_digit)))
        {
            return None;
        }
        let mut rest = raw.trim_start_matches('\u{1d}');
        while let Some((ai, body)) = rest.get(..2).zip(rest.get(2..)) {
            let fixed = match ai {
                "01" | "02" => Some(14),
                "11" | "13" | "15" | "17" => Some(6),
                "10" | "21" => None,
                _ => break,
            };
            let (value, next) = match fixed {
                Some(n) => (body.get(..n)?, body.get(n..)?),
                None => body.split_once('\u{1d}').unwrap_or((body, "")),
            };
            fields.push((ai.to_string(), value.to_string()));
            rest = next.trim_start_matches('\u{1d}');
        }
    }
    let mut out = Gs1::default();
    for (ai, value) in fields {
        let value = value.trim().to_string();
        match ai.as_str() {
            "01" if value.len() == 14 && value.bytes().all(|b| b.is_ascii_digit()) => out.gtin = Some(value),
            "10" if !value.is_empty() && value.len() <= 20 => out.lot = Some(value),
            "17" => out.expiry = gs1_date(&value),
            "21" if !value.is_empty() && value.len() <= 20 => out.serial = Some(value),
            _ => {}
        }
    }
    out.gtin.is_some().then_some(out)
}

/// Whether an item's barcode is this GTIN-14 (also written as EAN-13 or UPC-A without the leading zeros).
fn gtin_matches(barcode: &str, gtin: &str) -> bool {
    let b = barcode.trim_start_matches('0');
    !b.is_empty() && b == gtin.trim_start_matches('0')
}

/// What a scanned or typed code identifies: items with, where the code names one, the batch or serial
/// (a GS1 string with a GTIN and a batch or serial; an item's barcode or SKU; a batch or serial number of a
/// tracked item). `till`: only what the point of sale sells (active AED items).
pub async fn lookup(st: &AppState, ctx: &CompanyCtx, code: &str, till: bool) -> AppResult<Vec<Value>> {
    let code = code.trim();
    if code.is_empty() || code.chars().count() > 200 {
        return Err(AppError::field("code", "invalid"));
    }
    let catalogue: Vec<Item> = items::load_items(st, ctx)
        .await?
        .into_iter()
        .filter(|i| !i.data.archived && (!till || i.data.currency == "AED"))
        .collect();
    let row = |i: &Item, lot: Option<&str>, expiry: Option<Date>| {
        json!({ "item_id": i.id, "name": i.data.name, "sku": i.data.sku, "tracking": i.data.tracking,
                "lot": lot, "expiry": expiry.map(|d| d.to_string()) })
    };
    if let Some(g) = parse_gs1(code) {
        let gtin = g.gtin.as_deref().unwrap_or_default();
        let found: Vec<Value> = catalogue
            .iter()
            .filter(|i| i.data.barcode.as_deref().is_some_and(|b| gtin_matches(b, gtin)))
            .map(|i| {
                let lot = if i.data.tracking == "serial" { g.serial.as_deref() } else { g.lot.as_deref() };
                row(i, lot.filter(|_| i.data.tracking != "none"), g.expiry.filter(|_| i.data.tracking == "batch"))
            })
            .collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    let low = code.to_lowercase();
    let exact: Vec<Value> = catalogue
        .iter()
        .filter(|i| [&i.data.barcode, &i.data.sku].into_iter().flatten().any(|c| c.to_lowercase() == low))
        .map(|i| row(i, None, None))
        .collect();
    if !exact.is_empty() {
        return Ok(exact);
    }
    let tracked: Vec<Item> =
        catalogue.into_iter().filter(|i| i.data.track_stock && i.data.tracking != "none").collect();
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let vals = items::valuations(st, ctx, &tracked).await?;
    Ok(tracked
        .iter()
        .filter_map(|i| {
            let v = vals.get(&i.id)?;
            let (lot, info) = v.lot_info.iter().find(|(l, _)| l.to_lowercase() == low)?;
            Some(row(i, Some(lot), info.expiry))
        })
        .take(20)
        .collect())
}

// ---------------------------------------------------------------------------
// Reports: lots, traces, expiry
// ---------------------------------------------------------------------------

/// Batches expired or expiring within `days` of `today` with stock on hand: one row per place.
pub fn expiring_rows(
    catalogue: &[Item],
    vals: &std::collections::HashMap<Uuid, Valuation>,
    today: Date,
    days: i64,
    location: Option<Uuid>,
) -> Vec<Value> {
    let limit = today + Duration::days(days);
    let mut rows: Vec<(Date, String, Value)> = Vec::new();
    for i in catalogue.iter().filter(|i| i.data.tracking == "batch") {
        let Some(v) = vals.get(&i.id) else { continue };
        for ((loc, bin, lot), q) in &v.places {
            let Some(lot) = lot else { continue };
            let Some(expiry) = v.lot_info.get(lot).and_then(|x| x.expiry) else { continue };
            if *q <= Decimal::ZERO || expiry > limit || location.is_some_and(|l| l != *loc) {
                continue;
            }
            rows.push((
                expiry,
                i.data.name.to_lowercase(),
                json!({ "item_id": i.id, "name": i.data.name, "sku": i.data.sku, "unit_code": i.data.unit_code,
                        "lot": lot, "expiry": expiry.to_string(), "days_left": (expiry - today).whole_days(),
                        "location_id": loc, "bin": bin, "quantity": q, "value": round2(*q * v.average_at(*loc)) }),
            ));
        }
    }
    rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    rows.into_iter().map(|r| r.2).collect()
}

/// Items with a batch in stock that is expired or expires within the company's warning window (the
/// `batch_expiring` automation rule event).
pub async fn expiring_items(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    let catalogue: Vec<Item> =
        items::load_items(st, ctx).await?.into_iter().filter(|i| i.data.tracking == "batch").collect();
    if catalogue.is_empty() {
        return Ok(HashSet::new());
    }
    let days = inventory::settings(st, ctx).await?.warning_days();
    let vals = items::valuations(st, ctx, &catalogue).await?;
    let rows = expiring_rows(&catalogue, &vals, invoices::today(), days, None);
    Ok(rows.iter().filter_map(|r| r["item_id"].as_str().and_then(|s| s.parse().ok())).collect())
}

/// How many batches (item and batch) are expired or expire within the company's warning window and are
/// still in stock: the notification bell.
pub async fn expiring_count(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let catalogue: Vec<Item> =
        items::load_items(st, ctx).await?.into_iter().filter(|i| i.data.tracking == "batch").collect();
    if catalogue.is_empty() {
        return Ok(0);
    }
    let days = inventory::settings(st, ctx).await?.warning_days();
    let vals = items::valuations(st, ctx, &catalogue).await?;
    let rows = expiring_rows(&catalogue, &vals, invoices::today(), days, None);
    let distinct: HashSet<(String, String)> =
        rows.iter().map(|r| (r["item_id"].to_string(), r["lot"].as_str().unwrap_or_default().to_string())).collect();
    Ok(distinct.len())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExpiryQuery {
    days: Option<i64>,
    location: Option<Uuid>,
    format: Option<String>,
}

async fn get_expiry(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ExpiryQuery>) -> AppResult<Response> {
    let days = q.days.unwrap_or(inventory::settings(&st, &ctx).await?.warning_days()).clamp(0, 3650);
    let catalogue = items::load_items(&st, &ctx).await?;
    let vals = items::valuations(&st, &ctx, &catalogue).await?;
    let today = invoices::today();
    let rows = expiring_rows(&catalogue, &vals, today, days, q.location);
    let Some(format) = q.format else {
        return Ok(Json(json!({ "days": days, "today": today.to_string(), "rows": rows })).into_response());
    };
    let locations = inventory::load_locations(&st, &ctx).await?;
    let place = |r: &Value| {
        let name = locations
            .iter()
            .find(|l| r["location_id"].as_str() == Some(&l.id.to_string()))
            .map(inventory::Location::label);
        [name, r["bin"].as_str().map(str::to_string)].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            vec![
                text(&r["name"]),
                r["sku"].as_str().unwrap_or_default().into(),
                text(&r["lot"]),
                text(&r["expiry"]),
                text(&r["days_left"]),
                place(r),
                text(&r["quantity"]),
                text(&r["value"]),
            ]
        })
        .collect();
    let header = ["Item", "SKU", "Batch", "Expiry", "Days left", "Location", "Quantity", "Value (AED)"];
    ctx.audit(&st.db, "stock.expiry_exported", json!({ "format": format })).await;
    crate::io::table(
        &format,
        &format!("stock-expiry-{today}"),
        "Expiring stock",
        vec![format!("As at {today}"), format!("Expired or expiring within {days} days")],
        header.map(String::from).to_vec(),
        table,
    )
    .await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LotsQuery {
    item_id: Option<Uuid>,
    q: Option<String>,
    lot: Option<String>,
}

fn places_json(v: &Valuation, lot: &str) -> Vec<Value> {
    v.places
        .iter()
        .filter(|((_, _, l), q)| l.as_deref() == Some(lot) && !q.is_zero())
        .map(|((loc, bin, _), q)| json!({ "location_id": loc, "bin": bin, "quantity": q }))
        .collect()
}

/// Batches and serials of tracked items with where they are (`GET /stock/lots`).
async fn get_lots(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<LotsQuery>) -> AppResult<Json<Value>> {
    let catalogue: Vec<Item> = items::load_items(&st, &ctx)
        .await?
        .into_iter()
        .filter(|i| i.data.track_stock && q.item_id.is_none_or(|id| id == i.id))
        .collect();
    let vals = items::valuations(&st, &ctx, &catalogue).await?;
    let needle = q.q.as_deref().map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty());
    let mut out = Vec::new();
    for i in &catalogue {
        let Some(v) = vals.get(&i.id) else { continue };
        let totals = totals(v);
        let item_hit = needle.as_ref().is_none_or(|n| {
            i.data.name.to_lowercase().contains(n)
                || i.data.sku.as_deref().is_some_and(|s| s.to_lowercase().contains(n))
        });
        for (lot, info) in &v.lot_info {
            if !item_hit && !needle.as_ref().is_some_and(|n| lot.to_lowercase().contains(n)) {
                continue;
            }
            let places = places_json(v, lot);
            let here: Decimal =
                v.places.iter().filter(|((_, _, l), _)| l.as_deref() == Some(lot.as_str())).map(|(_, q)| *q).sum();
            let on_hand = totals.get(lot).copied().unwrap_or_default();
            out.push(json!({ "item_id": i.id, "name": i.data.name, "sku": i.data.sku, "unit_code": i.data.unit_code,
                             "tracking": i.data.tracking, "lot": lot, "expiry": info.expiry.map(|d| d.to_string()),
                             "received": info.received.to_string(), "on_hand": on_hand, "in_transit": on_hand - here,
                             "places": places }));
            if out.len() >= 1000 {
                break;
            }
        }
    }
    Ok(Json(json!({ "lots": out })))
}

/// Every movement of one batch or serial with the quantity of that lot in it, a row for each bin, and where it is now.
pub fn trace(item: &Item, v: &Valuation, lot: &str) -> Value {
    let movements: Vec<Value> = v
        .history
        .iter()
        .rev()
        .flat_map(|a| {
            let mut bins: Vec<(Option<&str>, Decimal)> = Vec::new();
            for (bin, _, quantity) in a.parts().into_iter().filter(|p| p.1 == Some(lot)) {
                match bins.iter_mut().find(|b| b.0 == bin) {
                    Some(b) => b.1 += quantity,
                    None => bins.push((bin, quantity)),
                }
            }
            bins.into_iter().map(move |(bin, quantity)| {
                json!({ "date": a.date.to_string(), "kind": a.kind, "quantity": quantity, "location_id": a.location_id,
                         "bin": bin, "source_id": a.source_id, "reference": a.reference })
            })
        })
        .collect();
    json!({ "item_id": item.id, "name": item.data.name, "sku": item.data.sku, "tracking": item.data.tracking, "lot": lot,
            "expiry": v.lot_info.get(lot).and_then(|i| i.expiry).map(|d| d.to_string()),
            "on_hand": totals(v).get(lot).copied().unwrap_or_default(), "places": places_json(v, lot), "movements": movements })
}

async fn get_trace(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<LotsQuery>) -> AppResult<Json<Value>> {
    let (Some(id), Some(lot)) = (q.item_id, q.lot.as_deref().map(str::trim).filter(|l| !l.is_empty())) else {
        return Err(AppError::field("lot", "required"));
    };
    let item = items::load_item(&st, &ctx, id).await?;
    let v = items::valuations(&st, &ctx, std::slice::from_ref(&item)).await?.remove(&id).unwrap_or_default();
    Ok(Json(trace(&item, &v, lot)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FefoQuery {
    item_id: Uuid,
    location_id: Option<Uuid>,
    quantity: Decimal,
    date: Option<String>,
}

/// The first-expiry-first-out suggestion for an outbound line (forms fill their lots with it).
async fn get_fefo(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<FefoQuery>) -> AppResult<Json<Value>> {
    let item = items::load_item(&st, &ctx, q.item_id).await?;
    let location = inventory::location_for(&st, &ctx, q.location_id).await?;
    let date = match q.date.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("date", "invalid_date"))?,
        None => invoices::today(),
    };
    if q.quantity <= Decimal::ZERO || q.quantity > Decimal::from(1_000_000_000) {
        return Err(AppError::field("quantity", "out_of_range"));
    }
    let v = items::valuations(&st, &ctx, std::slice::from_ref(&item)).await?.remove(&item.id).unwrap_or_default();
    let mut avail = availability(&v, location, date);
    let tracking = if item.data.tracking == "serial" { "batch" } else { item.data.tracking.as_str() };
    let lots = allocate(&mut avail, &v.lot_info, tracking, date, q.quantity, &[], false).unwrap_or_default();
    let taken: Decimal =
        lots.iter().filter(|l| l.lot.is_some() || item.data.tracking == "none").map(|l| l.quantity).sum();
    let lots: Vec<Value> = lots
        .into_iter()
        .filter(|l| l.lot.is_some() || item.data.tracking == "none")
        .map(|l| {
            let expiry = l.lot.as_ref().and_then(|x| v.lot_info.get(x)).and_then(|i| i.expiry).map(|d| d.to_string());
            json!({ "lot": l.lot, "bin": l.bin, "quantity": l.quantity, "expiry": expiry })
        })
        .collect();
    Ok(Json(json!({ "lots": lots, "unallocated": (q.quantity - taken).max(Decimal::ZERO) })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CodeQuery {
    pub code: String,
}

async fn get_lookup(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<CodeQuery>) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "matches": lookup(&st, &ctx, &q.code, false).await? })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/stock/lots", get(get_lots))
        .route("/api/companies/{cid}/stock/lots/trace", get(get_trace))
        .route("/api/companies/{cid}/stock/fefo", get(get_fefo))
        .route("/api/companies/{cid}/stock/lookup", get(get_lookup))
        .route("/api/companies/{cid}/stock/expiry", get(get_expiry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::{Event, value};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn day(n: u8) -> Date {
        Date::from_calendar_date(2027, Month::March, n).unwrap()
    }

    fn lot(code: &str, qty: &str, expiry: Option<&str>) -> LotLine {
        LotLine { lot: Some(code.into()), quantity: d(qty), expiry: expiry.map(str::to_string), ..Default::default() }
    }

    fn ev(n: u8, kind: EventKind, qty: &str, lots: Vec<LotLine>, location: Uuid) -> Event {
        Event {
            date: day(n),
            kind,
            quantity: d(qty),
            unit_cost: Some(d("10")),
            written_to: None,
            location,
            source_id: Uuid::now_v7(),
            reference: String::new(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            dims: Default::default(),
            lots,
        }
    }

    #[test]
    fn an_entry_is_missed_where_its_units_left_again() {
        let here = Uuid::now_v7();
        let came = |lots: &[&str]| {
            let lots: Vec<LotLine> = lots.iter().map(|l| lot(l, "1", None)).collect();
            ev(1, EventKind::Receipt, &lots.len().to_string(), lots, here)
        };
        let sold = ev(3, EventKind::Sale, "-1", vec![lot("A", "1", None)], here);
        let books = |events: Vec<Event>| value(events, Decimal::ZERO);
        let was = books(vec![came(&["A", "B"]), sold.clone()]);
        let lots = [lot("A", "1", None), lot("B", "1", None)];
        let without = |events: Vec<Event>| missing(&was, &books(events), &lots, true, day(1));
        assert_eq!(without(vec![sold.clone()]).as_deref(), Some("A"), "sold and never received");
        assert_eq!(without(vec![came(&["A"]), sold.clone()]), None, "B was still here");
        // Entered again after its sale: nothing is short today, but it was on the day of the sale.
        let mut late = came(&["A"]);
        late.date = day(5);
        assert_eq!(without(vec![late, sold]).as_deref(), Some("A"));
    }

    /// Ten lamps and an hour of work credited and billed again: another price or more hours are no other goods; nine lamps,
    /// another location or serial number are.
    #[test]
    fn a_copy_bills_the_same_goods_or_others() {
        let (lamp, work, shop) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let item = |id: Uuid, track_stock: bool| Item {
            id,
            data: items::ItemData { track_stock, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let catalogue = [item(lamp, true), item(work, false)];
        let doc = |kind: &str, lamps: serde_json::Value, hours: &str| {
            let line = |item: Uuid, quantity: &serde_json::Value| {
                serde_json::json!({ "description": "x", "item_type": "G", "quantity": quantity, "unit_code": "H87",
                    "unit_price": "1", "tax_category": "S", "item_id": item })
            };
            let mut lines = Vec::new();
            for part in lamps.as_array().unwrap() {
                let mut l = line(lamp, &part[0]);
                if part[1].is_string() {
                    l["lots"] = serde_json::json!([{ "lot": part[1], "quantity": part[0] }]);
                }
                lines.push(serde_json::from_value(l).unwrap());
            }
            lines.push(serde_json::from_value(line(work, &serde_json::json!(hours))).unwrap());
            let mut doc = invoices::InvoiceDoc { moves_goods: Some(true), ..Default::default() };
            (doc.input.kind, doc.input.lines, doc.input.location_id) = (kind.into(), lines, Some(shop));
            invoices::Stored {
                id: Uuid::now_v7(),
                kind: kind.into(),
                status: "issued".into(),
                number: None,
                doc,
                imported: None,
                created_at: time::OffsetDateTime::UNIX_EPOCH,
                updated_at: time::OffsetDateTime::UNIX_EPOCH,
            }
        };
        let note = doc("credit_note", serde_json::json!([["10", null]]), "1");
        let same = |copy: &invoices::Stored| same_goods(&note, copy, &catalogue);
        assert!(same(&doc("invoice", serde_json::json!([["4", null], ["6", null]]), "3")));
        assert!(!same(&doc("invoice", serde_json::json!([["9", null]]), "1")));
        assert!(!same(&doc("invoice", serde_json::json!([]), "1")));
        let mut elsewhere = doc("invoice", serde_json::json!([["10", null]]), "1");
        elsewhere.doc.input.location_id = Some(Uuid::now_v7());
        assert!(!same(&elsewhere));
        let serials = |a: &str, b: &str, kind: &str| doc(kind, serde_json::json!([["1", a], ["1", b]]), "1");
        let note = serials("S1", "S2", "credit_note");
        assert!(same_goods(&note, &serials("S2", "S1", "invoice"), &catalogue));
        assert!(!same_goods(&note, &serials("S1", "S3", "invoice"), &catalogue));
        // Typed anew without their numbers, on one line or beside one that names its own: the two that went out.
        for lamps in [serde_json::json!([["2", null]]), serde_json::json!([["1", null], ["1", "S2"]])] {
            let mut copy = doc("invoice", lamps, "1");
            assert!(same_goods(&note, &copy, &catalogue));
            take_over(&mut copy, &note, &catalogue);
            assert_eq!(goods(&copy, &catalogue), goods(&note, &catalogue));
        }
        assert!(!same_goods(&note, &doc("invoice", serde_json::json!([["3", null]]), "1"), &catalogue));
        let mut price = serials("S1", "S2", "credit_note");
        price.doc.moves_goods = Some(false);
        assert!(!same_goods(&price, &serials("S1", "S2", "invoice"), &catalogue), "nothing came back with it");
        let services = doc("credit_note", serde_json::json!([]), "1");
        assert!(!same_goods(&services, &doc("invoice", serde_json::json!([]), "1"), &catalogue), "no goods at all");
    }

    #[test]
    fn a_draft_moves_stock_on_its_release_day_only_when_a_line_does() {
        let (goods, plain) = (Uuid::now_v7(), Uuid::now_v7());
        let item = |id: Uuid, track_stock: bool| Item {
            id,
            data: items::ItemData { track_stock, ..Default::default() },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let catalogue = [item(goods, true), item(plain, false)];
        let day = |item: Uuid, delivered: bool| {
            let mut line = serde_json::json!({ "description": "x", "item_type": "G", "quantity": "10", "unit_code": "H87",
                "unit_price": "1", "tax_category": "S", "item_id": item });
            if delivered {
                line["order_line"] = serde_json::json!({ "id": Uuid::now_v7(), "line": 0 });
            }
            let mut doc = invoices::InvoiceDoc::default();
            doc.input.kind = "invoice".into();
            doc.input.issue_date = "2027-01-05".into();
            doc.input.stock_release_date = Some("2026-12-28".into());
            doc.input.lines = vec![serde_json::from_value(line).unwrap()];
            let s = invoices::Stored {
                id: Uuid::now_v7(),
                kind: "invoice".into(),
                status: "draft".into(),
                number: None,
                imported: None,
                doc,
                created_at: time::OffsetDateTime::now_utc(),
                updated_at: time::OffsetDateTime::now_utc(),
            };
            movement_day(&s, &catalogue).map(|d| d.to_string())
        };
        assert_eq!(day(goods, false).as_deref(), Some("2026-12-28"));
        assert_eq!(day(plain, false), None, "no stock is kept of it");
        assert_eq!(day(goods, true), None, "it left with its delivery note");
    }

    #[test]
    fn fefo_takes_the_earliest_expiry_and_never_an_expired_batch() {
        let shop = Uuid::now_v7();
        let v = value(
            vec![
                ev(1, EventKind::Receipt, "5", vec![lot("LATE", "5", Some("2027-12-31"))], shop),
                ev(2, EventKind::Receipt, "4", vec![lot("SOON", "4", Some("2027-04-30"))], shop),
                ev(2, EventKind::Receipt, "3", vec![lot("OLD", "3", Some("2027-03-01"))], shop),
                ev(3, EventKind::Receipt, "2", vec![lot("NOEXP", "2", None)], shop),
            ],
            Decimal::ZERO,
        );
        assert_eq!(v.lot_info["SOON"].expiry, Some(Date::from_calendar_date(2027, Month::April, 30).unwrap()));
        let mut avail = availability(&v, shop, day(10));
        let got = allocate(&mut avail, &v.lot_info, "batch", day(10), d("7"), &[], false).unwrap();
        let picked: Vec<(&str, Decimal)> = got.iter().map(|l| (l.lot.as_deref().unwrap(), l.quantity)).collect();
        assert_eq!(picked, vec![("SOON", d("4")), ("LATE", d("3"))], "OLD expired on 1 March: never suggested");
        // Asking for more than there is leaves the rest without a batch; a named batch must be there.
        let got = allocate(&mut avail, &v.lot_info, "batch", day(10), d("6"), &[], false).unwrap();
        let picked: Vec<(&str, Decimal)> = got.iter().map(|l| (l.lot.as_deref().unwrap(), l.quantity)).collect();
        assert_eq!(picked, vec![("LATE", d("2")), ("NOEXP", d("2"))], "the last 2 units stay without a batch");
        let err = allocate(
            &mut availability(&v, shop, day(10)),
            &v.lot_info,
            "batch",
            day(10),
            d("9"),
            &[lot("SOON", "9", None)],
            false,
        );
        assert_eq!(err, Err((Some(0), "lot", "short")));
        // A named expired batch can still leave (a write-off).
        let ok = allocate(
            &mut availability(&v, shop, day(10)),
            &v.lot_info,
            "batch",
            day(10),
            d("3"),
            &[lot("OLD", "3", None)],
            false,
        );
        assert_eq!(ok.unwrap()[0].lot.as_deref(), Some("OLD"));
    }

    #[test]
    fn a_trace_names_every_bin_a_batch_left() {
        let shop = Uuid::now_v7();
        let from = |bin: &str, qty: &str| LotLine { bin: Some(bin.into()), ..lot("B1", qty, None) };
        let both = || vec![from("A", "2"), from("B", "3")];
        let v = value(
            vec![ev(1, EventKind::Receipt, "5", both(), shop), ev(2, EventKind::Sale, "-5", both(), shop)],
            Decimal::ZERO,
        );
        let item = Item {
            id: Uuid::now_v7(),
            data: items::ItemData::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let traced = trace(&item, &v, "B1");
        let rows: Vec<_> =
            traced["movements"].as_array().unwrap().iter().map(|m| (m["bin"].clone(), m["quantity"].clone())).collect();
        let row = |bin: &str, qty: &str| (json!(bin), json!(d(qty)));
        assert_eq!(rows, [row("A", "-2"), row("B", "-3"), row("A", "2"), row("B", "3")]);
    }

    #[test]
    fn serials_are_unique_and_must_be_in_stock_to_leave() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let v = value(
            vec![
                ev(1, EventKind::Receipt, "2", vec![lot("SN1", "1", None), lot("SN2", "1", None)], a),
                ev(5, EventKind::Sale, "-1", vec![lot("SN2", "1", None)], a),
            ],
            Decimal::ZERO,
        );
        // In: a serial the company holds is a duplicate; one sold may come back.
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("1"), &[lot("SN1", "1", None)], false, &[]),
            Err((Some(0), "lot", "duplicate"))
        );
        assert_eq!(check_in(Some(&v), "serial", day(6), d("1"), &[lot("SN2", "1", None)], false, &[]), Ok(()));
        // Back-dated before its sale, SN2 was still in stock: a second one cannot arrive then.
        assert_eq!(
            check_in(Some(&v), "serial", day(3), d("1"), &[lot("SN2", "1", None)], false, &[]),
            Err((Some(0), "lot", "duplicate"))
        );
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("2"), &[lot("N", "1", None), lot("N", "1", None)], false, &[]),
            Err((Some(1), "lot", "duplicate"))
        );
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("2"), &[lot("N", "2", None)], false, &[]),
            Err((Some(0), "quantity", "invalid"))
        );
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("2"), &[lot("N", "1", None)], false, &[]),
            Err((None, "", "mismatch"))
        );
        // Another line of the document brought it already: once only; a batch keeps its first expiry date;
        // lots never add up to more than the line, whatever the tracking.
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("1"), &[lot("SN2", "1", None)], true, &[lot("SN2", "1", None)]),
            Err((Some(0), "lot", "duplicate"))
        );
        let earlier = [lot("NEW", "2", Some("2028-01-31"))];
        assert_eq!(
            check_in(Some(&v), "batch", day(6), d("1"), &[lot("NEW", "1", Some("2029-01-31"))], false, &earlier),
            Err((Some(0), "expiry", "invalid"))
        );
        let bins = [LotLine { bin: Some("A-1".into()), quantity: d("100"), ..Default::default() }];
        assert_eq!(check_in(Some(&v), "none", day(6), d("1"), &bins, false, &[]), Err((None, "", "mismatch")));
        // A return may bring units back without their serial (sold offline), never a serial still in stock.
        assert_eq!(check_in(Some(&v), "serial", day(6), d("2"), &[lot("SN2", "1", None)], true, &[]), Ok(()));
        assert_eq!(check_in(Some(&v), "serial", day(6), d("1"), &[], true, &[]), Ok(()));
        assert_eq!(
            check_in(Some(&v), "serial", day(6), d("1"), &[lot("SN1", "1", None)], true, &[]),
            Err((Some(0), "lot", "duplicate"))
        );
        // Out: every unit named, each in stock at that location; not twice in one document.
        let mut avail = availability(&v, a, day(6));
        assert_eq!(
            allocate(&mut avail.clone(), &v.lot_info, "serial", day(6), d("1"), &[], false),
            Err((None, "", "required"))
        );
        assert_eq!(
            allocate(&mut avail.clone(), &v.lot_info, "serial", day(6), d("1"), &[lot("SN2", "1", None)], false),
            Err((Some(0), "lot", "not_in_stock"))
        );
        assert_eq!(
            allocate(
                &mut availability(&v, b, day(6)),
                &v.lot_info,
                "serial",
                day(6),
                d("1"),
                &[lot("SN1", "1", None)],
                false
            ),
            Err((Some(0), "lot", "not_in_stock"))
        );
        assert!(allocate(&mut avail, &v.lot_info, "serial", day(6), d("1"), &[lot("SN1", "1", None)], false).is_ok());
        assert_eq!(
            allocate(&mut avail, &v.lot_info, "serial", day(6), d("1"), &[lot("SN1", "1", None)], false),
            Err((Some(0), "lot", "not_in_stock"))
        );
        // Offline: kept unassigned instead.
        assert_eq!(
            allocate(&mut avail, &v.lot_info, "serial", day(6), d("1"), &[lot("SN1", "1", None)], true),
            Ok(vec![])
        );
        // Back-dated sale of SN2 before day 5 would take the unit the day-5 sale took.
        assert_eq!(availability(&v, a, day(3)).get(&(None, Some("SN2".into()))).copied(), Some(Decimal::ZERO));
    }

    #[test]
    fn bins_and_lots_follow_moves_and_transfers() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let at = |l: LotLine, bin: &str| LotLine { bin: Some(bin.into()), ..l };
        let t = Uuid::now_v7();
        let mut send = ev(3, EventKind::Transfer, "-2", vec![at(lot("B1", "2", None), "A-01")], a);
        let mut receive = ev(4, EventKind::Transfer, "2", vec![at(lot("B1", "2", None), "R-9")], b);
        send.source_id = t;
        receive.source_id = t;
        let v = value(
            vec![
                ev(1, EventKind::Receipt, "5", vec![lot("B1", "5", Some("2028-01-01"))], a),
                ev(2, EventKind::Move, "-5", vec![lot("B1", "5", None)], a),
                ev(2, EventKind::Move, "5", vec![at(lot("B1", "5", None), "A-01")], a),
                send,
                receive,
            ],
            Decimal::ZERO,
        );
        let place =
            |l: Uuid, bin: Option<&str>| v.places.get(&(l, bin.map(str::to_string), Some("B1".into()))).copied();
        assert_eq!((place(a, None), place(a, Some("A-01")), place(b, Some("R-9"))), (None, Some(d("3")), Some(d("2"))));
        assert_eq!((v.at(a), v.at(b), v.on_hand), (d("3"), d("2"), d("5")), "a move changes no location's quantity");
        assert_eq!(totals(&v)["B1"], d("5"));
    }

    #[test]
    fn gs1_strings() {
        let human = parse_gs1("(01)06291234567890(17)270100(10)AB-12(21)SN 9").unwrap();
        assert_eq!(human.gtin.as_deref(), Some("06291234567890"));
        assert_eq!(
            human.expiry,
            Some(Date::from_calendar_date(2027, Month::January, 31).unwrap()),
            "day 00: month end"
        );
        assert_eq!((human.lot.as_deref(), human.serial.as_deref()), (Some("AB-12"), Some("SN 9")));
        let raw = parse_gs1("]d201062912345678901727031510LOT7\u{1d}21XYZ").unwrap();
        assert_eq!(
            (raw.expiry, raw.lot.as_deref(), raw.serial.as_deref()),
            (gs1_date("270315"), Some("LOT7"), Some("XYZ"))
        );
        let plain = parse_gs1("010629123456789010B7\u{1d}17280229").unwrap();
        assert_eq!(
            (plain.lot.as_deref(), plain.expiry),
            (Some("B7"), Date::from_calendar_date(2028, Month::February, 29).ok())
        );
        assert_eq!(parse_gs1("6291234567890"), None, "an EAN-13 is not a GS1 string");
        assert_eq!(parse_gs1("SN-0001"), None);
        // Multi-byte characters where the parser cuts the string: not GS1, never a panic.
        for code in ["011234567890123é", "]d2€", "]d201062912345678901727031510LOTé\u{1d}21€", "]C1(€"] {
            assert!(parse_gs1(code).is_none_or(|g| g.gtin.is_some()), "{code}");
        }
        assert_eq!(parse_gs1("]d2010629123456789010ДЕ").and_then(|g| g.lot), Some("ДЕ".into()));
        assert!(gtin_matches("6291234567890", "06291234567890"));
        assert!(!gtin_matches("000", "00000000000000"));
    }
}
