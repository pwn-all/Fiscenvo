//! Retention on contracts (B151; docs/SALES-ORDERS.md "Retention"): the share of each progress invoice a customer holds
//! back until the work is complete or the defects-liability period ends. Withheld `upfront`, it is a part of the
//! invoice's receivable not yet due (1105, VAT charged on the whole); a release makes it due. Left off an `on_release`
//! tax invoice (its retention lines), it is work certified all the same (1105) and is invoiced with its VAT when
//! released. Either may be written off. The report ages what is held by its due dates; the dashboard reminds of
//! releases due and of on-release retention whose VAT falls due a year after the work (Decree-Law Art. 26(1)(d)).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceInput, Line, RetentionEvent, Stored};
use crate::validate::{self as v, Errors, Input, InputOr};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/invoices/{id}/retention/release", post(release))
        .route("/api/companies/{cid}/invoices/{id}/retention/write-off", post(write_off))
        .route("/api/companies/{cid}/invoices/{id}/retention/{event}", delete(cancel))
        .route("/api/companies/{cid}/reports/retention", get(report))
}

/// What became of an issued invoice's retention, in its currency.
#[derive(Serialize, Debug, Default, Clone, PartialEq)]
pub struct Held {
    pub vat: String,
    pub withheld: Decimal,
    /// Upfront: released by hand; on release: billed by later issued invoices.
    pub released: Decimal,
    pub written_off: Decimal,
    /// Still outstanding, what release drafts are about to bill included.
    pub held: Decimal,
    /// On release: the part of `held` on release drafts, so two never bill it twice.
    pub being_invoiced: Decimal,
    /// The first scheduled release not yet made in full.
    pub due: Option<String>,
    /// On release: the last day its VAT may wait, a year after the work was provided (Decree-Law Art. 26(1)(d)).
    pub vat_by: Option<String>,
}

impl Held {
    /// What another release or write-off may still take.
    fn free(&self) -> Decimal {
        self.held - self.being_invoiced
    }
}

/// Whether a document is dated on or before the end of `as_of`.
fn by(s: &Stored, as_of: Date) -> bool {
    v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d <= as_of)
}

/// What later invoices dated by `as_of` bill of the on-release retention of invoice `id`: issued ones, less what issued
/// credit notes of them give back, and drafts.
fn released_by(docs: &[Stored], id: Uuid, as_of: Date) -> (Decimal, Decimal) {
    let (mut issued, mut drafted) = (Decimal::ZERO, Decimal::ZERO);
    for s in docs.iter().filter(|s| ["invoice", "credit_note"].contains(&s.kind.as_str())) {
        let credit = s.kind == "credit_note";
        if (credit && !s.issued()) || !by(s, as_of) {
            continue;
        }
        let net = released(s, id).0;
        match (credit, s.issued()) {
            (true, _) => issued -= net,
            (false, true) => issued += net,
            (false, false) => drafted += net,
        }
    }
    (issued, drafted)
}

/// What the release lines of `s` bill of invoice `id`'s retention: net, and in AED out of 1105.
fn released(s: &Stored, id: Uuid) -> (Decimal, Decimal) {
    if !s.doc.input.lines.iter().any(|l| l.retention_of == Some(id)) {
        return Default::default();
    }
    let t = s.doc.totals();
    let lines = s.doc.input.lines.iter().zip(&t.lines).filter(|(l, _)| l.retention_of == Some(id));
    lines.fold(Default::default(), |(net, aed), (l, lt)| (net + lt.net, aed + crate::ledger::released_aed(l, lt)))
}

/// The AED 1105 still holds of on-release invoice `o`'s retention: what it left off, less what issued credit notes of it
/// gave back, what issued releases took and what was written off.
fn held_aed(o: &Stored, docs: &[Stored]) -> Decimal {
    let left_off = |s: &Stored| -> Decimal {
        let t = s.doc.totals();
        -s.doc.input.lines.iter().zip(&t.lines).filter(|(l, _)| l.retention).map(|(_, lt)| lt.net_aed).sum::<Decimal>()
    };
    let mut out = left_off(o) - crate::ledger::retention_written_off_aed(o);
    for d in docs.iter().filter(|d| d.issued() && d.id != o.id) {
        let credit = d.kind == "credit_note";
        if credit && d.doc.input.credit_note.as_ref().and_then(|n| n.original_invoice_id) == Some(o.id) {
            out -= left_off(d);
        }
        let aed = released(d, o.id).1;
        out += if credit { aed } else { -aed };
    }
    out
}

/// The last of the lines of `s` releasing invoice `id`'s retention takes what the others leave of `aed` in 1105, so
/// rounding each part of a foreign retention strands nothing there.
fn take_rest(s: &mut Stored, id: Uuid, aed: Decimal) {
    let rest = aed - released(s, id).1;
    let t = s.doc.totals();
    let lines = s.doc.input.lines.iter_mut().zip(&t.lines).filter(|(l, _)| l.retention_of == Some(id));
    if let Some((l, lt)) = lines.last().filter(|_| !rest.is_zero()) {
        l.retention_aed = Some(crate::ledger::released_aed(l, lt) + rest);
    }
}

/// What issued credit notes dated by `as_of` of invoice `id` give back of the retention it left off (their retention
/// lines reverse its VAT-free 1105, `check_credit`).
pub(crate) fn credited(docs: &[Stored], id: Uuid, as_of: Date) -> Decimal {
    let of = |c: &Stored| c.doc.input.credit_note.as_ref().and_then(|n| n.original_invoice_id) == Some(id);
    docs.iter()
        .filter(|c| c.issued() && c.kind == "credit_note" && of(c) && by(c, as_of))
        .map(|c| c.doc.input.retention_withheld(&c.doc.totals()))
        .sum()
}

/// The retention of an issued invoice ([`Held`]), less what credit notes of it gave back; `None` when it holds none.
pub fn state(s: &Stored, docs: &[Stored]) -> Option<Held> {
    state_at(s, docs, Date::MAX)
}

/// [`state`] at the end of `as_of`: releases, write-offs, release invoices and credit notes dated after it left out.
pub fn state_at(s: &Stored, docs: &[Stored], as_of: Date) -> Option<Held> {
    let r = s.doc.input.retention.as_ref().filter(|_| s.issued() && s.kind == "invoice")?;
    let t = s.doc.totals();
    let withheld = s.doc.input.retention_withheld(&t) - credited(docs, s.id, as_of);
    if withheld <= Decimal::ZERO {
        return None;
    }
    let dated = |e: &&RetentionEvent| v::parse_date(&e.date).is_some_and(|d| d <= as_of);
    let sum = |k: &str| {
        s.doc.retention_events.iter().filter(|e| e.kind == k).filter(dated).map(|e| e.amount).sum::<Decimal>()
    };
    let (released, being_invoiced) =
        if r.vat == "upfront" { (sum("release"), Decimal::ZERO) } else { released_by(docs, s.id, as_of) };
    let written_off = sum("write_off");
    let settled = released + written_off;
    let mut share = Decimal::ZERO;
    let due = r
        .schedule
        .iter()
        .find(|d| {
            share += round2(withheld * d.percent / Decimal::ONE_HUNDRED);
            share > settled
        })
        .map(|d| d.date.clone());
    let vat_by = (r.vat == "on_release")
        .then(|| crate::filings::tax_date(s).and_then(|d| crate::sales::add_months(d, 12)))
        .flatten()
        .map(|d| d.to_string());
    let held = withheld - settled;
    Some(Held { vat: r.vat.clone(), withheld, released, written_off, held, being_invoiced, due, vat_by })
}

/// The invoices whose taxed retention, left off them, is still held at the end of `as_of`: no return has its VAT, which
/// the return ending a VAT registration must consider (`filings`, check `retention_vat_undeclared`).
pub(crate) fn untaxed(docs: &[Stored], as_of: Date) -> Vec<Uuid> {
    // Billed later with its date of supply by then: declared in that return all the same.
    let supplied = |s: &&Stored| crate::filings::tax_date(s).is_some_and(|d| d <= as_of);
    let late: Vec<&Stored> =
        docs.iter().filter(|s| s.issued() && s.kind == "invoice" && !by(s, as_of)).filter(supplied).collect();
    let declared = |id: Uuid| -> Decimal {
        let of = |s: &&Stored| -> Decimal {
            let t = s.doc.totals();
            let lines = s.doc.input.lines.iter().zip(&t.lines);
            lines.filter(|(l, _)| l.retention_of == Some(id)).map(|(_, lt)| lt.net).sum()
        };
        late.iter().map(of).sum()
    };
    docs.iter()
        .filter(|s| s.doc.input.lines.iter().any(|l| l.retention && l.tax_category == "S") && by(s, as_of))
        .filter(|s| state_at(s, docs, as_of).is_some_and(|h| h.held > declared(s.id)))
        .map(|s| s.id)
        .collect()
}

/// An issued invoice's JSON with what its retention still holds, net of credit notes and of what later issued invoices
/// bill (`retention_totals`: `withheld`, `held`, `being_invoiced`, `releasable`), so its card offers a release only when
/// the server takes one.
pub fn with_state(mut out: Value, s: &Stored, docs: &[Stored]) -> Value {
    if s.doc.input.retention.is_some() && s.issued() && s.kind == "invoice" {
        let h = state(s, docs).unwrap_or_default();
        out["retention_totals"] = json!({ "withheld": h.withheld.max(Decimal::ZERO), "held": h.held, "being_invoiced": h.being_invoiced,
                    "releasable": h.free() > Decimal::ZERO });
    }
    out
}

/// A withholding line is negative. A release line is positive and identifies its
/// source. Keep each VAT treatment separate, including the exemption reason.
type Parts = std::collections::BTreeMap<(String, Option<String>), Decimal>;

fn add_parts(parts: &mut Parts, s: &Stored, source: Option<Uuid>, sign: Decimal) {
    let matches = |l: &Line| source.map_or(l.retention, |id| l.retention_of == Some(id));
    if !s.doc.input.lines.iter().any(matches) {
        return;
    }
    let totals = s.doc.totals();
    for (l, t) in s.doc.input.lines.iter().zip(&totals.lines).filter(|(l, _)| matches(l)) {
        let key = (l.tax_category.clone(), l.exemption_code.clone());
        *parts.entry(key).or_default() += sign * if l.retention { -t.net } else { t.net };
    }
}

/// A release after the last day of the VAT registration is out of scope whatever the retention was held in (only a
/// Registrant issues a tax invoice, Decree-Law Art. 65(1)): what it takes beyond the retention held out of scope comes
/// off the other categories.
fn spill(parts: &mut Parts) {
    let out_of_scope = |k: &(String, Option<String>)| k.0 == "O";
    let over: Decimal =
        -parts.iter().filter(|(k, v)| out_of_scope(k) && **v < Decimal::ZERO).map(|x| *x.1).sum::<Decimal>();
    if over <= Decimal::ZERO {
        return;
    }
    let mut left = over;
    for (_, v) in parts.iter_mut().filter(|(k, v)| !out_of_scope(k) && **v > Decimal::ZERO) {
        let taken = left.min(*v);
        (*v, left) = (*v - taken, left - taken);
    }
    parts.retain(|k, v| !out_of_scope(k) || *v >= Decimal::ZERO);
    if left > Decimal::ZERO {
        *parts.entry(("O".into(), None)).or_default() -= left;
    }
}

/// With no source, the retention this certificate still holds. With a source,
/// the part of this release invoice that can still be credited back to that source.
fn remaining(o: &Stored, docs: &[Stored], source: Option<Uuid>, skip: Option<Uuid>) -> Parts {
    let mut parts = Parts::new();
    add_parts(&mut parts, o, source, Decimal::ONE);
    for d in docs.iter().filter(|d| Some(d.id) != skip) {
        let credit = d.kind == "credit_note";
        if credit && !d.issued() {
            continue;
        }
        if credit && d.doc.input.credit_note.as_ref().and_then(|n| n.original_invoice_id) == Some(o.id) {
            add_parts(&mut parts, d, source, Decimal::NEGATIVE_ONE);
        }
        if source.is_none() {
            // Release drafts reserve their lines. Only an issued credit restores them.
            add_parts(&mut parts, d, Some(o.id), if credit { Decimal::ONE } else { Decimal::NEGATIVE_ONE });
        }
    }
    if source.is_none() {
        spill(&mut parts);
    }
    parts
}

/// `outside`: a release dated outside the VAT registration.
fn fits(mut available: Parts, s: &Stored, source: Option<Uuid>, outside: bool) -> bool {
    add_parts(&mut available, s, source, Decimal::NEGATIVE_ONE);
    if outside {
        spill(&mut available);
    }
    available.values().all(|amount| *amount >= Decimal::ZERO)
}

/// Checks the retention a document releases when it is issued (in the issuing transaction, the invoices it releases
/// locked): each an issued on-release invoice of the same customer and currency, at most what it still holds. The
/// release lines take that invoice's exchange rate, at which the retention leaves 1105; the last release takes the AED left.
pub async fn check_invoice(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    s: &mut Stored,
) -> AppResult<()> {
    let t = s.doc.totals();
    s.doc.input.check_upfront(&t)?;
    let lines = &s.doc.input.lines;
    if !s.doc.input.retention_withheld(&t).is_zero() || lines.iter().any(|l| l.retention_of.is_some()) {
        let custom = crate::ledger::settings(st, ctx).await?.accounts;
        s.doc.retention_account =
            Some(crate::ledger::role_code_for(&custom, crate::ledger::acct::RETENTION_RECEIVABLE)?);
    }
    if s.kind == "credit_note" {
        return Ok(());
    }
    let lines = &s.doc.input.lines;
    let mut ids: Vec<Uuid> = lines.iter().filter_map(|l| l.retention_of).collect();
    if ids.is_empty() || s.kind != "invoice" {
        return Ok(());
    }
    ids.sort();
    ids.dedup();
    sqlx::query("SELECT id FROM invoices WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    let docs = invoices::load_kinds(&mut *tx, ctx, false).await?;
    let registered = crate::filings::purchase_registration(st, ctx).await?;
    let outside = crate::filings::tax_date(s).is_some_and(|d| !registered(d));
    let mut e = Errors::default();
    for id in &ids {
        let field = s.doc.input.lines.iter().position(|l| l.retention_of == Some(*id)).unwrap_or_default();
        let field = format!("lines.{field}.retention_of");
        let Some(o) = docs.iter().find(|o| o.id == *id) else {
            e.add(field, "invalid");
            continue;
        };
        let held = state(o, &docs).filter(|h| h.vat == "on_release");
        let same_buyer = o.doc.same_customer(&s.doc) && o.doc.input.currency == s.doc.input.currency;
        let Some(h) = held.filter(|_| same_buyer) else {
            e.add(field, "invalid");
            continue;
        };
        let now: Decimal = s
            .doc
            .input
            .lines
            .iter()
            .zip(&t.lines)
            .filter(|(l, _)| l.retention_of == Some(*id))
            .map(|(_, lt)| lt.net)
            .sum();
        let available = remaining(o, &docs, None, Some(s.id));
        if now + h.written_off > available.values().sum::<Decimal>() || !fits(available, s, Some(*id), outside) {
            e.add(field, "out_of_range");
        }
        for l in s.doc.input.lines.iter_mut().filter(|l| l.retention_of == Some(*id)) {
            l.retention_rate = Some(o.doc.fx());
        }
        if now == h.held {
            take_rest(s, *id, held_aed(o, &docs));
        }
    }
    e.finish()
}

/// Checks a credit note when it is issued (B151), the invoices it credits locked:
/// - an invoice withholding retention upfront is credited once that retention is released (`409 retention_held`):
///   what it still holds is not due, so crediting it would leave the customer a credit for money never paid;
/// - its retention lines give back retention its original invoice left off and still holds, at most that;
/// - its release lines (`retention_of`) are those of the release invoice it credits, and put the retention back in
///   1105 at the rate it came in at.
pub(crate) fn check_credit(s: &mut Stored, docs: &[Stored]) -> AppResult<()> {
    let note = s.doc.input.credit_note.clone().unwrap_or_default();
    let mut credits: Vec<Uuid> =
        note.original_invoice_id.into_iter().chain(note.references.iter().filter_map(|r| r.invoice_id)).collect();
    credits.sort();
    credits.dedup();
    let lines = &s.doc.input.lines;
    let back = s.doc.input.retention_withheld(&s.doc.totals());
    let at =
        |f: fn(&Line) -> bool, name: &str| format!("lines.{}.{name}", lines.iter().position(f).unwrap_or_default());
    let (back_field, release_field) =
        (at(|l| l.retention, "retention"), at(|l| l.retention_of.is_some(), "retention_of"));
    let releases = lines.iter().any(|l| l.retention_of.is_some());
    if credits.is_empty() {
        return match (back.is_zero(), releases) {
            (false, _) => Err(AppError::field(back_field, "invalid")),
            (true, true) => Err(AppError::field(release_field, "invalid")),
            (true, false) => Ok(()),
        };
    }
    for id in &credits {
        let held = docs.iter().find(|o| o.id == *id && o.kind == "invoice");
        if held.is_some_and(|o| !o.doc.retention_unreleased(&o.doc.totals(), invoices::today()).is_zero()) {
            return Err(AppError::conflict(
                "retention_held",
                "Release the invoice's retention first (undo a write-off of it to release it): a credit note cannot \
                 credit retention that is not due",
            ));
        }
    }
    if back.is_zero() && !releases {
        return Ok(());
    }
    let original = note.original_invoice_id.and_then(|id| docs.iter().find(|o| o.id == id));
    let mut e = Errors::default();
    if !back.is_zero() {
        match original.and_then(|o| state(o, docs)).filter(|h| h.vat == "on_release") {
            None => e.add(back_field, "invalid"),
            Some(h)
                if back > h.free()
                    || original.is_some_and(|o| !fits(remaining(o, docs, None, None), s, None, false)) =>
            {
                e.add(back_field, "out_of_range")
            }
            Some(_) => {}
        }
    }
    // A release it credits bills retention of these invoices (`retention_of`); their rates take it back into 1105.
    let billed: Vec<Uuid> =
        original.iter().flat_map(|o| o.doc.input.lines.iter().filter_map(|l| l.retention_of)).collect();
    if let Some(o) = original {
        for &id in &billed {
            if s.doc.input.lines.iter().any(|l| l.retention_of == Some(id))
                && !fits(remaining(o, docs, Some(id), None), s, Some(id), false)
            {
                e.add(&release_field, "out_of_range");
                break;
            }
        }
    }
    let mut wrong = false;
    for l in s.doc.input.lines.iter_mut().filter(|l| l.retention_of.is_some()) {
        let from = l.retention_of.filter(|id| billed.contains(id)).and_then(|id| docs.iter().find(|o| o.id == id));
        l.retention_rate = from.map(|o| o.doc.fx());
        wrong |= from.is_none();
    }
    if wrong {
        e.add(release_field, "invalid");
    }
    // The note that gives back all this release billed of an invoice puts back the AED it took.
    if let Some(o) = original {
        for id in billed {
            let given = docs.iter().filter(|d| {
                d.issued()
                    && d.kind == "credit_note"
                    && d.doc.input.credit_note.as_ref().and_then(|n| n.original_invoice_id) == Some(o.id)
            });
            let (net, aed) = given
                .map(|d| released(d, id))
                .fold(released(o, id), |(net, aed), given| (net - given.0, aed - given.1));
            if released(s, id).0 == net {
                take_rest(s, id, aed);
            }
        }
    }
    e.finish()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EventIn {
    /// Default: all that is still held and on no release draft.
    amount: Option<Decimal>,
    /// Upfront releases and write-offs: the day it becomes due or is written off (default today).
    date: Option<String>,
    reason: Option<String>,
}

/// Lock before calculating availability. A competing release must see the event or
/// draft reserved by the winner, even if the source invoice itself did not change.
async fn load(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<(Stored, Held, Vec<Stored>)> {
    let s = invoices::load_in(tx, ctx, id).await?;
    let docs = invoices::load_kinds(&mut *tx, ctx, false).await?;
    let held = state(&s, &docs).ok_or_else(|| AppError::conflict("no_retention", "This invoice holds no retention"))?;
    Ok((s, held, docs))
}

/// Saves the invoice with its retention `event` and the audit entry in `tx`; returns the payment link it retired, for
/// `event_saved` once committed.
async fn save_event(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &mut Stored,
    action: &str,
    event: Uuid,
) -> AppResult<Option<String>> {
    let stale = crate::payments::retire_stale_link(s);
    let details = json!({ "invoice_id": s.id, "event_id": event });
    invoices::save_in(&mut *tx, ctx, &mut [s]).await?;
    ctx.audit_tx(tx, action, details).await?;
    Ok(stale)
}

async fn event_saved(st: &AppState, ctx: &CompanyCtx, s: &mut Stored, stale: Option<String>) {
    crate::payments::switch_off(st, ctx, stale).await;
    invoices::touch_portals(st, ctx, &[s]).await;
}

/// The amount asked (default: all still held), more than nothing and at most what is held, and the event's date: valid,
/// not before the invoice's entry, in open books (`409 period_locked`).
async fn checked(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Stored,
    held: &Held,
    req: &EventIn,
) -> AppResult<(Decimal, Date)> {
    let mut e = Errors::default();
    let amount = round2(req.amount.unwrap_or(held.free()));
    if amount <= Decimal::ZERO || amount > held.free() {
        e.add("amount", "out_of_range");
    } else if let Some(a) = req.amount {
        e.decimal("amount", a, Decimal::ZERO, held.free(), 2);
    }
    let date = match req.date.as_deref() {
        None => Some(invoices::today()),
        Some(d) => v::parse_date(d),
    };
    match date {
        None => e.add("date", "invalid_date"),
        Some(d) if crate::filings::tax_date(s).is_some_and(|t| d < t) => e.add("date", "out_of_range"),
        _ => {}
    }
    e.opt_text("reason", &req.reason, 500);
    e.finish()?;
    let date = date.expect("validated");
    crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
    Ok((amount, date))
}

/// Releases retention: upfront, it becomes due on its date (Dr 1100 / Cr 1105, no VAT: it was charged on the invoice);
/// on release, a draft tax invoice bills it with its VAT, its own supply (`201 { invoice_id }`).
async fn release(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(req): InputOr<EventIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let currency = invoices::load(&st, &ctx, id).await?.doc.input.currency;
    crate::fx::warm(&st, &ctx, &currency, [invoices::today()]).await;
    let mut tx = ctx.begin(&st.db).await?;
    let (mut s, held, docs) = load(&mut tx, &ctx, id).await?;
    if held.vat == "upfront" {
        let (amount, date) = checked(&st, &ctx, &s, &held, &req).await?;
        let eid = Uuid::now_v7();
        let event = RetentionEvent {
            id: eid,
            date: date.to_string(),
            amount,
            kind: "release".into(),
            account: None,
            reason: req.reason,
            aed: None,
        };
        let before = s.doc.bad_debts().events;
        s.doc.retention_events.push(event);
        // Dated before a payment, it makes that payment settle it instead of recovering a bad debt (or the reverse):
        // the return of each day that moves must be open too, as when one is cancelled (Art. 64).
        let after = s.doc.bad_debts().events;
        let moved = |a: &[invoices::BadDebt], b: &[invoices::BadDebt]| {
            a.iter().filter(|e| !b.contains(e)).map(|e| e.date).collect::<Vec<_>>()
        };
        let days = moved(&before, &after).into_iter().chain(moved(&after, &before));
        crate::filings::ensure_unlocked_all(&st.db, ctx.id, days).await?;
        let stale = save_event(&mut tx, &ctx, &mut s, "invoice.retention_released", eid).await?;
        tx.commit().await?;
        event_saved(&st, &ctx, &mut s, stale).await;
        return Ok(Json(with_state(s.to_json(None), &s, &docs)).into_response());
    }
    let mut e = Errors::default();
    let amount = round2(req.amount.unwrap_or(held.free()));
    if amount <= Decimal::ZERO || amount > held.free() {
        e.add("amount", "out_of_range");
    }
    e.finish()?;
    // Outside the VAT registration it charges no VAT: what is due on it belongs to the final return, or a disclosure.
    let mut parts = remaining(&s, &docs, None, None);
    if !crate::filings::purchase_registration(&st, &ctx).await?(invoices::today()) {
        let held: Decimal = parts.values().filter(|v| **v > Decimal::ZERO).sum();
        parts = Parts::from([(("O".into(), None), held)]);
    }
    let input = release_input(&s, amount, parts);
    let inv = invoices::insert_generated(&st, &ctx, &mut tx, input, None).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv, "kind": "invoice", "retention_of": id }))
        .await;
    crate::rules::emit(&st, ctx.id, "invoice", inv, "created", &[], &[]).await;
    Ok((StatusCode::CREATED, Json(json!({ "invoice_id": inv }))).into_response())
}

/// A draft tax invoice for `amount` of an on-release invoice's retention: a line per tax category of its retention
/// lines, in proportion. Dated today, a supply of its own (Decree-Law Art. 26(1)).
fn release_input(s: &Stored, amount: Decimal, mut parts: Parts) -> InvoiceInput {
    let o = &s.doc.input;
    parts.retain(|_, part| *part > Decimal::ZERO);
    let whole: Decimal = parts.values().sum();
    let number = s.number.clone().unwrap_or_default();
    let mut share = crate::calc::running_shares(amount, whole);
    let mut lines = Vec::new();
    for ((tax_category, exemption_code), part) in parts {
        let price = share(part);
        if price > Decimal::ZERO {
            lines.push(Line {
                description: format!("Retention released, tax invoice {number} of {}", o.issue_date),
                item_type: "S".into(),
                quantity: Decimal::ONE,
                unit_code: "C62".into(),
                unit_price: price,
                tax_category,
                exemption_code,
                retention_of: Some(s.id),
                ..Default::default()
            });
        }
    }
    InvoiceInput {
        customer_id: o.customer_id,
        issue_date: invoices::today().to_string(),
        currency: o.currency.clone(),
        transaction_flags: o.transaction_flags.clone(),
        purchase_order: o.purchase_order.clone(),
        buyer_reference: o.buyer_reference.clone(),
        exchange_rate: o.exchange_rate,
        payment_means: o.payment_means.clone(),
        sales_order_id: o.sales_order_id,
        emirate: o.emirate.clone(),
        lines,
        ..Default::default()
    }
}

/// Writes retention off that will never be paid: Dr bad debts (role 6950) / Cr 1105. Upfront retention had its VAT on
/// the invoice: release it first and write the receivable off as a bad debt to claim that VAT back (docs/TAX-FILING.md
/// "Bad debt relief"). On-release retention was never invoiced, so it carries no VAT.
async fn write_off(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EventIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let (mut s, held, docs) = load(&mut tx, &ctx, id).await?;
    let (amount, date) = checked(&st, &ctx, &s, &held, &req).await?;
    crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?;
    let custom = crate::ledger::settings(&st, &ctx).await?.accounts;
    let account = crate::ledger::role_code_for(&custom, crate::ledger::acct::BAD_DEBTS)?;
    let eid = Uuid::now_v7();
    // The write-off that leaves nothing of a retention other invoices released a part of takes the AED left of it.
    let last = held.vat == "on_release" && amount == held.held;
    let aed = last.then(|| held_aed(&s, &docs)).filter(|aed| *aed != round2(amount * s.doc.fx()));
    s.doc.retention_events.push(RetentionEvent {
        id: eid,
        date: date.to_string(),
        amount,
        kind: "write_off".into(),
        account: Some(account),
        reason: req.reason,
        aed,
    });
    let stale = save_event(&mut tx, &ctx, &mut s, "invoice.retention_written_off", eid).await?;
    tx.commit().await?;
    event_saved(&st, &ctx, &mut s, stale).await;
    Ok(Json(with_state(s.to_json(None), &s, &docs)))
}

/// Takes a release or write-off back (entered by mistake), in an open period; on release what is billed stays billed. A
/// release moves no VAT by itself: a filed return leaves it alone, closed books do not.
async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, event)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = invoices::load_in(&mut tx, &ctx, id).await?;
    let e = s.doc.retention_events.iter().find(|e| e.id == event).ok_or_else(AppError::not_found)?;
    let day = v::parse_date(&e.date).unwrap_or(Date::MIN);
    crate::filings::ensure_books_open(&st.db, ctx.id, [day]).await?;
    if e.kind != "release" {
        crate::filings::ensure_unlocked(&st.db, ctx.id, day).await?;
    }
    // What a release made due may be paid already: it stays due rather than leave more paid than owed.
    if e.kind == "release" && s.doc.totals_on(Date::MAX).due < e.amount {
        return Err(AppError::conflict("retention_paid", "Payments already settle what this release made due"));
    }
    let before = s.doc.bad_debts().events;
    s.doc.retention_events.retain(|e| e.id != event);
    let after = s.doc.bad_debts();
    // A later write-off took what the release made due: without it, more is written off (and relieved) than was owed.
    if !after.consistent {
        return Err(AppError::conflict(
            "bad_debt_written_off",
            "A bad debt written off after this release includes what it made due: cancel the write-off first",
        ));
    }
    // A payment it settled may recover a bad debt instead: that recovery's return must be open too (Art. 64).
    let moved = |a: &[crate::invoices::BadDebt], b: &[crate::invoices::BadDebt]| {
        a.iter().filter(|e| !b.contains(e)).map(|e| e.date).collect::<Vec<_>>()
    };
    for day in moved(&before, &after.events).into_iter().chain(moved(&after.events, &before)) {
        crate::filings::ensure_unlocked(&st.db, ctx.id, day).await?;
    }
    let stale = save_event(&mut tx, &ctx, &mut s, "invoice.retention_event_cancelled", event).await?;
    tx.commit().await?;
    event_saved(&st, &ctx, &mut s, stale).await;
    Ok(Json(with_state(s.to_json(None), &s, &invoices::load_all(&st, &ctx).await?)))
}

/// Ageing buckets of what is held, by days past its next due date (`not_due` without one or before it).
const BUCKETS: [(&str, i64); 5] =
    [("not_due", 0), ("1_30", 30), ("31_90", 90), ("91_180", 180), ("over_180", i64::MAX)];

fn bucket(days: i64) -> &'static str {
    BUCKETS.iter().find(|(_, upto)| days <= *upto).map_or("over_180", |b| b.0)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    as_of: Option<String>,
    format: Option<String>,
    /// Released and written off in full too.
    all: bool,
}

/// The retention report: per invoice what is withheld, released, written off and held, its next due date and age, and
/// for on-release retention the last day its VAT may wait; totals in AED by age (CSV, XLSX or PDF with `format`).
async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Response> {
    let as_of = match q.as_of.as_deref() {
        None => invoices::today(),
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("as_of", "invalid_date"))?,
    };
    let docs = invoices::load_all(&st, &ctx).await?;
    let customers = invoices::customer_map(&st, &ctx).await?;
    let mut rows = Vec::new();
    let mut buckets: Vec<(&str, Decimal)> = BUCKETS.iter().map(|b| (b.0, Decimal::ZERO)).collect();
    for s in docs.iter().filter(|s| v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d <= as_of)) {
        let Some(h) = state_at(s, &docs, as_of) else { continue };
        if h.held.is_zero() && !q.all {
            continue;
        }
        let days = h.due.as_deref().and_then(v::parse_date).map_or(0, |d| (as_of - d).whole_days().max(0));
        let held_aed = round2(h.held * s.doc.fx());
        let age = bucket(days);
        if let Some(b) = buckets.iter_mut().find(|b| b.0 == age) {
            b.1 += held_aed;
        }
        rows.push(json!({
            "invoice_id": s.id, "number": s.number, "issue_date": s.doc.input.issue_date,
            "customer_name": s.customer_name(&customers), "sales_order_id": s.doc.input.sales_order_id,
            "vat": h.vat, "currency": s.doc.input.currency, "withheld": h.withheld, "released": h.released,
            "written_off": h.written_off, "held": h.held, "being_invoiced": h.being_invoiced, "held_aed": held_aed,
            "due": h.due, "days_overdue": days, "age": age, "vat_by": h.vat_by,
        }));
    }
    let key = |r: &Value| {
        (r["issue_date"].as_str().unwrap_or("").to_string(), r["number"].as_str().unwrap_or("").to_string())
    };
    rows.sort_by_key(key);
    let total: Decimal = buckets.iter().map(|b| b.1).sum();
    let Some(format) = q.format else {
        let ages: serde_json::Map<String, Value> = buckets.iter().map(|(k, a)| (k.to_string(), json!(a))).collect();
        return Ok(
            Json(json!({ "as_of": as_of.to_string(), "rows": rows, "ages": ages, "total_aed": total })).into_response()
        );
    };
    let header = [
        ("number", "Invoice"),
        ("issue_date", "Date"),
        ("customer_name", "Customer"),
        ("vat", "VAT"),
        ("currency", "Currency"),
        ("withheld", "Withheld"),
        ("released", "Released"),
        ("written_off", "Written off"),
        ("held", "Held"),
        ("being_invoiced", "Being invoiced"),
        ("held_aed", "Held (AED)"),
        ("due", "Due"),
        ("days_overdue", "Days overdue"),
        ("vat_by", "VAT due by (Art. 26)"),
    ];
    let cell = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        x => x.to_string(),
    };
    let table: Vec<Vec<String>> = rows.iter().map(|r| header.iter().map(|(k, _)| cell(&r[*k])).collect()).collect();
    ctx.audit(&st.db, "retention.report_exported", json!({ "format": format })).await;
    crate::io::table(
        &format,
        &format!("retention-{as_of}"),
        "Retention",
        vec![format!("As at {as_of}"), format!("Held (AED): {total}")],
        header.iter().map(|(_, h)| h.to_string()).collect(),
        table,
    )
    .await
}

/// The dashboard's notices (`filings::overview_data`): retention whose scheduled release has come and is still held,
/// and on-release retention whose VAT falls due within 30 days, a year after the work (Art. 26(1)(d)): invoice it.
pub async fn notices(st: &AppState, ctx: &CompanyCtx, today: Date) -> AppResult<Vec<Value>> {
    let docs = invoices::load_all(st, ctx).await?;
    // Outside the VAT registration no tax invoice can bill it any more.
    let taxed = crate::filings::purchase_registration(st, ctx).await?(today);
    let (mut due, mut vat): (Vec<Date>, Vec<Date>) = (Vec::new(), Vec::new());
    for s in &docs {
        let Some(h) = state(s, &docs).filter(|h| h.held > Decimal::ZERO) else { continue };
        due.extend(h.due.as_deref().and_then(v::parse_date).filter(|d| *d <= today));
        let vat_by = h.vat_by.as_deref().filter(|_| taxed).and_then(v::parse_date);
        vat.extend(vat_by.filter(|d| *d <= today + time::Duration::days(30)));
    }
    let href = format!("/c/{}/reports/retention", ctx.id);
    let mut out = Vec::new();
    if let Some(first) = due.iter().min() {
        out.push(json!({ "code": "retention_due", "date": first.to_string(), "n": due.len(), "href": href,
                         "key": format!("retention_due:{first}:{}", due.len()) }));
    }
    if let Some(first) = vat.iter().min() {
        out.push(json!({ "code": "retention_vat_due", "date": first.to_string(), "n": vat.len(), "href": href,
                         "tone": if *first < today { "danger" } else { "warn" },
                         "key": format!("retention_vat_due:{first}:{}", vat.len()) }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_out_of_scope_release_takes_taxed_retention() {
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        let parts =
            |list: &[(&str, &str)]| -> Parts { list.iter().map(|(c, v)| ((c.to_string(), None), d(v))).collect() };
        let spilt = |list: &[(&str, &str)]| {
            let mut p = parts(list);
            spill(&mut p);
            p
        };
        // 10,000 held in S, 4,000 of it released out of scope: 6,000 left.
        assert_eq!(spilt(&[("O", "-4000"), ("S", "10000")]), parts(&[("S", "6000")]));
        // 1,000 held out of scope goes first; the other 500 come off the taxed part.
        assert_eq!(spilt(&[("O", "-500"), ("S", "2000"), ("Z", "300")]), parts(&[("S", "1500"), ("Z", "300")]));
        // More than is held stays visible, so the release is refused.
        assert_eq!(spilt(&[("O", "-10001"), ("S", "10000")]), parts(&[("O", "-1"), ("S", "0")]));
        assert_eq!(spilt(&[("O", "5"), ("S", "10")]), parts(&[("O", "5"), ("S", "10")]));
    }

    #[test]
    fn ages_by_days_past_due() {
        assert_eq!(
            [0, 1, 30, 31, 90, 91, 180, 181].map(bucket),
            ["not_due", "1_30", "1_30", "31_90", "31_90", "91_180", "91_180", "over_180"]
        );
    }
}
