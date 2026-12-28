//! Subscriptions (B154, docs/SALES.md "Subscriptions"): a recurring invoice schedule marked as a subscription keeps its
//! plan and a log of its monthly recurring revenue (MRR, AED excl. VAT): the start (new), each change of plan
//! (expansion or contraction), optionally billed or credited for the rest of the period by days, and the cancellation
//! (churn). `GET /reports/mrr` derives MRR, ARR and those movements month by month from the logs. The customer portal
//! lists the customer's subscriptions.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Duration};
use uuid::Uuid;

use crate::AppState;
use crate::calc::{Adjustment, compute_doc, round2};
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceInput, Line};
use crate::validate::{self as v, Errors};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Subscription {
    /// The plan's name, shown in the report and on the customer portal.
    pub plan: String,
    /// Set by the app: what the subscription's MRR became, and when.
    pub changes: Vec<Change>,
    /// One run only. The date prevents a skipped period's adjustment carrying forward.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<Adjustment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Change {
    pub date: String,
    /// The MRR from this date, in AED excluding VAT.
    pub mrr: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The prorated invoice or credit note it made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<Uuid>,
    /// A mixed change makes both an invoice and a credit note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_id: Option<Uuid>,
    /// The other credit notes of a change that takes back invoices issued at different exchange rates.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub more_credits: Vec<Uuid>,
}

impl Change {
    fn documents(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.document_id.into_iter().chain(self.credit_id).chain(self.more_credits.iter().copied())
    }
}

impl Subscription {
    pub(crate) fn adjustments_on(&self, date: Date) -> &[Adjustment] {
        if self.pending_on.as_deref().and_then(v::parse_date) == Some(date) { &self.pending } else { &[] }
    }

    /// Whether a difference still waits for an invoice of the schedule whose next run is `next`: one of a period that was
    /// skipped is not billed any more.
    pub(crate) fn waits(&self, next: Option<Date>) -> bool {
        let on = self.pending_on.as_deref().and_then(v::parse_date);
        !self.pending.is_empty() && next.is_none_or(|n| on.is_some_and(|d| d >= n))
    }

    /// The day of its last change of price, while it runs.
    pub(crate) fn announced(&self) -> Option<Date> {
        let day = |c: Option<&Change>| c.and_then(|c| v::parse_date(&c.date));
        day(self.changes.last()).filter(|d| self.cancelled_on.is_none() && Some(*d) != day(self.changes.first()))
    }

    /// The MRR on `day`: the last change on or before it.
    pub fn mrr_on(&self, day: Date) -> Decimal {
        self.changes.iter().rfind(|c| v::parse_date(&c.date).is_some_and(|d| d <= day)).map_or(Decimal::ZERO, |c| c.mrr)
    }

    /// Records the MRR from `date`, unless it is what it already is.
    pub fn record(&mut self, date: Date, mrr: Decimal, reason: Option<String>, document_id: Option<Uuid>) {
        if document_id.is_none() && self.changes.last().is_some_and(|c| c.mrr == mrr) {
            return;
        }
        self.changes.push(Change { date: date.to_string(), mrr, reason, document_id, ..Default::default() });
        self.changes.sort_by(|a, b| a.date.cmp(&b.date));
    }
}

/// One run's net in AED as monthly revenue: weekly × 52 / 12, quarterly / 3, yearly / 12, each over its interval.
pub fn monthly(net_aed: Decimal, frequency: &str, interval: u32) -> Decimal {
    let n = Decimal::from(interval.max(1));
    round2(match frequency {
        "weekly" => net_aed * Decimal::from(52) / Decimal::from(12) / n,
        "quarterly" => net_aed / (Decimal::from(3) * n),
        "yearly" => net_aed / (Decimal::from(12) * n),
        _ => net_aed / n,
    })
}

/// The share of a period's price for the days from `from` to its end, both included, by days: 16 of 31 days of a
/// 500 difference is 258.06.
pub fn prorate(amount: Decimal, from: Date, (start, end): (Date, Date)) -> Decimal {
    let all = (end - start).whole_days() + 1;
    let left = (end - from).whole_days() + 1;
    if all <= 0 || left <= 0 {
        return round2(Decimal::ZERO);
    }
    round2(amount * Decimal::from(left.min(all)) / Decimal::from(all))
}

/// A template's net per run in its currency and in AED.
pub fn net(t: &InvoiceInput) -> (Decimal, Decimal) {
    let fx = if t.currency == "AED" { Decimal::ONE } else { t.exchange_rate.unwrap_or(Decimal::ONE) };
    let totals = crate::calc::compute_doc(&t.lines, &t.adjustments, &[], fx);
    (totals.tax_exclusive, round2(totals.tax_exclusive * fx))
}

/// The month movements of MRR (new, expansion, contraction, churn) from each subscription's log.
#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Month {
    pub month: String,
    pub mrr: Decimal,
    pub arr: Decimal,
    pub new: Decimal,
    pub expansion: Decimal,
    pub contraction: Decimal,
    pub churn: Decimal,
    pub active: usize,
}

pub fn months(subs: &[&Subscription], from: Date, to: Date) -> Vec<Month> {
    let mut out = Vec::new();
    let mut m = from.replace_day(1).unwrap_or(from);
    while m <= to {
        let (start, end) = crate::payroll::month_bounds(m);
        let mut row = Month { month: start.to_string()[..7].to_string(), ..Default::default() };
        for s in subs {
            let mut before = s.mrr_on(start - Duration::DAY);
            for c in s.changes.iter().filter(|c| v::parse_date(&c.date).is_some_and(|d| start <= d && d <= end)) {
                match (before.is_zero(), c.mrr.is_zero()) {
                    (true, false) => row.new += c.mrr,
                    (false, true) => row.churn += before,
                    _ if c.mrr > before => row.expansion += c.mrr - before,
                    _ => row.contraction += before - c.mrr,
                }
                before = c.mrr;
            }
            let now = s.mrr_on(end);
            row.mrr += now;
            row.active += usize::from(!now.is_zero());
        }
        row.arr = row.mrr * Decimal::from(12);
        out.push(row);
        m = end + Duration::DAY;
    }
    out
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/recurring/{id}/change", post(change))
        .route("/api/companies/{cid}/recurring/{id}/cancel", post(cancel))
        .route("/api/companies/{cid}/reports/mrr", get(report))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChangeIn {
    /// The plan's new lines (prices); the schedule bills them from its next run.
    lines: Vec<Line>,
    plan: Option<String>,
    /// From when (default today).
    date: Option<String>,
    /// Bill (or credit) the difference for the rest of the current period, by days.
    prorate: bool,
    reason: Option<String>,
}

/// Upgrades or downgrades a subscription: its template takes the new lines from its next run, its log the new MRR on
/// `date`; with `prorate`, by VAT category: a period not invoiced yet has its invoice adjusted for the days before
/// `date` (`Subscription::pending`); a period invoiced has the rest of it drafted as an invoice (more) or a credit note
/// of that period's invoice (less), the change of consideration of Decree-Law Art. 61(1)(c).
async fn change(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Edit(req, seen): v::Edit<ChangeIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    if req.prorate {
        crate::sales::warm_recurring(&st, &ctx, id, Some(invoices::today())).await?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    let r = crate::sales::lock_recurring(&mut tx, &ctx, id, "invoice").await?;
    v::check_seen(seen, r.updated_at)?;
    let mut d = r.data.clone();
    let Some(mut sub) = d.subscription.clone().filter(|s| s.cancelled_on.is_none()) else {
        return Err(AppError::conflict("not_subscription", "This schedule is no active subscription"));
    };
    let mut e = Errors::default();
    if req.lines.is_empty() {
        e.add("lines", "required");
    }
    e.opt_text("reason", &req.reason, 500);
    let date = match req.date.as_deref() {
        None => invoices::today(),
        Some(x) => v::parse_date(x).unwrap_or_else(|| {
            e.add("date", "invalid_date");
            invoices::today()
        }),
    };
    let ended = d.service_end().is_some_and(|end| date >= end);
    if v::parse_date(&d.start_date).is_some_and(|s| date < s) || (ended && !req.prorate) {
        e.add("date", "out_of_range");
    }
    e.finish()?;
    d.template.lines = req.lines;
    if let Some(p) = req.plan.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()) {
        sub.plan = p;
    }
    // The schedule's own checks (the template follows the invoice rules), the log kept as it is.
    d.subscription = Some(sub.clone());
    let mut d = crate::sales::checked_invoice_schedule(&st, &ctx, d).await?;
    let mrr = monthly(net(&d.template).1, &d.frequency, d.interval);
    // The next invoice bills the new prices whole: without proration no change starts after it.
    if !req.prorate && r.next_run.is_some_and(|next| date > next) {
        return Err(AppError::field("date", "beyond_next_period"));
    }
    let mut documents = Vec::new();
    if req.prorate {
        let period = crate::sales::period_of(&d, date).ok_or_else(|| AppError::field("date", "out_of_range"))?;
        if r.next_run.is_some_and(|next| period.0 > next) {
            return Err(AppError::field("date", "beyond_next_period"));
        }
        // The saved template is the baseline only after the most recent plan change.
        if sub.changes.last().is_some_and(|c| v::parse_date(&c.date).is_some_and(|last| date < last)) {
            return Err(AppError::field("date", "out_of_range"));
        }
        let next = r.next_run == Some(period.0);
        let parts = differences(&r.data.template, &d.template, date, period, next);
        if ended {
            return Err(unavailable_period(parts.iter().any(|a| !a.charge)));
        }
        if next {
            if sub.pending_on.as_deref().and_then(v::parse_date) != Some(period.0) {
                sub.pending.clear();
            }
            sub.pending.extend(parts);
            sub.pending_on = (!sub.pending.is_empty()).then(|| period.0.to_string());
            let mut first = d.template.clone();
            first.adjustments.extend_from_slice(&sub.pending);
            invoices::validate(&first)?;
        } else {
            documents = prorated(&st, &mut tx, &ctx, id, (&r.data.template, &d.template, &sub), date, period).await?;
        }
    }
    let document = documents.first().copied();
    sub.record(date, mrr, req.reason, document);
    if let Some((credit, more)) = documents.get(1..).and_then(<[Uuid]>::split_first) {
        let change = sub.changes.iter_mut().rfind(|c| c.document_id == document).expect("recorded change");
        (change.credit_id, change.more_credits) = (Some(*credit), more.to_vec());
    }
    d.subscription = Some(sub);
    for doc in &documents {
        ctx.audit_tx(&mut tx, "invoice.draft_created", json!({ "invoice_id": doc, "recurring_id": id })).await?;
    }
    r.save_subscription(&mut tx, &ctx, &d).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "subscription.changed", json!({ "recurring_id": id, "document_id": document })).await;
    crate::portal::touch(&st, &ctx, d.template.customer_id).await;
    let mut out = crate::sales::recurring_json(&st, &ctx, id).await?;
    out["prorated_document_id"] = json!(document);
    out["prorated_credit_id"] = json!(documents.get(1));
    Ok((StatusCode::OK, Json(out)).into_response())
}

/// How much a change of plan from `old` to `new` moves the net of a run, by VAT category and exemption code.
fn deltas(old: &InvoiceInput, new: &InvoiceInput) -> BTreeMap<(String, Option<String>), Decimal> {
    let mut changes = BTreeMap::<(String, Option<String>), Decimal>::new();
    for (t, sign) in [(old, -Decimal::ONE), (new, Decimal::ONE)] {
        let totals = compute_doc(&t.lines, &t.adjustments, &[], Decimal::ONE);
        for (line, total) in t.lines.iter().zip(totals.lines) {
            *changes.entry((line.tax_category.clone(), line.exemption_code.clone())).or_default() += sign * total.net;
        }
        for (a, total) in t.adjustments.iter().zip(totals.adjustments) {
            let value = if a.charge { total.amount } else { -total.amount };
            *changes.entry((a.tax_category.clone(), a.exemption_code.clone())).or_default() += sign * value;
        }
    }
    changes
}

/// What the lines and adjustments of a change on `date` say: the days of its period they are for.
fn reason(date: Date, (start, end): (Date, Date), next: bool) -> String {
    let days = if next { (date - start).whole_days() } else { (end - date).whole_days() + 1 };
    format!("Plan change on {date} ({days} of {} days)", (end - start).whole_days() + 1)
}

/// VAT Decree-Law Arts. 3, 39, 45 and 61. Keep each supply's treatment, including
/// the old treatment when a line disappears. Round cumulative shares so the
/// category amounts add up to the prorated net even at half a fils.
fn differences(
    old: &InvoiceInput,
    new: &InvoiceInput,
    date: Date,
    period: (Date, Date),
    next: bool,
) -> Vec<Adjustment> {
    let reason = reason(date, period, next);
    let (mut total, mut allocated) = (Decimal::ZERO, Decimal::ZERO);
    let mut parts = Vec::new();
    for ((tax_category, exemption_code), delta) in deltas(old, new) {
        total += delta;
        let rounded = prorate(total, date, period);
        let mut amount = rounded - allocated;
        allocated = rounded;
        // An unbilled run already includes the full new price. Reverse just
        // the excess, using the complement to avoid rounding the share twice.
        if next {
            amount -= delta;
        }
        if !amount.is_zero() {
            parts.push(Adjustment {
                charge: amount > Decimal::ZERO,
                amount: Some(round2(amount.abs())),
                reason: Some(reason.clone()),
                tax_category,
                exemption_code,
                ..Default::default()
            });
        }
    }
    parts
}

/// What a plan's `lines` book their revenue to: each line's income account (its item's when it names none), project and
/// tracking dimensions.
async fn booked(st: &AppState, ctx: &CompanyCtx, lines: &[Line]) -> AppResult<Vec<Line>> {
    let mut lines = lines.to_vec();
    if lines.iter().any(|l| l.item_id.is_some()) {
        let (items, all) = (crate::items::load_items(st, ctx).await?, crate::dimensions::load(st, ctx).await?);
        for l in &mut lines {
            let Some(item) = items.iter().find(|i| Some(i.id) == l.item_id) else { continue };
            l.account = l.account.take().or_else(|| item.data.sales_account.clone());
            crate::dimensions::fill(&all, &mut l.dims, &[&item.data.dims]);
        }
    }
    Ok(lines)
}

/// How much a change of plan from `old` to `new` moves the net of each VAT treatment, account, project and dimensions, the
/// discounts and charges on the whole document shared over its lines as its invoice books them (`InvoiceInput::line_values`):
/// a bare line of them and the difference. Those of a treatment come to its `deltas`.
fn moved(old: &InvoiceInput, new: &InvoiceInput) -> Vec<(Line, Decimal)> {
    let mut out: Vec<(Line, Decimal)> = Vec::new();
    let bare = |l: &Line| Line {
        tax_category: l.tax_category.clone(),
        exemption_code: l.exemption_code.clone(),
        account: l.account.clone(),
        project_id: l.project_id,
        dims: l.dims.clone(),
        ..Default::default()
    };
    for (t, sign) in [(new, Decimal::ONE), (old, Decimal::NEGATIVE_ONE)] {
        let values = t.line_values(&compute_doc(&t.lines, &t.adjustments, &[], Decimal::ONE), Decimal::ONE);
        for (l, value) in t.lines.iter().zip(values).filter(|(l, _)| l.is_supply()) {
            let net = sign * value;
            let same = |x: &Line| {
                (&x.tax_category, &x.exemption_code, &x.account, x.project_id, &x.dims)
                    == (&l.tax_category, &l.exemption_code, &l.account, l.project_id, &l.dims)
            };
            match out.iter_mut().find(|(x, _)| same(x)) {
                Some((_, delta)) => *delta += net,
                None => out.push((bare(l), net)),
            }
        }
    }
    // The roundings, and a retention left off, go with what moved most.
    for ((tax_category, exemption_code), delta) in deltas(old, new) {
        let of = |l: &Line| (&l.tax_category, &l.exemption_code) == (&tax_category, &exemption_code);
        let rest = delta - out.iter().filter(|(l, _)| of(l)).map(|(_, d)| *d).sum::<Decimal>();
        match out.iter_mut().filter(|(l, _)| of(l)).max_by_key(|(_, d)| d.abs()) {
            Some((_, most)) => *most += rest,
            None => out.push((Line { tax_category, exemption_code, ..Default::default() }, rest)),
        }
    }
    out.retain(|(_, delta)| !delta.is_zero());
    out.sort_by(|(a, _), (b, _)| (&a.tax_category, &a.exemption_code).cmp(&(&b.tax_category, &b.exemption_code)));
    out
}

/// The lines of a plan change's documents for the rest of `period` from `date`: what each account, project and dimensions
/// moved, by days (whether up, and the line of its amount). They add up to the prorated net of each treatment
/// ([`differences`]).
fn change_lines(plan: &str, moved: Vec<(Line, Decimal)>, date: Date, period: (Date, Date)) -> Vec<(bool, Line)> {
    let description = format!("{plan} · {}", reason(date, period, false));
    let (mut total, mut allocated) = (Decimal::ZERO, Decimal::ZERO);
    let mut out = Vec::new();
    for (l, delta) in moved {
        total += delta;
        let rounded = prorate(total, date, period);
        let amount = rounded - allocated;
        allocated = rounded;
        if amount.is_zero() {
            continue;
        }
        let line = Line {
            description: description.clone(),
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: amount.abs(),
            ..l
        };
        out.push((amount > Decimal::ZERO, line));
    }
    out
}

fn unavailable_period(credit: bool) -> AppError {
    if credit {
        AppError::conflict("nothing_to_credit", "This period has no eligible issued invoice to credit")
    } else {
        AppError::field("date", "out_of_range")
    }
}

/// The credit notes of a decrease, its lines (`parts`) of quantity one: the period's changes were billed on invoices of
/// their own, so a credit comes off the latest of them first and the period's own invoice last
/// (`invoices::credits::spread`). One note names all invoices at one exchange rate (Executive Regulation Art. 60(1)(g)).
async fn taken_back(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    sub: &Subscription,
    own: &invoices::Stored,
    parts: &[Line],
    (start, end): (Date, Date),
) -> AppResult<Vec<InvoiceInput>> {
    let mut docs = invoices::load_kinds(&mut *tx, ctx, false).await?;
    let made: Vec<Uuid> = sub.changes.iter().flat_map(Change::documents).collect();
    // Credit notes of earlier changes still to be issued hold what they take back.
    let mut order = 0;
    for d in docs.iter_mut().filter(|d| !d.issued() && d.doc.input.credit() && made.contains(&d.id)) {
        order += 1;
        (d.status, d.doc.issued_at) = ("issued".into(), Some(format!("9999-{order:04}")));
    }
    let of_period = |c: &&Change| v::parse_date(&c.date).is_some_and(|d| start <= d && d <= end);
    let billed = |id: &Uuid| {
        docs.iter().any(|d| {
            d.id == *id
                && d.issued()
                && d.kind == "invoice"
                && d.doc.input.customer_id == own.doc.input.customer_id
                && d.doc.input.currency == own.doc.input.currency
        })
    };
    let ids = sub.changes.iter().rev().filter(of_period).filter_map(|c| c.document_id);
    let ids: Vec<Uuid> =
        ids.map(|id| crate::einvoices::last_issued(&docs, id)).filter(billed).chain([own.id]).collect();
    let asked: Vec<(&str, Decimal)> = parts.iter().map(|l| (l.tax_category.as_str(), l.unit_price)).collect();
    let shares = invoices::credits::spread(&docs, own.doc.input.customer_id, &ids, &asked).ok_or_else(|| {
        AppError::conflict(
            "credit_exceeds_period",
            "The issued invoices of this period come to less than this change takes back: issue the invoice of the last \
             change first, or change the plan without billing the difference",
        )
    })?;
    let mut groups: Vec<(Vec<&invoices::Stored>, Vec<Decimal>)> = Vec::new();
    for (id, taken) in shares {
        let Some(doc) = docs.iter().find(|d| d.id == id) else { continue };
        match groups.iter_mut().find(|(g, _)| g[0].doc.fx() == doc.doc.fx()) {
            Some((of, sums)) => {
                of.push(doc);
                sums.iter_mut().zip(taken).for_each(|(sum, t)| *sum += t);
            }
            None => groups.push((vec![doc], taken)),
        }
    }
    let reason = format!("{} · Change of plan for the period starting {start}", sub.plan);
    let note = |(of, amounts): (Vec<&invoices::Stored>, Vec<Decimal>)| {
        let lines = parts.iter().zip(amounts).filter(|(_, x)| !x.is_zero());
        let lines = lines.map(|(l, x)| Line { unit_price: x, ..l.clone() }).collect();
        let mut input =
            invoices::note_input(of[0], false, Some(lines), Some("DL8.61.1.C".into()), Some(reason.clone()));
        if let Some(note) = &mut input.credit_note {
            let others = of[1..].iter().map(|o| invoices::InvoiceRef {
                invoice_id: Some(o.id),
                number: o.original_number().unwrap_or_default(),
                issue_date: o.doc.input.issue_date.clone(),
            });
            note.references = others.collect();
        }
        // What the invoice says of the same supply.
        input.custom_fields = of[0].doc.input.custom_fields.clone();
        input
    };
    Ok(groups.into_iter().map(note).collect())
}

/// Increases and decreases need separate documents (VAT Decree-Law Art. 62).
/// Save both with the plan so a failed credit cannot leave a stray invoice.
async fn prorated(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    (old, t, sub): (&InvoiceInput, &InvoiceInput, &Subscription),
    date: Date,
    period: (Date, Date),
) -> AppResult<Vec<Uuid>> {
    // The same lines at the same prices, booked elsewhere: nothing changes for the customer.
    let sold = |t: &InvoiceInput| -> Vec<_> {
        let of =
            |l: &Line| (l.description.clone(), l.quantity, l.unit_price, l.discount_percent, l.tax_category.clone());
        t.lines.iter().map(of).collect()
    };
    if sold(old) == sold(t) {
        return Ok(Vec::new());
    }
    let was = InvoiceInput { lines: booked(st, ctx, &old.lines).await?, ..old.clone() };
    let will = InvoiceInput { lines: booked(st, ctx, &t.lines).await?, ..t.clone() };
    let parts = change_lines(&sub.plan, moved(&was, &will), date, period);
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    let start = period.0;
    let credit = parts.iter().any(|(up, _)| !up);
    let unavailable = || unavailable_period(credit);
    let invoice = crate::sales::period_invoice(tx, ctx, id, start).await?.ok_or_else(unavailable)?;
    let orig = invoices::load_in(tx, ctx, invoice).await?;
    if (credit && !orig.issued())
        || orig.doc.input.customer_id != t.customer_id
        || orig.doc.input.currency != t.currency
    {
        return Err(unavailable());
    }
    let lines =
        |rises: bool| -> Vec<Line> { parts.iter().filter(|(up, _)| *up == rises).map(|(_, l)| l.clone()).collect() };
    let (more, less) = (lines(true), lines(false));
    let mut inputs = Vec::new();
    if !more.is_empty() {
        inputs.push(InvoiceInput {
            customer_id: t.customer_id,
            issue_date: invoices::today().to_string(),
            currency: t.currency.clone(),
            exchange_rate: t.exchange_rate,
            transaction_flags: t.transaction_flags.clone(),
            // A summary keeps the original supply's date and covered period.
            supply_date: orig.doc.input.supply_date.clone().filter(|_| t.flag(crate::pint_ae::FLAG_SUMMARY)),
            period_start: orig
                .doc
                .input
                .period_start
                .clone()
                .filter(|_| t.transaction_flags.as_bytes().get(3) == Some(&b'1')),
            period_end: orig
                .doc
                .input
                .period_end
                .clone()
                .filter(|_| t.transaction_flags.as_bytes().get(3) == Some(&b'1')),
            payment_means: t.payment_means.clone(),
            // What the schedule's own invoices say of the same supply.
            purchase_order: t.purchase_order.clone(),
            buyer_reference: t.buyer_reference.clone(),
            contract: t.contract.clone(),
            custom_fields: t.custom_fields.clone(),
            emirate: t.emirate.clone(),
            location_id: t.location_id,
            delivery: t.delivery.clone(),
            beneficiary: t.beneficiary.clone(),
            principal_id: t.principal_id,
            einvoice_excluded: t.einvoice_excluded.clone(),
            exclusion_evidence: t.exclusion_evidence.clone(),
            lines: more,
            ..Default::default()
        });
    }
    if !less.is_empty() {
        inputs.extend(taken_back(&mut *tx, ctx, sub, &orig, &less, period).await?);
    }
    let mut documents = Vec::new();
    for input in inputs {
        documents.push(invoices::insert_generated(st, ctx, tx, input, None).await?);
    }
    Ok(documents)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CancelIn {
    /// The first day without the subscription (default today): no run on or after it.
    date: Option<String>,
    reason: Option<String>,
}

/// Cancels a subscription from `date`: the schedule ends the day before, the log records the churn.
async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Edit(req, seen): v::Edit<CancelIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let r = crate::sales::lock_recurring(&mut tx, &ctx, id, "invoice").await?;
    v::check_seen(seen, r.updated_at)?;
    let mut d = r.data.clone();
    let Some(mut sub) = d.subscription.clone().filter(|s| s.cancelled_on.is_none()) else {
        return Err(AppError::conflict("not_subscription", "This schedule is no active subscription"));
    };
    let mut e = Errors::default();
    e.opt_text("reason", &req.reason, 500);
    let date = match req.date.as_deref() {
        None => Some(invoices::today()),
        Some(x) => v::parse_date(x),
    };
    let start = v::parse_date(&d.start_date);
    match date {
        None => e.add("date", "invalid_date"),
        Some(x) if start.is_some_and(|s| x <= s) || d.service_end().is_some_and(|end| x > end) => {
            e.add("date", "out_of_range")
        }
        _ => {}
    }
    e.finish()?;
    let date = date.expect("validated");
    let last = date - Duration::DAY;
    if d.end_date.as_deref().and_then(v::parse_date).is_none_or(|end| end > last) {
        d.end_date = Some(last.to_string());
    }
    sub.cancelled_on = Some(date.to_string());
    sub.cancel_reason = req.reason.clone();
    sub.record(date, Decimal::ZERO, req.reason, None);
    d.subscription = Some(sub);
    r.save_subscription(&mut tx, &ctx, &d).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "subscription.cancelled", json!({ "recurring_id": id })).await;
    crate::portal::touch(&st, &ctx, d.template.customer_id).await;
    Ok(Json(crate::sales::recurring_json(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    /// `YYYY-MM`, default 11 months before `to`.
    from: Option<String>,
    /// `YYYY-MM`, default this month.
    to: Option<String>,
    format: Option<String>,
}

/// MRR and ARR at each month's end and its movements in the month (new, expansion, contraction, churn), from every
/// subscription's log; CSV, XLSX or PDF with `format`.
async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Response> {
    let month = |s: &Option<String>, field: &str| -> AppResult<Option<Date>> {
        match s.as_deref() {
            None => Ok(None),
            Some(m) => {
                v::parse_date(&format!("{m}-01")).map(Some).ok_or_else(|| AppError::field(field, "invalid_date"))
            }
        }
    };
    let to = month(&q.to, "to")?.unwrap_or_else(invoices::today);
    let from = month(&q.from, "from")?.unwrap_or_else(|| crate::expenses::add_months(to, -11));
    if from > to || (to - from).whole_days() > 31 * 60 {
        return Err(AppError::field("from", "out_of_range"));
    }
    let all = crate::sales::subscriptions(&st, &ctx).await?;
    let subs: Vec<&Subscription> = all.iter().map(|p| &p.plan).collect();
    let rows = months(&subs, from, to);
    let Some(format) = q.format else {
        let list: Vec<Value> = all
            .iter()
            .map(|p| {
                let s = &p.plan;
                json!({ "id": p.id, "name": p.name, "plan": s.plan, "mrr": s.mrr_on(invoices::today()),
                                         "ends": p.ends.map(|d| d.to_string()),
                                         "cancelled_on": s.cancelled_on, "changes": s.changes })
            })
            .collect();
        return Ok(Json(json!({ "months": rows, "subscriptions": list })).into_response());
    };
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|m| {
            [m.month.clone()]
                .into_iter()
                .chain([m.mrr, m.arr, m.new, m.expansion, m.contraction, m.churn].map(|d| d.to_string()))
                .chain([m.active.to_string()])
                .collect()
        })
        .collect();
    ctx.audit(&st.db, "subscriptions.report_exported", json!({ "format": format })).await;
    crate::io::table(
        &format,
        &format!("mrr-{}", to.to_string().get(..7).unwrap_or_default()),
        "Subscriptions: MRR and ARR",
        vec!["AED, excluding VAT".into()],
        ["Month", "MRR", "ARR", "New", "Expansion", "Contraction", "Churn", "Active"].map(String::from).to_vec(),
        table,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    #[test]
    fn exempt_changes_keep_their_codes_and_share_rounding() {
        let period = (day("2027-04-01"), day("2027-04-30"));
        let template = |price: &str| InvoiceInput {
            lines: ["DL8.46.1", "DL8.46.2"]
                .into_iter()
                .map(|code| Line {
                    quantity: Decimal::ONE,
                    unit_price: d(price),
                    tax_category: "E".into(),
                    exemption_code: Some(code.into()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let parts = |next| differences(&template("10"), &template("11.01"), day("2027-04-16"), period, next);
        for next in [false, true] {
            let rows = parts(next);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].exemption_code.as_deref(), Some("DL8.46.1"));
            assert_eq!(rows[1].exemption_code.as_deref(), Some("DL8.46.2"));
            assert!(rows.iter().all(|a| a.charge != next && a.tax_category == "E"));
            assert_eq!(rows.iter().filter_map(|a| a.amount).sum::<Decimal>(), d("1.01"));
        }
    }

    /// Two lines go up by 310 and 620: 930 for 16 of 31 days is 480, 160 for the account of the first and 320 for the
    /// second's. One up by 600 and one down by 200 from 16 April are 300 more and 100 less for half the month, not 200
    /// more for the first; with 10% off the whole document 270 more and 90 less.
    #[test]
    fn a_plan_change_goes_to_the_accounts_of_its_lines() {
        let plan = |prices: [(&str, Option<&str>); 3], off: Option<&str>| InvoiceInput {
            lines: prices
                .into_iter()
                .map(|(price, account)| Line {
                    quantity: Decimal::ONE,
                    unit_price: d(price),
                    tax_category: "S".into(),
                    account: account.map(Into::into),
                    ..Default::default()
                })
                .collect(),
            adjustments: off
                .into_iter()
                .map(|p| Adjustment { percent: Some(d(p)), tax_category: "S".into(), ..Default::default() })
                .collect(),
            ..Default::default()
        };
        let of = |a: &str, b: &str, off, date, period| -> Vec<(bool, Option<String>, Decimal)> {
            let old = plan([("1000", Some("4055")), ("1000", None), ("50", Some("4056"))], off);
            let new = plan([(a, Some("4055")), (b, None), ("50", Some("4056"))], off);
            let lines = change_lines("Pro", moved(&old, &new), day(date), period);
            lines.into_iter().map(|(up, l)| (up, l.account, l.unit_price)).collect()
        };
        let october = (day("2026-10-01"), day("2026-10-31"));
        let up = of("1310", "1620", None, "2026-10-16", october);
        assert_eq!(up, [(true, Some("4055".into()), d("160.00")), (true, None, d("320.00"))]);
        let april = (day("2027-04-01"), day("2027-04-30"));
        let both = of("1600", "800", None, "2027-04-16", april);
        assert_eq!(both, [(true, Some("4055".into()), d("300.00")), (false, None, d("100.00"))]);
        let less = of("1600", "800", Some("10"), "2027-04-16", april);
        assert_eq!(less, [(true, Some("4055".into()), d("270.00")), (false, None, d("90.00"))]);
        assert!(of("1000", "1000", Some("10"), "2027-04-16", april).is_empty());
        // 200 off the whole invoice is shared as it is booked: 1,000 and 1,000 are 900 each, 3,000 and 1,000 are 2,850 and
        // 950. Half of the 1,950 and of the 50 more.
        let fixed = |a: &str| {
            let mut t = plan([(a, Some("4055")), ("1000", None), ("0", Some("4056"))], None);
            let amount = Some(d("200"));
            t.adjustments = vec![Adjustment { amount, tax_category: "S".into(), ..Default::default() }];
            t
        };
        let lines = change_lines("Pro", moved(&fixed("1000"), &fixed("3000")), day("2027-04-16"), april);
        let lines: Vec<_> = lines.into_iter().map(|(up, l)| (up, l.account, l.unit_price)).collect();
        assert_eq!(lines, [(true, Some("4055".into()), d("975.00")), (true, None, d("25.00"))]);
    }

    #[test]
    fn an_upgrade_is_prorated_by_days_and_counted_as_expansion_a_cancellation_as_churn() {
        // A 1,000 a month plan from 1 January upgraded to 1,500 on 16 January: 16 of 31 days of 500 is 258.06.
        let jan = (day("2027-01-01"), day("2027-01-31"));
        assert_eq!(prorate(d("500"), day("2027-01-16"), jan), d("258.06"));
        assert_eq!(prorate(d("500"), day("2027-01-01"), jan), d("500.00"), "the first day: the whole period");
        assert_eq!(prorate(d("500"), day("2027-01-31"), jan), d("16.13"), "the last day: one day of 31");
        assert_eq!(prorate(d("-500"), day("2027-01-16"), jan), d("-258.06"), "a downgrade credits");
        let mut s = Subscription { plan: "Pro".into(), ..Default::default() };
        s.record(day("2027-01-01"), d("1000"), None, None);
        s.record(day("2027-01-16"), d("1500"), None, None);
        s.record(day("2027-04-01"), Decimal::ZERO, Some("Moved to a competitor".into()), None);
        let rows = months(&[&s], day("2027-01-01"), day("2027-04-30"));
        let jan = &rows[0];
        assert_eq!((jan.mrr, jan.arr, jan.new, jan.expansion), (d("1500"), d("18000"), d("1000"), d("500")));
        assert_eq!((rows[1].mrr, rows[1].new, rows[1].expansion), (d("1500"), Decimal::ZERO, Decimal::ZERO));
        let apr = &rows[3];
        assert_eq!((apr.mrr, apr.churn, apr.active), (Decimal::ZERO, d("1500"), 0));
        // Monthly revenue of other frequencies: a quarter of 3,000 is 1,000 a month, a week of 120 is 520.
        assert_eq!((monthly(d("3000"), "quarterly", 1), monthly(d("120"), "weekly", 1)), (d("1000.00"), d("520.00")));
        assert_eq!(monthly(d("12000"), "yearly", 1), d("1000.00"));
    }
}
