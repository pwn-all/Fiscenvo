//! Kits and assembly (docs/ITEMS.md "Kits and assembly") and landed costs ("Landed costs").
//!
//! - A **kit** is a catalogue item without stock of its own whose components (stock items) leave stock
//!   when it is sold: an invoice line freezes them on issue (`lots::resolve_invoice`) and the valuation issues
//!   them (`items::valuations_at`).
//! - An **assembly order** consumes components and produces a finished stock item at the components' cost
//!   plus optional labour and overhead (IAS 2.10, 2.12); a **disassembly** does the reverse, sharing the
//!   finished units' cost over the components. The finished units cost what the valuation says the components do, so a
//!   later price or freight of theirs follows them (`carrying`). What a back-dated movement changes in the cost of units
//!   taken apart goes to cost of sales on the order's date: a disassembly keeps the cost it was recorded with.
//! - A **landed cost** adds freight, duty, insurance or clearing charges from a purchase to the cost of
//!   received goods (IAS 2.10–11), shared by quantity, value or weight. Only what the purchase booked as
//!   cost can be added: recoverable VAT (import VAT included) is never part of it. A supplier's credit note for a price
//!   is taken off the same way, with a negative amount (IAS 2.11).
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::expenses::StoredExpense;
use crate::inventory::{self, Stored};
use crate::items::{self, Event, EventKind, Item, LotLine, Valuation};
use crate::ledger::{self, Basis, PostLine, Posting, acct};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, expenses};

const MAX: i64 = 1_000_000_000;
const ASSEMBLIES: &str = "stock_assemblies";
const LANDED: &str = "stock_landed_costs";
pub const CHARGES: [&str; 5] = ["freight", "duty", "insurance", "clearing", "other"];
pub const METHODS: [&str; 3] = ["quantity", "value", "weight"];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "stock_assemblies.data",
        aad: "stock_assemblies",
        select: "SELECT id, data FROM stock_assemblies WHERE company_id = $1",
        update: "UPDATE stock_assemblies SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "stock_landed_costs.data",
        aad: "stock_landed_costs",
        select: "SELECT id, data FROM stock_landed_costs WHERE company_id = $1",
        update: "UPDATE stock_landed_costs SET data = $2 WHERE id = $1",
    },
];

/// Kit and bill-of-materials components must be stock items of this company and not the item itself; a kit's
/// have no batch or serial tracking (its sale names none) and neither may be excise goods (their production
/// and use are excise events, docs/EXCISE.md). An item a kit uses cannot start tracking batches or serials
/// or become excise goods. `ids`: the items being saved (`None` for new ones).
pub async fn check_components(
    st: &AppState,
    ctx: &CompanyCtx,
    list: &[items::ItemData],
    ids: &[Option<Uuid>],
) -> AppResult<()> {
    let tracked_now = |d: &items::ItemData| d.tracking != "none" || d.excise.is_some();
    if list.iter().all(|d| d.components.is_empty() && !tracked_now(d)) {
        return Ok(());
    }
    let catalogue = items::load_items(st, ctx).await?;
    let mut e = Errors::default();
    let prefix = |i: usize, f: String| if list.len() > 1 { format!("items.{i}.{f}") } else { f };
    for (i, d) in list.iter().enumerate() {
        let me = ids.get(i).copied().flatten();
        for (j, c) in d.components.iter().enumerate() {
            let ok = catalogue.iter().find(|x| x.id == c.item_id).is_some_and(|x| {
                x.data.track_stock
                    && x.data.excise.is_none()
                    && Some(x.id) != me
                    && (d.track_stock || x.data.tracking == "none")
            });
            if !ok {
                e.add(prefix(i, format!("components.{j}.item_id")), "invalid");
            }
        }
        if let Some(me) = me
            && tracked_now(d)
            && catalogue.iter().any(|k| k.data.is_kit() && k.data.components.iter().any(|c| c.item_id == me))
        {
            e.add(prefix(i, "tracking".into()), "in_kit");
        }
    }
    e.finish()
}

// ---------------------------------------------------------------------------
// Assembly orders
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AssemblyLine {
    pub item_id: Uuid,
    pub quantity: Decimal,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<LotLine>,
    /// AED: consumed (assembly) or received (disassembly), frozen when recorded.
    pub value: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AssemblyDoc {
    /// assembly | disassembly
    pub kind: String,
    /// The finished item.
    pub item_id: Uuid,
    pub quantity: Decimal,
    pub date: String,
    pub location_id: Uuid,
    /// Batches, serials and bins of the finished units.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<LotLine>,
    pub components: Vec<AssemblyLine>,
    /// AED of labour and production overhead added to the finished units' cost (assembly only).
    pub labour: Decimal,
    /// AED: what the finished units cost (assembly) or were worth when taken apart (disassembly).
    pub total_cost: Decimal,
    pub notes: Option<String>,
    pub created_by: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct AssemblyIn {
    pub kind: String,
    pub item_id: Uuid,
    pub quantity: Decimal,
    pub date: Option<String>,
    pub location_id: Option<Uuid>,
    pub lots: Vec<LotLine>,
    /// Default: the item's bill of materials × quantity.
    pub components: Option<Vec<AssemblyLine>>,
    pub labour: Option<Decimal>,
    pub notes: Option<String>,
}

fn assembly_json(a: &Stored<AssemblyDoc>) -> Value {
    let mut out = a.to_json();
    out["unit_cost"] =
        json!(if a.doc.quantity.is_zero() { Decimal::ZERO } else { (a.doc.total_cost / a.doc.quantity).round_dp(4) });
    out
}

/// Allocate whole fils by largest remainder. Equal remainders keep receipt order. Multiplying
/// first preserves fractional weights where it fits, but two large legal costs can exceed Decimal.
pub fn shares(amount: Decimal, weights: &[Decimal]) -> Vec<Decimal> {
    let total: Decimal = weights.iter().sum();
    if total.is_zero() {
        return vec![Decimal::ZERO; weights.len()];
    }
    let mut out = Vec::with_capacity(weights.len());
    let mut order = Vec::with_capacity(weights.len());
    for (i, &weight) in weights.iter().enumerate() {
        let share = amount.checked_mul(weight).map_or_else(|| amount * (weight / total), |product| product / total);
        let whole = round2(share.round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero));
        out.push(whole);
        if !weight.is_zero() {
            order.push((i, (share - whole).abs()));
        }
    }
    let mut left = amount - out.iter().sum::<Decimal>();
    if !left.is_zero() {
        order.sort_by_key(|(_, fraction)| std::cmp::Reverse(*fraction));
        let fils = Decimal::new(if left < Decimal::ZERO { -1 } else { 1 }, 2);
        for (i, _) in order {
            out[i] += fils;
            left -= fils;
            if left.is_zero() {
                break;
            }
        }
    }
    out
}

/// Posted charges store the allocation by receipt. Older location pools must also replay their
/// original rounding when splitting one receipt between locations or switching to separate averages.
pub(crate) fn pool_shares(amount: Decimal, weights: &[Decimal], largest_remainder: bool) -> Vec<Decimal> {
    if largest_remainder {
        return shares(amount, weights);
    }
    let total: Decimal = weights.iter().sum();
    if total.is_zero() {
        return weights.iter().map(|_| Decimal::ZERO).collect();
    }
    let mut out: Vec<Decimal> = weights.iter().map(|w| round2(amount * w / total)).collect();
    let rest = amount - out.iter().sum::<Decimal>();
    let mut top = 0;
    for (i, w) in weights.iter().enumerate() {
        if *w > weights[top] {
            top = i;
        }
    }
    out[top] += rest;
    out
}

/// Records an assembly or disassembly order: checks, takes and puts the batches and serials, and freezes
/// the cost at the location's average costs on its date.
pub async fn create_assembly(st: &AppState, ctx: &CompanyCtx, req: AssemblyIn) -> AppResult<Stored<AssemblyDoc>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let disassembly = match req.kind.as_str() {
        "assembly" | "" => false,
        "disassembly" => true,
        _ => {
            e.add("kind", "invalid");
            false
        }
    };
    let date = inventory::action_date(req.date)?;
    let max = Decimal::from(MAX);
    if req.quantity <= Decimal::ZERO {
        e.add("quantity", "out_of_range");
    } else {
        e.decimal("quantity", req.quantity, Decimal::ZERO, max, 4);
    }
    let labour = if disassembly { Decimal::ZERO } else { req.labour.unwrap_or_default() };
    e.decimal("labour", labour, Decimal::ZERO, max, 2);
    let notes = req.notes.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    e.opt_text("notes", &notes, 1000);
    let catalogue = items::load_items(st, ctx).await?;
    let stock = |id: Uuid| catalogue.iter().find(|i| i.id == id && i.data.track_stock && i.data.excise.is_none());
    let Some(item) = stock(req.item_id) else {
        return Err(AppError::field("item_id", "invalid")); // excise goods are produced through their excise events
    };
    let mut components = req.components.unwrap_or_else(|| {
        item.data
            .components
            .iter()
            // Saturating: a quantity beyond the limit is refused below and must not overflow first.
            .map(|c| AssemblyLine {
                item_id: c.item_id,
                quantity: c.quantity.saturating_mul(req.quantity),
                ..Default::default()
            })
            .collect()
    });
    if components.is_empty() || components.len() > 50 {
        e.add("components", if components.is_empty() { "required" } else { "too_many" });
    }
    for (i, c) in components.iter_mut().enumerate() {
        if stock(c.item_id).is_none() || c.item_id == item.id {
            e.add(format!("components.{i}.item_id"), "invalid");
        }
        if c.quantity <= Decimal::ZERO {
            e.add(format!("components.{i}.quantity"), "out_of_range");
        } else {
            e.decimal(&format!("components.{i}.quantity"), c.quantity, Decimal::ZERO, max, 4);
        }
        LotLine::normalize(&mut c.lots);
        LotLine::check(&c.lots, &mut e, &format!("components.{i}.lots."));
        c.value = Decimal::ZERO;
    }
    let mut lots = req.lots;
    LotLine::normalize(&mut lots);
    LotLine::check(&lots, &mut e, "lots.");
    e.finish()?;
    let ids: Vec<Uuid> = components.iter().map(|c| c.item_id).chain([item.id]).collect();
    if ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
        return Err(AppError::field("components", "invalid"));
    }
    let location = inventory::location_for(st, ctx, req.location_id).await?;
    items::ensure_after_locked(st, ctx, date).await?;
    crate::excise::ensure_open(st, ctx, date, &ids).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let (sign_in, sign_out) = if disassembly { (-Decimal::ONE, Decimal::ONE) } else { (Decimal::ONE, -Decimal::ONE) };
    let mut wants = vec![crate::lots::Want {
        item_id: item.id,
        quantity: sign_in * req.quantity,
        lots: &mut lots,
        field: "lots".into(),
    }];
    for (i, c) in components.iter_mut().enumerate() {
        wants.push(crate::lots::Want {
            item_id: c.item_id,
            quantity: sign_out * c.quantity,
            lots: &mut c.lots,
            field: format!("components.{i}.lots"),
        });
    }
    crate::lots::resolve(st, ctx, &mut tx, location, date, wants, false).await?;
    // The cost at the location's averages on its date.
    let involved: Vec<Item> = catalogue.iter().filter(|i| ids.contains(&i.id)).cloned().collect();
    let vals = items::valuations_at(st, ctx, &involved, Some(date)).await?;
    let avg = |id: Uuid| vals.get(&id).map(|v: &Valuation| v.average_at(location)).unwrap_or_default();
    let total_cost = if disassembly {
        let total = round2(req.quantity * avg(item.id));
        // Shared by what the components are worth, else by their catalogue cost, else by quantity.
        let by = |f: &dyn Fn(&AssemblyLine) -> Decimal| components.iter().map(f).collect::<Vec<_>>();
        let mut weights = by(&|c| c.quantity * avg(c.item_id));
        if weights.iter().all(Decimal::is_zero) {
            let cost = |id: Uuid| catalogue.iter().find(|i| i.id == id).and_then(|i| i.data.cost).unwrap_or_default();
            weights = by(&|c| c.quantity * cost(c.item_id));
        }
        if weights.iter().all(Decimal::is_zero) {
            weights = by(&|c| c.quantity);
        }
        for (c, s) in components.iter_mut().zip(shares(total, &weights)) {
            c.value = s;
        }
        total
    } else {
        for c in &mut components {
            c.value = round2(c.quantity * avg(c.item_id));
        }
        components.iter().map(|c| c.value).sum::<Decimal>() + labour
    };
    let doc = AssemblyDoc {
        kind: if disassembly { "disassembly" } else { "assembly" }.into(),
        item_id: item.id,
        quantity: req.quantity,
        date: date.to_string(),
        location_id: location,
        lots,
        components,
        labour,
        total_cost,
        notes,
        created_by: Some(ctx.auth.name.clone()),
    };
    let a = inventory::insert_in(&mut tx, ctx, ASSEMBLIES, "stock_assembly_seq", "AS-", "done", doc).await?;
    ctx.audit_tx(
        &mut tx,
        "stock_assembly.created",
        json!({ "assembly_id": a.id, "number": a.number, "item_id": item.id }),
    )
    .await?;
    tx.commit().await?;
    Ok(a)
}

/// Undoes an order dated in an open period, if the units it produced are still there to take back.
async fn cancel_assembly(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored<AssemblyDoc>> {
    ctx.require(Role::Accountant)?;
    let mut a: Stored<AssemblyDoc> = inventory::load_one(st, ctx, ASSEMBLIES, id).await?;
    if a.status != "done" {
        return Err(inventory::not_allowed(&a.status));
    }
    let date = v::parse_date(&a.doc.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    items::ensure_after_locked(st, ctx, date).await?;
    let mut tx = ctx.begin(&st.db).await?;
    // The reverse movements must be possible: produced units still there, consumed serials not back in stock.
    let sign = if a.doc.kind == "disassembly" { Decimal::ONE } else { -Decimal::ONE };
    let mut lots = a.doc.lots.clone();
    let mut parts: Vec<Vec<LotLine>> = a.doc.components.iter().map(|c| c.lots.clone()).collect();
    let mut wants = vec![crate::lots::Want {
        item_id: a.doc.item_id,
        quantity: sign * a.doc.quantity,
        lots: &mut lots,
        field: "lots".into(),
    }];
    for ((i, c), l) in a.doc.components.iter().enumerate().zip(parts.iter_mut()) {
        wants.push(crate::lots::Want {
            item_id: c.item_id,
            quantity: -sign * c.quantity,
            lots: l,
            field: format!("components.{i}.lots"),
        });
    }
    // The order itself still counts while checking: taking back what it produced must leave nothing short
    // (strict); what comes back may have left without a batch or serial (partial, as on a credit note).
    let (outbound, inbound): (Vec<_>, Vec<_>) = wants.into_iter().partition(|w| w.quantity < Decimal::ZERO);
    crate::lots::resolve(st, ctx, &mut tx, a.doc.location_id, date, outbound, false).await?;
    crate::lots::resolve(st, ctx, &mut tx, a.doc.location_id, date, inbound, true).await?;
    a.status = "cancelled".into();
    inventory::save(&mut tx, ctx, ASSEMBLIES, &a, "done").await?;
    ctx.audit_tx(&mut tx, "stock_assembly.cancelled", json!({ "assembly_id": id })).await?;
    tx.commit().await?;
    Ok(a)
}

// ---------------------------------------------------------------------------
// Landed costs
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct LandedLine {
    /// The receipt (stock movement) the cost is added to.
    pub movement_id: Uuid,
    pub item_id: Uuid,
    pub location_id: Uuid,
    pub quantity: Decimal,
    /// AED value of the receipt.
    pub value: Decimal,
    /// AED added.
    pub amount: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct LandedDoc {
    /// The purchase that charged it (its booked cost is what is allocated).
    pub expense_id: Uuid,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cash_by_payment: bool,
    /// freight | duty | insurance | clearing | other
    pub charge: String,
    /// quantity | value | weight
    pub method: String,
    pub amount: Decimal,
    pub date: String,
    pub lines: Vec<LandedLine>,
    /// Keep the allocation rule with the sealed charge so earlier location values stay fixed.
    pub largest_remainder: bool,
    pub notes: Option<String>,
    pub created_by: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct LandedIn {
    pub expense_id: Uuid,
    pub charge: String,
    pub method: String,
    /// Default: everything still available on the purchase.
    pub amount: Option<Decimal>,
    /// Default: the latest receipt's date.
    pub date: Option<String>,
    pub movement_ids: Vec<Uuid>,
    pub notes: Option<String>,
    /// Work out the allocation only; nothing is saved.
    pub preview: bool,
}

/// Cost by ledger account and dimensions. Manual receipts and landed charges
/// use the first group. Ordered goods use the line billed for those units.
/// Recoverable VAT is never cost (IAS 2.11). Of a supplier credit note: what it takes back, as positive amounts.
#[derive(Default)]
struct StockCost {
    cost: Decimal,
    taken: Decimal,
}

impl StockCost {
    fn available(&self) -> Decimal {
        (self.cost - self.taken).max(Decimal::ZERO)
    }
}

/// Read order commitments and actual allocations (`movements`) once for the whole purchase list.
async fn stock_links(
    st: &AppState,
    ctx: &CompanyCtx,
    movements: Vec<items::StoredMovement>,
) -> AppResult<HashMap<Uuid, Vec<items::ReceiptBill>>> {
    let expected = crate::purchasing::expected_stock(st, ctx).await?;
    let mut links = HashMap::<_, Vec<_>>::new();
    for link in expected.into_iter().chain(movements.into_iter().flat_map(|m| m.data.shares())) {
        links.entry(link.expense_id).or_default().push(link);
    }
    Ok(links)
}

/// The first line's group and what stock takes beyond the cost of all of them; `None` when a line a receipt is billed
/// on is gone, or a bill became a credit note.
fn stock_cost(
    e: &StoredExpense,
    landed: &[Stored<LandedDoc>],
    links: &HashMap<Uuid, Vec<items::ReceiptBill>>,
) -> Option<(StockCost, Decimal)> {
    let parts = e.data.parts();
    let group = |part: &expenses::ExpenseData| (part.cost_account(), part.dims.clone());
    let first = group(parts.first()?);
    let mut groups: BTreeMap<_, StockCost> = BTreeMap::new();
    let sign = if e.data.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    if e.booked() && !e.data.capitalize && e.imported.is_none() {
        for p in ledger::expense_postings(e, Basis::Accrual).into_iter().filter(|p| p.source == "expense") {
            for l in p.lines {
                groups.entry((l.account, l.dims)).or_default().cost += sign * (l.debit - l.credit);
            }
        }
    }
    let used: Decimal =
        landed.iter().filter(|l| l.status == "posted" && l.doc.expense_id == e.id).map(|l| l.doc.amount).sum();
    // Taken as a bill: a credit note covers no receipt and adds no cost, nor the other way round.
    if sign * used < Decimal::ZERO || (e.data.credit_note && links.contains_key(&e.id)) {
        return None;
    }
    groups.entry(first.clone()).or_default().taken += sign * used;
    for link in links.get(&e.id).into_iter().flatten() {
        groups.entry(group(parts.get(link.part)?)).or_default().taken += link.cost(e);
    }
    let over = groups.values().filter(|g| g.taken > Decimal::ZERO).map(|g| (g.taken - g.cost).max(Decimal::ZERO)).sum();
    Some((groups.remove(&first)?, over))
}

/// The first line's cost while stock takes no more than the purchase charges.
fn covered(cost: Option<(StockCost, Decimal)>) -> Option<StockCost> {
    cost.filter(|(_, over)| over.is_zero()).map(|(first, _)| first)
}

async fn available(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    movements: Vec<items::StoredMovement>,
) -> AppResult<Option<StockCost>> {
    let landed = inventory::load_all(st, ctx, LANDED, None).await?;
    let links = stock_links(st, ctx, movements).await?;
    Ok(covered(stock_cost(e, &landed, &links)))
}

/// One purchase's stock allocations are checked one at a time, against its cost as last saved, held until `conn`'s
/// transaction ends.
pub(crate) async fn lock_purchase(conn: &mut sqlx::PgConnection, expense: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("landed:{expense}"))
        .execute(conn)
        .await?;
    Ok(())
}

/// A purchase edit (`next`: as it would be booked) may not leave less cost than its posted landed costs and
/// the receipts it bills took (`409 landed_cost`): their clearing entries credit its account by those amounts,
/// which would go negative, or (a capitalised purchase) count the cost twice. Cancel the landed costs first. A
/// purchase already short (`now`: a bill below the price its receipts keep) may stay as short as it is. Before a
/// correction the receipts it pays start to follow it (`items::follow_bill`).
pub async fn ensure_cost_kept(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    next: &StoredExpense,
    now: Option<&StoredExpense>,
) -> AppResult<()> {
    lock_purchase(&mut *conn, next.id).await?;
    if let Some(now) = now {
        items::follow_bill(&mut *conn, ctx, now, next).await?;
    }
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(st, ctx, LANDED, None).await?;
    // A reversal with no landed charges leaves its receipts owed again.
    if !next.booked() && !landed.iter().any(|l| l.status == "posted" && l.doc.expense_id == next.id) {
        return Ok(());
    }
    let mut links = stock_links(st, ctx, items::movements_on(conn, ctx).await?).await?;
    let short = |e: &StoredExpense, links: &HashMap<Uuid, Vec<items::ReceiptBill>>| {
        stock_cost(e, &landed, links).map(|(_, over)| over)
    };
    let allowed = now.and_then(|now| short(now, &links)).unwrap_or_default();
    // Each receipt follows its line, as saving moves it (`items::relink_bill`).
    if let (Some(now), Some(taken)) = (now, links.get_mut(&next.id)) {
        let lines = crate::purchasing::kept_lines(&now.data.parts(), &next.data.parts());
        *taken = std::mem::take(taken).into_iter().map(|link| link.moved(&lines)).collect();
    }
    if short(next, &links).is_none_or(|over| over > allowed) {
        return Err(AppError::conflict(
            "landed_cost",
            "This purchase must cover the cost already assigned to stock receipts and landed costs: cancel the landed \
             cost, or take the receipt back on its item and enter it again",
        ));
    }
    Ok(())
}

/// Serialize receipts, landed costs and purchase edits on the same purchase.
/// Re-read it after acquiring the lock so a concurrent change cannot reuse cost. `amount`: negative of a supplier credit
/// note, which only takes off.
pub(crate) async fn reserve_cost(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    expense: Uuid,
    amount: Decimal,
    field: &str,
) -> AppResult<Decimal> {
    let (credit, left) = left_of(st, ctx, conn, expense).await?;
    let size = amount.abs();
    left.filter(|v| *v >= size && credit == (amount < Decimal::ZERO))
        .map(|v| if credit { size - v } else { v - size })
        .ok_or_else(|| AppError::field(field, "out_of_range"))
}

/// The cost of a purchase that no receipt or landed cost took, under its lock (`reserve_cost`); `None` when the books
/// hold no cost of it, and for a supplier's credit note.
pub(crate) async fn cost_left(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    expense: Uuid,
) -> AppResult<Option<Decimal>> {
    let (credit, left) = left_of(st, ctx, conn, expense).await?;
    Ok(left.filter(|_| !credit))
}

/// Whether purchase `expense` is a supplier's credit note, and the size of its cost that nothing took, under its lock.
async fn left_of(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    expense: Uuid,
) -> AppResult<(bool, Option<Decimal>)> {
    lock_purchase(&mut *conn, expense).await?;
    let e = expenses::load_locked(&mut *conn, ctx, expense, false).await?;
    let movements = items::movements_on(conn, ctx).await?;
    let left = available(st, ctx, &e, movements).await?.filter(|g| g.cost > Decimal::ZERO).map(|g| g.available());
    Ok((e.data.credit_note, left))
}

/// The number of a landed cost that adds to one of these receipts.
pub(crate) async fn landed_on(st: &AppState, ctx: &CompanyCtx, movements: &[Uuid]) -> AppResult<Option<String>> {
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(st, ctx, LANDED, None).await?;
    let on =
        |l: &Stored<LandedDoc>| l.status == "posted" && l.doc.lines.iter().any(|x| movements.contains(&x.movement_id));
    Ok(landed.into_iter().find(on).map(|l| l.number))
}

fn landed_json(l: &Stored<LandedDoc>) -> Value {
    l.to_json()
}

pub async fn create_landed(st: &AppState, ctx: &CompanyCtx, req: LandedIn) -> AppResult<(bool, Value)> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    if !CHARGES.contains(&req.charge.as_str()) {
        e.add("charge", "invalid");
    }
    if !METHODS.contains(&req.method.as_str()) {
        e.add("method", "invalid");
    }
    if req.movement_ids.is_empty() || req.movement_ids.len() > 200 {
        e.add("movement_ids", if req.movement_ids.is_empty() { "required" } else { "too_many" });
    }
    let notes = req.notes.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    e.opt_text("notes", &notes, 1000);
    e.finish()?;
    let mut e = Errors::default();
    let expense =
        expenses::load_one(st, ctx, req.expense_id).await.map_err(|_| AppError::field("expense_id", "invalid"))?;
    let movements = items::load_movements(st, ctx).await?;
    let available = available(st, ctx, &expense, movements.clone())
        .await?
        .filter(|g| g.cost > Decimal::ZERO)
        .ok_or_else(|| AppError::field("expense_id", "invalid"))?
        .available();
    let credit = expense.data.credit_note;
    let left = if credit { -available } else { available };
    let catalogue = items::load_items(st, ctx).await?;
    let main = inventory::main_location(&inventory::load_locations(st, ctx).await?);
    let mut lines = Vec::new();
    let mut weights = Vec::new();
    let mut latest = None;
    for (i, id) in req.movement_ids.iter().enumerate() {
        let m = movements.iter().find(|m| m.id == *id && m.data.kind == "receipt");
        let (Some(m), false) = (m, req.movement_ids[..i].contains(id)) else {
            e.add(format!("movement_ids.{i}"), "invalid");
            continue;
        };
        let value = m.data.worth();
        let item = catalogue.iter().find(|x| x.id == m.item_id);
        let weight = match req.method.as_str() {
            "quantity" => Some(m.data.quantity),
            "value" => Some(value),
            _ => item.and_then(|x| x.data.weight).map(|w| w * m.data.quantity),
        };
        let Some(weight) = weight else {
            e.add(format!("movement_ids.{i}"), "no_weight");
            continue;
        };
        weights.push(weight);
        latest = latest.max(v::parse_date(&m.data.date));
        lines.push(LandedLine {
            movement_id: m.id,
            item_id: m.item_id,
            location_id: m.data.location_id.unwrap_or(main),
            quantity: m.data.quantity,
            value,
            amount: Decimal::ZERO,
        });
    }
    e.finish()?;
    if weights.iter().all(Decimal::is_zero) {
        return Err(AppError::field("method", "invalid"));
    }
    let amount = req.amount.unwrap_or(left);
    if amount.is_zero()
        || credit != (amount < Decimal::ZERO)
        || amount.abs() > available
        || amount.round_dp(2) != amount
    {
        return Err(AppError::field("amount", "out_of_range"));
    }
    for (l, s) in lines.iter_mut().zip(shares(amount, &weights)) {
        l.amount = s;
        // No goods cost less than nothing: the credit is for more receipts than these.
        if l.value + s < Decimal::ZERO {
            return Err(AppError::field("amount", "out_of_range"));
        }
    }
    let receipts = latest.unwrap_or_else(crate::invoices::today);
    let date = match req.date.filter(|d| !d.is_empty()) {
        Some(d) => v::parse_date(&d).ok_or_else(|| AppError::field("date", "invalid_date"))?,
        None => receipts,
    };
    // It is part of the goods' cost from when they are there; before a receipt it would land on other units.
    if date < receipts {
        return Err(AppError::field("date", "out_of_range"));
    }
    let doc = LandedDoc {
        expense_id: expense.id,
        cash_by_payment: true,
        charge: req.charge,
        method: req.method,
        amount,
        date: date.to_string(),
        lines,
        largest_remainder: true,
        notes,
        created_by: Some(ctx.auth.name.clone()),
    };
    if req.preview {
        let mut out = serde_json::to_value(&doc).expect("serialises");
        out["available"] = json!(left);
        return Ok((false, out));
    }
    ensure_landed_open(st, ctx, &expense, &doc, date).await?;
    let mut tx = ctx.begin(&st.db).await?;
    // Two landed costs from one purchase at once: the second sees the first; an edit of the purchase saved
    // meanwhile is seen too (`ensure_cost_kept`).
    let left = reserve_cost(st, ctx, &mut tx, expense.id, amount, "amount").await?;
    // Nor does it land on a receipt taken back meanwhile.
    items::lock_movements(&mut tx, ctx, &req.movement_ids).await?;
    let l = inventory::insert_in(&mut tx, ctx, LANDED, "stock_landed_seq", "LC-", "posted", doc).await?;
    ctx.audit_tx(
        &mut tx,
        "stock_landed_cost.created",
        json!({ "landed_cost_id": l.id, "number": l.number, "expense_id": expense.id }),
    )
    .await?;
    tx.commit().await?;
    let mut out = landed_json(&l);
    out["available"] = json!(left);
    Ok((true, out))
}

/// The stock value changes on `date` and the purchase's cost moves on its posting dates (never before `date`):
/// neither may be in a closed period.
async fn ensure_landed_open(
    st: &AppState,
    ctx: &CompanyCtx,
    e: &StoredExpense,
    doc: &LandedDoc,
    date: Date,
) -> AppResult<()> {
    items::ensure_after_locked(st, ctx, date).await?;
    items::ensure_clearing_open(st, ctx, e, date).await?;
    let ids: Vec<Uuid> = doc.lines.iter().map(|l| l.item_id).collect();
    crate::excise::ensure_open(st, ctx, date, &ids).await
}

async fn cancel_landed(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored<LandedDoc>> {
    ctx.require(Role::Accountant)?;
    let mut l: Stored<LandedDoc> = inventory::load_one(st, ctx, LANDED, id).await?;
    if l.status != "posted" {
        return Err(inventory::not_allowed(&l.status));
    }
    let date = v::parse_date(&l.doc.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    match expenses::load_one(st, ctx, l.doc.expense_id).await {
        Ok(e) => ensure_landed_open(st, ctx, &e, &l.doc, date).await?,
        Err(_) => items::ensure_after_locked(st, ctx, date).await?,
    }
    l.status = "cancelled".into();
    let mut tx = ctx.begin(&st.db).await?;
    inventory::save(&mut tx, ctx, LANDED, &l, "posted").await?;
    ctx.audit_tx(&mut tx, "stock_landed_cost.cancelled", json!({ "landed_cost_id": id })).await?;
    tx.commit().await?;
    Ok(l)
}

// ---------------------------------------------------------------------------
// Valuation and ledger
// ---------------------------------------------------------------------------

/// The assembly orders whose finished units carry what their components cost. One that makes an item out of something
/// made of that item carries nothing, so an item's value never depends on itself: its cost stays as recorded, and what
/// changes in its components' cost is cost of sales. Oldest first, so an order never changes what an earlier one carries.
fn carrying(mut list: Vec<Stored<AssemblyDoc>>) -> Vec<Stored<AssemblyDoc>> {
    list.retain(|a| a.status == "done" && a.doc.kind != "disassembly");
    list.sort_by(|a, b| (&a.doc.date, a.id).cmp(&(&b.doc.date, b.id)));
    // Per item, everything in it.
    let mut inside: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
    list.retain(|a| {
        let item = a.doc.item_id;
        let mut parts: HashSet<Uuid> = a.doc.components.iter().map(|c| c.item_id).collect();
        for c in &a.doc.components {
            parts.extend(inside.get(&c.item_id).into_iter().flatten());
        }
        if parts.contains(&item) {
            return false;
        }
        for (_, of) in inside.iter_mut().filter(|(_, of)| of.contains(&item)) {
            of.extend(&parts);
        }
        inside.entry(item).or_default().extend(parts);
        true
    });
    list
}

/// Stock events of assembly orders and landed costs for the valuation (`items::valuations_at`), and the orders whose
/// finished units carry their components' cost.
pub(crate) async fn events(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<(Vec<(Uuid, Event)>, Vec<Stored<AssemblyDoc>>)> {
    let mut out = Vec::new();
    let assemblies: Vec<Stored<AssemblyDoc>> = inventory::load_all(st, ctx, ASSEMBLIES, None).await?;
    for a in assemblies.iter().filter(|a| a.status == "done") {
        let Some(date) = v::parse_date(&a.doc.date) else { continue };
        let event = |quantity: Decimal, unit_cost: Option<Decimal>, lots: &Vec<LotLine>| Event {
            date,
            kind: EventKind::Assembly,
            quantity,
            unit_cost,
            written_to: None,
            location: a.doc.location_id,
            source_id: a.id,
            reference: a.number.clone(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            dims: Default::default(),
            lots: lots.clone(),
        };
        let d = &a.doc;
        let unit = |value: Decimal, q: Decimal| if q.is_zero() { Decimal::ZERO } else { value / q };
        if d.kind == "disassembly" {
            out.push((d.item_id, event(-d.quantity, None, &d.lots)));
            for c in &d.components {
                out.push((c.item_id, event(c.quantity, Some(unit(c.value, c.quantity)), &c.lots)));
            }
        } else {
            for c in &d.components {
                out.push((c.item_id, event(-c.quantity, None, &c.lots)));
            }
            out.push((d.item_id, event(d.quantity, Some(unit(d.total_cost, d.quantity)), &d.lots)));
        }
    }
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(st, ctx, LANDED, None).await?;
    for l in landed.iter().filter(|l| l.status == "posted") {
        let Some(date) = v::parse_date(&l.doc.date) else { continue };
        for x in &l.doc.lines {
            let e = Event {
                date,
                kind: EventKind::Landed,
                quantity: Decimal::ZERO,
                unit_cost: Some(x.amount),
                written_to: None,
                location: x.location_id,
                source_id: l.id,
                reference: l.number.clone(),
                expense_linked: false,
                produced: false,
                transfer_order: None,
                receipt: Some(items::LandedReceipt { id: x.movement_id, largest_remainder: l.doc.largest_remainder }),
                dims: Default::default(),
                lots: Vec::new(),
            };
            out.push((x.item_id, e));
        }
    }
    Ok((out, carrying(assemblies)))
}

/// One entry per assembly order: the net change of 1200 Inventory against 5180 Production costs absorbed
/// (labour and overhead, IAS 2.12) and, for what the units it made do not carry (a disassembly's changes since it was
/// recorded, roundings), 5000 Cost of sales. And per landed cost: the purchase's cost moves out of its expense
/// account and clears the amount owed (Dr 2000 / Cr the account) when the purchase posts, never before the
/// landed cost's date (`items::clearings`).
pub(crate) async fn postings(
    st: &AppState,
    ctx: &CompanyCtx,
    vals: &HashMap<Uuid, Valuation>,
    costs: &mut Vec<items::LinkedCost>,
) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    let mut out = Vec::new();
    let mut net: BTreeMap<Uuid, Decimal> = BTreeMap::new();
    for a in vals.values().flat_map(|v| &v.history).filter(|a| a.kind == EventKind::Assembly) {
        *net.entry(a.source_id).or_default() += a.value;
    }
    if !net.is_empty() {
        let assemblies: Vec<Stored<AssemblyDoc>> = inventory::load_all(st, ctx, ASSEMBLIES, None).await?;
        for a in assemblies.iter().filter(|a| a.status == "done") {
            let (Some(stock), Some(date)) = (net.get(&a.id).copied(), v::parse_date(&a.doc.date)) else { continue };
            let labour = a.doc.labour;
            let lines: Vec<PostLine> =
                [(acct::INVENTORY, stock), (acct::PRODUCTION_ABSORBED, -labour), (acct::COST_OF_SALES, labour - stock)]
                    .into_iter()
                    .filter(|(_, x)| !x.is_zero())
                    .map(
                        |(account, x)| {
                            if x > Decimal::ZERO { PostLine::debit(account, x) } else { PostLine::credit(account, -x) }
                        },
                    )
                    .collect();
            if lines.is_empty() {
                continue;
            }
            let memo = if a.doc.kind == "disassembly" { "Disassembly" } else { "Assembly" };
            out.push((
                None,
                Posting {
                    date,
                    source: "stock",
                    source_id: Some(a.id),
                    reference: a.number.clone(),
                    memo: memo.into(),
                    lines,
                },
            ));
        }
    }
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(st, ctx, LANDED, None).await?;
    for l in landed.into_iter().filter(|l| l.status == "posted") {
        let Some(date) = v::parse_date(&l.doc.date) else { continue };
        let amount: Decimal = l.doc.lines.iter().map(|x| x.amount).sum();
        if !amount.is_zero() {
            costs.push(items::LinkedCost {
                id: l.id,
                bill: l.doc.expense_id,
                date,
                amount,
                part: 0,
                advances: Vec::new(),
                legacy: !l.doc.cash_by_payment,
                landed_number: Some(l.number),
                memo: format!("Landed cost ({}) cleared", l.doc.charge),
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

async fn list_assemblies(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let list: Vec<Stored<AssemblyDoc>> = inventory::load_all(&st, &ctx, ASSEMBLIES, Some(1000)).await?;
    Ok(Json(list.iter().map(assembly_json).collect()))
}

async fn post_assembly(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<AssemblyIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(assembly_json(&create_assembly(&st, &ctx, req).await?))))
}

async fn get_assembly(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(assembly_json(&inventory::load_one(&st, &ctx, ASSEMBLIES, id).await?)))
}

async fn post_cancel_assembly(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(assembly_json(&cancel_assembly(&st, &ctx, id).await?)))
}

async fn list_landed(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let list: Vec<Stored<LandedDoc>> = inventory::load_all(&st, &ctx, LANDED, Some(1000)).await?;
    Ok(Json(list.iter().map(landed_json).collect()))
}

async fn post_landed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<LandedIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let (saved, out) = create_landed(&st, &ctx, req).await?;
    Ok((if saved { StatusCode::CREATED } else { StatusCode::OK }, Json(out)))
}

async fn get_landed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(landed_json(&inventory::load_one(&st, &ctx, LANDED, id).await?)))
}

async fn post_cancel_landed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(landed_json(&cancel_landed(&st, &ctx, id).await?)))
}

/// The supplier credit notes whose cost landed costs take off receipts, by landed cost (`consolidation`).
pub(crate) async fn landed_credits(
    st: &AppState,
    ctx: &CompanyCtx,
    credits: &HashSet<Uuid>,
) -> AppResult<HashMap<Uuid, Uuid>> {
    if credits.is_empty() {
        return Ok(HashMap::new());
    }
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(st, ctx, LANDED, None).await?;
    let mine = |l: &&Stored<LandedDoc>| l.status == "posted" && credits.contains(&l.doc.expense_id);
    Ok(landed.iter().filter(mine).map(|l| (l.id, l.doc.expense_id)).collect())
}

/// Purchases whose booked cost can still go to stock, newest first (the landed cost form), and the supplier credit notes
/// for a bill with received goods, with negative amounts and the receipts of that bill.
async fn landed_expenses(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let mut list = expenses::load_range(&st, &ctx, None, None).await?;
    list.sort_by(|a, b| b.data.date.cmp(&a.data.date));
    let landed: Vec<Stored<LandedDoc>> = inventory::load_all(&st, &ctx, LANDED, None).await?;
    let movements = items::load_movements(&st, &ctx).await?;
    let mut received = HashMap::<Uuid, Vec<Uuid>>::new();
    for m in movements.iter().filter(|m| m.data.kind == "receipt") {
        for share in m.data.shares() {
            received.entry(share.expense_id).or_default().push(m.id);
        }
    }
    let links = stock_links(&st, &ctx, movements).await?;
    let mut out = Vec::new();
    for e in &list {
        let Some(StockCost { cost, taken }) =
            covered(stock_cost(e, &landed, &links)).filter(|g| g.cost > Decimal::ZERO)
        else {
            continue;
        };
        if e.data.credit_note {
            let bills: Vec<_> = list.iter().filter(|b| b.data.corrected_by(&e.data)).collect();
            let goods: Vec<Uuid> = bills.iter().filter_map(|b| received.get(&b.id)).flatten().copied().collect();
            if !goods.is_empty() {
                // Of several bills of one number (a supplier that starts again each year) the user says which.
                let goods = if bills.len() == 1 { goods } else { Vec::new() };
                out.push(json!({ "id": e.id, "date": e.data.date, "supplier_name": e.data.supplier_name,
                                 "document_number": e.data.document_number, "description": e.data.description,
                                 "cost": -cost, "allocated": -taken, "available": -(cost - taken).max(Decimal::ZERO),
                                 "credit_note": true, "movement_ids": goods }));
            }
            continue;
        }
        out.push(json!({ "id": e.id, "date": e.data.date, "supplier_name": e.data.supplier_name,
                         "document_number": e.data.document_number, "description": e.data.description,
                         "cost": cost, "allocated": taken, "available": (cost - taken).max(Decimal::ZERO) }));
    }
    Ok(Json(json!({ "expenses": out })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReceiptsQuery {
    q: Option<String>,
}

/// Stock receipts, newest first (the landed cost form picks from them).
async fn receipts(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ReceiptsQuery>,
) -> AppResult<Json<Value>> {
    let catalogue = items::load_items(&st, &ctx).await?;
    let main = inventory::main_location(&inventory::load_locations(&st, &ctx).await?);
    let needle = q.q.as_deref().map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty());
    let mut list: Vec<Value> = items::load_movements(&st, &ctx)
        .await?
        .iter()
        .rev()
        .filter(|m| m.data.kind == "receipt")
        .filter_map(|m| {
            let item = catalogue.iter().find(|i| i.id == m.item_id)?;
            let reference = m.data.reason.clone().unwrap_or_default();
            if needle.as_ref().is_some_and(|n| {
                ![&item.data.name, &reference].iter().any(|f| f.to_lowercase().contains(n))
                    && !item.data.sku.as_deref().is_some_and(|s| s.to_lowercase().contains(n))
            }) {
                return None;
            }
            Some(json!({ "movement_id": m.id, "item_id": item.id, "name": item.data.name, "sku": item.data.sku,
                         "date": m.data.date, "quantity": m.data.quantity, "unit_cost": m.data.unit_cost,
                         "value": m.data.worth(),
                         "location_id": m.data.location_id.unwrap_or(main), "reference": reference }))
        })
        .take(500)
        .collect();
    list.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    Ok(Json(json!({ "receipts": list })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/stock/assemblies", get(list_assemblies).post(post_assembly))
        .route("/api/companies/{cid}/stock/assemblies/{id}", get(get_assembly))
        .route("/api/companies/{cid}/stock/assemblies/{id}/cancel", post(post_cancel_assembly))
        .route("/api/companies/{cid}/stock/landed-costs", get(list_landed).post(post_landed))
        .route("/api/companies/{cid}/stock/landed-costs/expenses", get(landed_expenses))
        .route("/api/companies/{cid}/stock/landed-costs/{id}", get(get_landed))
        .route("/api/companies/{cid}/stock/landed-costs/{id}/cancel", post(post_cancel_landed))
        .route("/api/companies/{cid}/stock/receipts", get(receipts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn an_item_never_carries_its_own_cost() {
        let [board, desk, office] = [1, 2, 3].map(Uuid::from_u128);
        let order = |n: u128, day: &str, kind: &str, item: Uuid, part: Uuid| Stored {
            id: Uuid::from_u128(n),
            number: String::new(),
            status: "done".into(),
            doc: AssemblyDoc {
                kind: kind.into(),
                item_id: item,
                quantity: Decimal::ONE,
                date: day.into(),
                components: vec![AssemblyLine { item_id: part, quantity: Decimal::ONE, ..Default::default() }],
                ..Default::default()
            },
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let kept = |list: Vec<Stored<AssemblyDoc>>| carrying(list).iter().map(|a| a.id.as_u128()).collect::<Vec<_>>();
        // 14 makes a board out of an office, which has desks made of boards in it.
        let list = |day: &str| {
            vec![
                order(14, day, "assembly", board, office),
                order(12, "2026-03-02", "assembly", office, desk),
                order(11, "2026-03-01", "assembly", desk, board),
                order(13, "2026-03-03", "disassembly", desk, board),
                order(15, "2026-03-05", "assembly", desk, board),
            ]
        };
        assert_eq!(kept(list("2026-03-04")), [11, 12, 15], "the order that closes the circle carries nothing");
        assert_eq!(kept(list("2026-02-01")), [14, 11, 15], "dated before the others it carries, and 12 closes it");
    }

    #[test]
    fn small_freight_charges_never_make_a_share_negative() {
        let equal = shares(d("5"), &[Decimal::ONE; 200]);
        assert_eq!(equal.iter().sum::<Decimal>(), d("5"));
        assert_eq!(equal.iter().filter(|x| **x == d("0.03")).count(), 100);
        assert!(equal.iter().all(|n| [d("0.02"), d("0.03")].contains(n)));
        let small = shares(d("0.01"), &[d("0"), d("1"), d("1"), d("1")]);
        assert_eq!(small, vec![d("0"), d("0.01"), d("0"), d("0")]);
        let large = shares(d("1000000000000"), &[d("1000000000000000000"); 3]);
        assert_eq!(large.iter().sum::<Decimal>(), d("1000000000000"));
    }

    #[test]
    fn shares_add_up_and_follow_the_weights() {
        assert_eq!(shares(d("100"), &[d("1"), d("1"), d("1")]), vec![d("33.34"), d("33.33"), d("33.33")]);
        assert_eq!(shares(d("10"), &[d("3"), d("1")]), vec![d("7.50"), d("2.50")]);
        assert_eq!(shares(d("0.05"), &[d("1"), d("2")]), vec![d("0.02"), d("0.03")]);
        assert_eq!(shares(d("5"), &[Decimal::ZERO]), vec![Decimal::ZERO]);
    }
}
