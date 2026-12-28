//! Cumulative limits on a credit note, independent of how its balance is later settled.
//! Arts. 61–64: a cancellation and bad-debt relief cannot both reverse the same output tax.
use super::*;

#[derive(Clone, Hash, Eq, PartialEq)]
enum Limit {
    Net(String),
    Tax,
    VatAed(String),
    Goods(Option<Uuid>, Option<String>, String),
    Release(Uuid),
}

#[derive(Default)]
struct Balance {
    available: HashMap<Limit, Decimal>,
    fx: Decimal,
    unapplied: Decimal,
}

impl Balance {
    fn of(s: &Stored) -> Self {
        let t = s.doc.totals();
        let mut available = HashMap::new();
        for b in t.breakdown {
            available.insert(Limit::Net(b.category), b.taxable);
        }
        available.insert(Limit::Tax, t.tax_total);
        available.insert(Limit::VatAed("S".into()), t.tax_total_aed);
        available.insert(Limit::VatAed(calc::MARGIN.into()), t.margin_vat_aed);
        for (l, lt) in s.doc.input.lines.iter().zip(t.lines) {
            if let Some(from) = l.retention_of {
                *available.entry(Limit::Release(from)).or_default() += lt.net;
            }
            // A fixed asset sold comes back by value, once credits reach its proceeds (`ledger::sell_assets`).
            if crate::excise::moves_goods(s)
                && l.quantity > Decimal::ZERO
                && l.asset_id.is_none()
                && !l.summary
                && (l.item_id.is_some() || l.item_type != "S")
            {
                let code = if l.item_id.is_none() { l.hs_code.clone() } else { None };
                *available.entry(Limit::Goods(l.item_id, code, l.unit_code.clone())).or_default() += l.quantity;
            }
        }
        Balance { available, fx: s.doc.fx(), unapplied: Decimal::ZERO }
    }
}

/// Remaining value of the supply, not the unpaid balance, with what its debit notes added. Payment does not change it.
fn supply(balances: &Balances, id: &Uuid, debits: &Debits) -> (Decimal, Decimal) {
    let (mut aed, mut vat) = (Decimal::ZERO, Decimal::ZERO);
    for b in with_debits(id, debits).filter_map(|id| balances.get(&id)) {
        let net: Decimal = b.available.iter().filter(|(k, _)| matches!(k, Limit::Net(_))).map(|(_, v)| *v).sum();
        aed += round2(net * b.fx);
        vat += b.available.get(&Limit::VatAed("S".into())).copied().unwrap_or_default();
    }
    (aed, vat)
}

/// Invoice → the debit notes raising its consideration (Decree-Law Arts. 61-62): a credit of the supply may take that
/// back too, after the invoice itself.
type Debits = HashMap<Uuid, Vec<Uuid>>;

fn debit_notes(docs: &[Stored]) -> Debits {
    let mut out = Debits::new();
    for d in docs.iter().filter(|d| d.issued() && d.kind == "invoice") {
        if let Some(original) = d.doc.input.debit_note.as_ref().and_then(|n| n.original_invoice_id) {
            out.entry(original).or_default().push(d.id);
        }
    }
    out
}

fn with_debits<'a>(id: &Uuid, debits: &'a Debits) -> impl Iterator<Item = Uuid> + 'a {
    std::iter::once(*id).chain(debits.get(id).into_iter().flatten().copied())
}

/// Naming a local invoice without its ID must still check its credit and bad-debt limits.
/// A buyer-issued invoice has the buyer's number on the document, not our internal suffix.
pub(super) async fn resolve_number(st: &AppState, ctx: &CompanyCtx, input: &mut InvoiceInput) -> AppResult<()> {
    let Some(c) = input.credit_note.as_mut().filter(|c| c.original_invoice_id.is_none()) else { return Ok(()) };
    let Some(n) = c.original_number.as_deref() else { return Ok(()) };
    let docs = load_kinds(&st.db, ctx, input.kind == "self_billed").await?;
    c.original_invoice_id = docs
        .iter()
        .find(|o| {
            o.issued()
                && !o.doc.input.credit()
                && o.doc.input.customer_id == input.customer_id
                && o.original_number().as_deref() == Some(n.trim())
        })
        .map(|o| o.id);
    Ok(())
}

/// Bound the frozen amounts in a portable document before restoring them.
pub(crate) fn restored_values(doc: &InvoiceDoc) -> AppResult<()> {
    let i = &doc.input;
    let money = |v: Decimal| v >= Decimal::ZERO && v.scale() <= 2;
    if let Some(c) = i.credit_note.as_ref().filter(|c| !c.values.is_empty())
        && (!i.credit()
            || c.values.len() != 1 + c.references.len()
            || c.values.iter().any(|v| {
                !money(v.before_aed) || !money(v.corrected_aed) || !money(v.vat_aed) || v.corrected_aed > v.before_aed
            }))
    {
        return Err(AppError::field("credit_note.values", "invalid"));
    }
    if let Some(vat) = doc.credited_vat {
        let own = calc::compute_doc(&i.lines, &i.adjustments, &[], doc.fx());
        let standard = own.breakdown.iter().any(|b| b.category == "S");
        if !(i.credit() || i.certificate.is_some())
            || !standard
            || !money(vat)
            || (vat - own.tax_total).abs() > ROUNDING
        {
            return Err(AppError::field("credited_vat", "invalid"));
        }
    }
    for (index, l) in i.lines.iter().enumerate() {
        if let Some(cost) = l.margin_cost
            && (!i.margin() || i.credit() || !money(cost) || cost > Decimal::from(1_000_000_000_000_000_000u64))
        {
            return Err(AppError::field(format!("lines.{index}.margin_cost"), "invalid"));
        }
        if l.margin_credit.is_empty() {
            continue;
        }
        let invalid = || AppError::field(format!("lines.{index}.margin_credit"), "invalid");
        let Some(c) = i.credit_note.as_ref().filter(|_| i.credit() && i.margin()) else { return Err(invalid()) };
        let mut units = Decimal::ZERO;
        let mut net = Decimal::ZERO;
        let max = round2(l.quantity * l.unit_price);
        for p in &l.margin_credit {
            if (Some(p.sale) != c.original_invoice_id && !c.references.iter().any(|r| r.invoice_id == Some(p.sale)))
                || p.index >= 500
                || !money(p.amount)
                || p.amount > max
                || p.qty < Decimal::ZERO
                || p.qty > l.quantity
                || p.qty.scale() > 4
                || !money(p.vat)
                || p.vat > p.amount
                || !money(p.vat_aed)
                || p.vat_aed > round2(p.amount * doc.fx()) + Decimal::new(1, 2)
            {
                return Err(invalid());
            }
            units += p.qty;
            net += p.amount;
        }
        let expected = if goods_move(&i.kind, i) { l.quantity } else { Decimal::ZERO };
        if units != expected || net != max - round2(max * l.discount_percent.unwrap_or_default() / Decimal::ONE_HUNDRED)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn external_value(s: &mut Stored) -> AppResult<()> {
    let Some(c) = s.doc.input.credit_note.as_ref() else { return Ok(()) };
    if !s.doc.input.credit()
        || s.doc.raised_by_buyer.is_some()
        || c.original_number.is_none()
        || s.doc.type_code.as_deref() == Some("81")
    {
        return Ok(());
    }
    let previous = c.previous_aed.ok_or_else(|| AppError::field("credit_note.previous_aed", "required"))?;
    let t = s.doc.totals();
    let corrected = previous - round2(t.tax_exclusive * s.doc.fx());
    if corrected < Decimal::ZERO {
        return Err(AppError::field("credit_note.previous_aed", "out_of_range"));
    }
    if let Some(c) = &mut s.doc.input.credit_note {
        c.values = vec![CreditValue {
            before_aed: round2(previous),
            corrected_aed: round2(corrected),
            vat_aed: t.tax_total_aed,
        }];
    }
    Ok(())
}

pub(crate) fn references(s: &Stored) -> Vec<Uuid> {
    let Some(c) = s.doc.input.credit_note.as_ref().filter(|_| s.doc.input.credit()) else { return Vec::new() };
    c.original_invoice_id.into_iter().chain(c.references.iter().filter_map(|r| r.invoice_id)).collect()
}

type Balances = HashMap<Uuid, Balance>;

/// How far a note's VAT may be from 5% of its net: the rounding PINT AE accepts (aligned-ibrp-s-09).
pub(crate) const ROUNDING: Decimal = Decimal::from_parts(2, 0, 0, false, 2);

/// The VAT a note takes of the VAT `left` on what it credits: its `own` 5%, unless the VAT then left would be more than
/// a fils away from `after`, the 5% of the net it leaves. The note that leaves no net (`last`) takes all of it.
fn vat_share(own: Decimal, left: Decimal, after: Decimal, last: bool) -> Decimal {
    let fils = if last { Decimal::ZERO } else { Decimal::new(1, 2) };
    let drift = left - own - after;
    own + drift - drift.clamp(-fils.min(after), fils)
}

/// VAT is rounded per document (Executive Regulation Art. 61), so the notes of an invoice credited in parts can round to
/// a fils more or less than its VAT: 21.00 with 1.05 credited as 10.50 + 0.53 twice. Each note takes what keeps the
/// rest right (`vat_share`), and the last what is left. A note the buyer raised keeps the figures it was raised with.
fn settle_vat(note: &mut Stored, balances: &Balances, debits: &Debits) {
    if note.doc.raised_by_buyer.is_some() {
        return;
    }
    note.doc.credited_vat = None;
    let (t, fx) = (note.doc.totals(), note.doc.fx());
    let net = t.breakdown.iter().find(|b| b.category == "S").map_or(Decimal::ZERO, |b| b.taxable);
    if net <= Decimal::ZERO {
        return;
    }
    let mut ids: Vec<Uuid> = references(note).iter().flat_map(|id| with_debits(id, debits)).collect();
    ids.sort();
    ids.dedup();
    let sales: Vec<&Balance> = ids.iter().filter_map(|id| balances.get(id)).collect();
    if sales.iter().any(|b| b.fx != fx) {
        return;
    }
    let left = |limit: Limit| -> Decimal {
        sales.iter().filter_map(|b| b.available.get(&limit)).filter(|v| **v > Decimal::ZERO).sum()
    };
    let vat = settled_vat(t.tax_total, net, (left(Limit::Net("S".into())), left(Limit::Tax)));
    if vat != t.tax_total {
        note.doc.credited_vat = Some(vat);
    }
}

/// The VAT a note of `net`, whose lines carry `own`, is issued with when its invoices have `left` net and VAT to credit.
pub(crate) fn settled_vat(own: Decimal, net: Decimal, left: (Decimal, Decimal)) -> Decimal {
    let after = left.0 - net;
    if after < Decimal::ZERO {
        return own; // refused by `allocate`
    }
    let due = round2(after * calc::charged_rate("S") / Decimal::ONE_HUNDRED);
    let vat = round2(vat_share(own, left.1, due, after.is_zero()));
    if vat >= Decimal::ZERO && (vat - own).abs() <= ROUNDING { vat } else { own }
}

/// Take each category and each returned item in reference order, the original first. Amounts are
/// in each original's currency except the AED VAT cap. Existing notes keep their effect even if
/// an old over-credit exhausted one of the limits.
fn allocate(note: &Stored, balances: &mut Balances, debits: &Debits) -> bool {
    let ids: Vec<Uuid> = references(note).iter().flat_map(|id| with_debits(id, debits)).collect();
    let mut request = Balance::of(note);
    let margin: Vec<_> = note.doc.input.lines.iter().flat_map(|l| &l.margin_credit).collect();
    for id in ids {
        let Some(sale) = balances.get_mut(&id) else { continue };
        let mut gross = Decimal::ZERO;
        for (key, left) in &mut request.available {
            // A note out of scope only because both parties are VAT group members (Decree-Law Art. 14(4)) takes back
            // the original's value in whatever category the original was issued.
            let targets: Vec<Limit> = match key {
                Limit::Net(_) if note.doc.intra_group => {
                    sale.available.keys().filter(|k| matches!(k, Limit::Net(_))).cloned().collect()
                }
                _ => vec![key.clone()],
            };
            for target in &targets {
                let Some(room) = sale.available.get_mut(target) else { continue };
                if *left <= Decimal::ZERO || *room <= Decimal::ZERO {
                    continue;
                }
                let money = matches!(key, Limit::Net(_) | Limit::Tax);
                let convert = money && sale.fx != request.fx;
                let asked = if convert { round2(*left * request.fx / sale.fx) } else { *left };
                let cap = if margin.is_empty() {
                    asked
                } else {
                    let by_sale = margin.iter().filter(|p| p.sale == id);
                    match key {
                        Limit::Net(_) => by_sale.map(|p| p.amount).sum(),
                        Limit::VatAed(_) => by_sale.map(|p| p.vat_aed).sum(),
                        _ => asked,
                    }
                };
                let taken = asked.min(*room).min(cap);
                *room -= taken;
                if money {
                    gross += taken;
                }
                *left = if convert { round2((asked - taken) * sale.fx / request.fx) } else { *left - taken };
            }
        }
        let applied: Decimal = note.doc.payments.iter().filter(|p| p.applied_with == Some(id)).map(|p| p.amount).sum();
        sale.unapplied += (gross - applied).max(Decimal::ZERO);
    }
    // The document's VAT is the limit; its AED follows at the invoice's rate, a fils more or less by rounding. The VAT of
    // a note the buyer raised is the buyer's, rounding included.
    let buyer = note.doc.raised_by_buyer.is_some();
    let standard = Limit::VatAed("S".into());
    request.available.iter().all(|(k, v)| {
        *v <= Decimal::ZERO
            || (*k == standard && note.doc.fx() != Decimal::ONE)
            || (buyer && (*k == Limit::Tax || *k == standard) && *v <= ROUNDING)
    })
}

/// Rebuild from immutable issued documents. An application, refund or undo never frees a supply
/// for another credit. Ignore drafts, and do not rewrite historical credits.
fn history(docs: &[Stored], customer: Option<Uuid>, debits: &Debits) -> Balances {
    let issued = docs.iter().filter(|s| s.issued() && s.doc.input.customer_id == customer);
    let mut balances = issued.clone().filter(|s| !s.doc.input.credit()).map(|s| (s.id, Balance::of(s))).collect();
    let mut notes: Vec<_> = issued.filter(|s| s.doc.input.credit()).collect();
    notes.sort_by_key(|s| (&s.doc.issued_at, s.created_at, s.id));
    for note in notes {
        allocate(note, &mut balances, debits);
    }
    balances
}

/// What credit notes left of each invoice issued to `customer` in one VAT category: net and VAT, in its currency.
pub(crate) fn left(docs: &[Stored], customer: Uuid, category: &str) -> HashMap<Uuid, (Decimal, Decimal)> {
    history(docs, Some(customer), &debit_notes(docs))
        .into_iter()
        .map(|(id, b)| {
            let room = |k| b.available.get(&k).copied().unwrap_or_default().max(Decimal::ZERO);
            (id, (room(Limit::Net(category.into())), room(Limit::Tax).min(room(Limit::VatAed("S".into())))))
        })
        .collect()
}

/// Whether credit notes took back the whole consideration of invoice `id`, its debit notes aside.
pub(crate) fn in_full(docs: &[Stored], id: Uuid) -> bool {
    let Some(sale) = docs.iter().find(|s| s.id == id) else { return false };
    docs.iter().any(|n| n.issued() && references(n).contains(&id))
        && history(docs, sale.doc.input.customer_id, &debit_notes(docs))
            .get(&id)
            .is_some_and(|b| b.available.iter().all(|(k, left)| !matches!(k, Limit::Net(_)) || *left <= Decimal::ZERO))
}

/// One original margin line. Reducing the price leaves the purchase cost in place.
/// Returning goods also removes the share of the cost belonging to the returned units.
struct MarginLine<'a> {
    sale: Uuid,
    index: usize,
    line: &'a Line,
    price: Decimal,
    units: Decimal,
    cost: Decimal,
}

impl MarginLine<'_> {
    fn vat(&self) -> Decimal {
        let cost = round2(self.cost * (self.units / self.line.quantity));
        calc::margin_vat(self.price, Decimal::ONE, Some(cost))
    }
}

fn margin_lines<'a>(docs: impl Iterator<Item = &'a Stored>) -> Vec<MarginLine<'a>> {
    let mut lines = Vec::new();
    for s in docs.filter(|s| s.issued() && s.doc.input.margin() && !s.doc.input.credit()) {
        for (index, (line, lt)) in s.doc.input.lines.iter().zip(s.doc.totals().lines).enumerate() {
            if line.quantity > Decimal::ZERO {
                lines.push(MarginLine {
                    sale: s.id,
                    index,
                    line,
                    price: lt.net,
                    units: line.quantity,
                    cost: line
                        .margin_cost
                        .unwrap_or_else(|| round2(line.quantity * line.purchase_price.unwrap_or_default())),
                });
            }
        }
    }
    lines
}

/// References are consumed in the same order as consideration. Prefer the actual item,
/// then its description and position. A single-line invoice can have a renamed adjustment.
fn margin_delta(s: &Stored, lines: &mut [MarginLine<'_>]) -> Option<Vec<Vec<MarginPart>>> {
    let ids = references(s);
    let returned = goods_move(&s.kind, &s.doc.input);
    let fx = s.doc.fx();
    let mut credits = Vec::new();
    for (i, (l, lt)) in s.doc.input.lines.iter().zip(s.doc.totals().lines).enumerate() {
        let mut parts = Vec::new();
        let mut net = lt.net;
        let mut units = if returned { l.quantity } else { Decimal::ZERO };
        for id in &ids {
            let mut candidates: Vec<_> =
                lines.iter_mut().filter(|m| m.sale == *id && m.line.item_id == l.item_id).collect();
            let single = candidates.len() == 1;
            candidates.retain(|m| single || l.item_id.is_some() || m.line.description == l.description);
            candidates.sort_by_key(|m| (m.line.description != l.description, m.index != i, m.index));
            for m in candidates {
                if m.units.is_zero() || (returned && units.is_zero()) || (!returned && net.is_zero()) {
                    continue;
                }
                let qty = units.min(m.units);
                let amount = if returned && qty < units { round2(net * (qty / units)) } else { net }.min(m.price);
                let before = m.vat();
                m.units -= qty;
                m.price -= amount;
                let after = m.vat();
                let vat = before - after;
                if vat < Decimal::ZERO {
                    return None;
                }
                net -= amount;
                units -= qty;
                parts.push(MarginPart {
                    sale: *id,
                    index: m.index,
                    amount,
                    qty,
                    vat,
                    vat_aed: round2(before * fx) - round2(after * fx),
                });
            }
        }
        if net > Decimal::ZERO || units > Decimal::ZERO {
            return None;
        }
        credits.push(parts);
    }
    Some(credits)
}

/// A new note keeps its exact allocations. Reconstruct older ones from the
/// original goods and consideration without changing the note itself.
fn replay_margin(n: &Stored, lines: &mut [MarginLine<'_>]) -> Vec<MarginPart> {
    let parts: Vec<_> = n.doc.input.lines.iter().flat_map(|l| &l.margin_credit).cloned().collect();
    if parts.is_empty() {
        return margin_delta(n, lines).unwrap_or_default().into_iter().flatten().collect();
    }
    for p in &parts {
        if let Some(m) = lines.iter_mut().find(|m| m.sale == p.sale && m.index == p.index) {
            m.price -= p.amount;
            m.units -= p.qty;
        }
    }
    parts
}

#[derive(Default, Clone, Copy)]
pub(crate) struct MarginChange {
    pub qty: Decimal,
    pub price_aed: Decimal,
    pub vat_aed: Decimal,
}

/// Through the reporting date: all credits reduce the price, only cancelled
/// supplies and returns put units back on hand.
pub(crate) fn margin_changes(docs: &[Stored], to: time::Date) -> HashMap<(Uuid, usize), MarginChange> {
    let mut changes = HashMap::new();
    let mut notes: Vec<_> = docs
        .iter()
        .filter(|s| {
            s.issued()
                && s.kind == "credit_note"
                && s.doc.input.margin()
                && crate::filings::tax_date(s).is_some_and(|d| d <= to)
        })
        .collect();
    if notes.is_empty() {
        return changes;
    }
    notes.sort_by_key(|s| (&s.doc.issued_at, s.created_at, s.id));
    let mut lines = margin_lines(docs.iter());
    for note in notes {
        for p in replay_margin(note, &mut lines) {
            let change = changes.entry((p.sale, p.index)).or_insert_with(MarginChange::default);
            change.qty += p.qty;
            change.price_aed += round2(p.amount * note.doc.fx());
            change.vat_aed += p.vat_aed;
        }
    }
    changes
}

/// Apply earlier credits to the corresponding supplies. Keep the tax of existing credits
/// unchanged, including notes written before the allocation was saved.
fn price_margin_credit(s: &mut Stored, docs: &[Stored]) -> AppResult<()> {
    let mut lines = margin_lines(docs.iter().filter(|n| n.doc.input.customer_id == s.doc.input.customer_id));
    let mut prior: Vec<_> = docs
        .iter()
        .filter(|n| {
            n.issued()
                && n.doc.input.credit()
                && n.doc.input.customer_id == s.doc.input.customer_id
                && n.doc.input.margin()
        })
        .collect();
    prior.sort_by_key(|n| (&n.doc.issued_at, n.created_at, n.id));
    for n in prior {
        replay_margin(n, &mut lines);
    }
    let parts = margin_delta(s, &mut lines).ok_or_else(|| {
        AppError::conflict(
            "credit_exceeds_original",
            "Check the credited item, its price and the units still held by the buyer",
        )
    })?;
    for (l, parts) in s.doc.input.lines.iter_mut().zip(parts) {
        l.margin_credit = parts;
    }
    Ok(())
}

/// The VAT a draft note would take as the books stand (`settle_vat`), for the approval rules; issuing settles it under lock.
pub(super) async fn preview(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    if references(s).is_empty() {
        return Ok(());
    }
    let docs = load_kinds(&st.db, ctx, false).await?;
    let debits = debit_notes(&docs);
    settle_vat(s, &history(&docs, s.doc.input.customer_id, &debits), &debits);
    Ok(())
}

/// Called in the issuing transaction for ordinary, self-billed and buyer-issued notes.
pub(super) async fn check(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    let ids = references(s);
    if ids.is_empty() {
        external_value(s)?;
        return if s.kind == "credit_note" { crate::retention::check_credit(s, &[]) } else { Ok(()) };
    }
    crate::orders::lock_invoices(tx, ctx, &ids).await?;
    let mut docs = load_kinds(&mut *tx, ctx, s.kind == "self_billed").await?;
    // Their debit notes are credited with them: locked too, and read again under the lock.
    let more: Vec<Uuid> = {
        let debits = debit_notes(&docs);
        ids.iter().filter_map(|id| debits.get(id)).flatten().filter(|d| !ids.contains(d)).copied().collect()
    };
    if !more.is_empty() {
        crate::orders::lock_invoices(tx, ctx, &more).await?;
        docs = load_kinds(&mut *tx, ctx, s.kind == "self_billed").await?;
    }
    for &id in &ids {
        let original = docs.iter().find(|o| o.id == id && o.issued()).ok_or_else(AppError::not_found)?;
        if !original.doc.input.same_principal(&s.doc.input) {
            return Err(AppError::field("credit_note.original_invoice_id", "invalid"));
        }
        ensure_creditable(original, &s.doc.input)?;
    }
    if s.kind == "credit_note" {
        crate::retention::check_credit(s, &docs)?;
    }
    if s.doc.input.margin() {
        price_margin_credit(s, &docs)?;
    }
    let debits = debit_notes(&docs);
    let mut balances = history(&docs, s.doc.input.customer_id, &debits);
    settle_vat(s, &balances, &debits);
    let before: Vec<_> = ids.iter().map(|id| supply(&balances, id, &debits)).collect();
    if !allocate(s, &mut balances, &debits) {
        return Err(AppError::conflict(
            "credit_exceeds_original",
            "The credit exceeds the remaining amount, VAT or quantity of the referenced invoices",
        ));
    }
    // Freeze the adjusted values under the same row locks as the credit limit. Reprinting this
    // note must not deduct a later one (Executive Regulation Art. 60(1)(e)).
    let vat_aed = s.doc.totals().tax_total_aed;
    if let Some(note) = &mut s.doc.input.credit_note {
        note.values = ids
            .iter()
            .zip(before)
            .map(|(id, (before_aed, tax))| {
                let (corrected_aed, remaining) = supply(&balances, id, &debits);
                CreditValue { before_aed, corrected_aed, vat_aed: tax - remaining }
            })
            .collect();
        // The VAT on the difference is the VAT the note states in AED (IBT-111, its own at the invoice's rate), so a fils
        // of conversion beyond what the invoices have left is in it too, on the last of them.
        let rest = vat_aed - note.values.iter().map(|v| v.vat_aed).sum::<Decimal>();
        if rest > Decimal::ZERO
            && let Some(last) = note.values.last_mut()
        {
            last.vat_aed += rest;
        }
    }
    Ok(())
}

pub(crate) struct Consideration {
    pub open: Decimal,
    pub gross: Decimal,
    pub vat_aed: Decimal,
}

pub(crate) async fn consideration(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    s: &Stored,
) -> AppResult<Consideration> {
    let docs = load_kinds(db, ctx, false).await?;
    let b =
        history(&docs, s.doc.input.customer_id, &debit_notes(&docs)).remove(&s.id).ok_or_else(AppError::not_found)?;
    let mut gross = Decimal::ZERO;
    let mut vat_aed = Decimal::ZERO;
    for (key, amount) in b.available {
        match key {
            Limit::Net(_) | Limit::Tax => gross += amount,
            Limit::VatAed(_) => vat_aed += amount,
            _ => {}
        }
    }
    Ok(Consideration { open: (s.doc.totals().due - b.unapplied).max(Decimal::ZERO), gross, vat_aed })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Units returned one at a time, for every price from 0.05 to 60.00: the notes add up to the sale's VAT, each within
    /// the rounding an e-invoice may have.
    #[test]
    fn notes_for_parts_add_up_to_the_vat_of_the_sale() {
        let five = |net: Decimal| round2(net * calc::charged_rate("S") / Decimal::ONE_HUNDRED);
        for units in 2..=12i64 {
            for price in (5..=6000).step_by(5).map(|c| Decimal::new(c, 2)) {
                let mut net = price * Decimal::from(units);
                let mut left = five(net);
                while net > Decimal::ZERO {
                    net -= price;
                    let vat = vat_share(five(price), left, five(net), net.is_zero());
                    assert!((vat - five(price)).abs() <= ROUNDING && vat >= Decimal::ZERO, "{units} x {price}: {vat}");
                    left -= vat;
                    assert!(left >= Decimal::ZERO, "{units} x {price}: {left} left");
                }
                assert!(left.is_zero(), "{units} x {price}: {left} left");
            }
        }
        // The first of two keeps its own 0.53; the last takes the 0.52 left.
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(vat_share(d("0.53"), d("1.05"), d("0.53"), false), d("0.53"));
        assert_eq!(vat_share(d("0.53"), d("0.52"), d("0"), true), d("0.52"));
    }
}
