//! Cumulative limits on a credit note, independent of how its balance is later settled.
//! Arts. 61–64: a cancellation and bad-debt relief cannot both reverse the same output tax.
use super::*;

#[derive(Hash, Eq, PartialEq)]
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
            if crate::excise::moves_goods(s)
                && l.quantity > Decimal::ZERO
                && (l.item_id.is_some() || l.item_type != "S")
            {
                let code = if l.item_id.is_none() { l.hs_code.clone() } else { None };
                *available.entry(Limit::Goods(l.item_id, code, l.unit_code.clone())).or_default() += l.quantity;
            }
        }
        Balance { available, fx: s.doc.fx(), unapplied: Decimal::ZERO }
    }
}

fn references(s: &Stored) -> Vec<Uuid> {
    let Some(c) = s.doc.input.credit_note.as_ref().filter(|_| s.doc.input.credit()) else { return Vec::new() };
    c.original_invoice_id.into_iter().chain(c.references.iter().filter_map(|r| r.invoice_id)).collect()
}

type Balances = HashMap<Uuid, Balance>;

/// Take each category and each returned item in reference order, the original first. Amounts are
/// in each original's currency except the AED VAT cap. Existing notes keep their effect even if
/// an old over-credit exhausted one of the limits.
fn allocate(note: &Stored, balances: &mut Balances) -> bool {
    let ids = references(note);
    let mut request = Balance::of(note);
    for id in ids {
        let Some(sale) = balances.get_mut(&id) else { continue };
        let mut gross = Decimal::ZERO;
        for (key, left) in &mut request.available {
            let Some(room) = sale.available.get_mut(key) else { continue };
            if *left <= Decimal::ZERO || *room <= Decimal::ZERO {
                continue;
            }
            let money = matches!(key, Limit::Net(_) | Limit::Tax);
            let convert = money && sale.fx != request.fx;
            let asked = if convert { round2(*left * request.fx / sale.fx) } else { *left };
            let taken = asked.min(*room);
            *room -= taken;
            if money {
                gross += taken;
            }
            *left = if convert { round2((asked - taken) * sale.fx / request.fx) } else { *left - taken };
        }
        let applied: Decimal = note.doc.payments.iter().filter(|p| p.applied_with == Some(id)).map(|p| p.amount).sum();
        sale.unapplied += (gross - applied).max(Decimal::ZERO);
    }
    request.available.values().all(|v| *v <= Decimal::ZERO)
}

/// Rebuild from immutable issued documents. An application, refund or undo never frees a supply
/// for another credit. Ignore drafts, and do not rewrite historical credits.
fn history(docs: &[Stored], customer: Option<Uuid>) -> Balances {
    let issued = docs.iter().filter(|s| s.issued() && s.doc.input.customer_id == customer);
    let mut balances = issued.clone().filter(|s| !s.doc.input.credit()).map(|s| (s.id, Balance::of(s))).collect();
    let mut notes: Vec<_> = issued.filter(|s| s.doc.input.credit()).collect();
    notes.sort_by_key(|s| (&s.doc.issued_at, s.created_at, s.id));
    for note in notes {
        allocate(note, &mut balances);
    }
    balances
}

/// Called in the issuing transaction for ordinary, self-billed and buyer-issued notes.
pub(super) async fn check(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    let ids = references(s);
    if ids.is_empty() {
        return if s.kind == "credit_note" { crate::retention::check_credit(s, &[]) } else { Ok(()) };
    }
    crate::orders::lock_invoices(tx, ctx, &ids).await?;
    let docs = load_kinds(&mut *tx, ctx, s.kind == "self_billed").await?;
    for id in ids {
        let original = docs.iter().find(|o| o.id == id && o.issued()).ok_or_else(AppError::not_found)?;
        if !original.doc.input.same_principal(&s.doc.input) {
            return Err(AppError::field("credit_note.original_invoice_id", "invalid"));
        }
        ensure_creditable(original)?;
    }
    if s.kind == "credit_note" {
        crate::retention::check_credit(s, &docs)?;
    }
    let mut balances = history(&docs, s.doc.input.customer_id);
    if !allocate(s, &mut balances) {
        return Err(AppError::conflict(
            "credit_exceeds_original",
            "The credit exceeds the remaining amount, VAT or quantity of the referenced invoices",
        ));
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
    let b = history(&docs, s.doc.input.customer_id).remove(&s.id).ok_or_else(AppError::not_found)?;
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
