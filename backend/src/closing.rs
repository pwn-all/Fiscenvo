//! The period-close checklist (docs/LEDGER.md "Closing a period"): before the books are closed to a day, the checks
//! the books can answer themselves, the company's own tasks with whom they are for and their status, and a sign-off.
//! Closing from it sets the "close the books" date (`ledger::close_books`); with a check failing or a task open only an
//! owner closes, giving the reason, which is kept with the checklist and in the audit trail.
//!
//! Blocking checks: bank lines not reconciled, draft invoices and purchases waiting for approval dated in the period,
//! payroll runs of its months not approved. To review (shown, not blocking): deliveries not invoiced, balances left on
//! the clearing accounts (1160 marketplaces, 1170 undeposited funds, 3999 migration clearing), negative stock, foreign
//! balances not revalued at the period end, payments still without the exchange rate of their day, VAT and Excise returns of the period not filed.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{self, acct};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "close_periods.data",
    aad: "close_periods",
    select: "SELECT id, data FROM close_periods WHERE company_id = $1",
    update: "UPDATE close_periods SET data = $2, updated_at = now() WHERE id = $1",
}];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Task {
    pub id: Uuid,
    pub title: String,
    /// The member it is for.
    pub assignee: Option<Uuid>,
    /// `open` or `done`.
    pub status: String,
    pub note: Option<String>,
    /// Who marked it done, and when (set by the server).
    pub done_by: Option<String>,
    pub done_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Data {
    tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed_from: Option<String>,
    signed_by: Option<String>,
    signed_at: Option<String>,
    /// Why an owner closed with checks failing or tasks open.
    override_reason: Option<String>,
    /// The sign-offs that ended when the books were reopened, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ended: Vec<SignOff>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct SignOff {
    by: String,
    at: Option<String>,
    override_reason: Option<String>,
}

impl Data {
    /// Takes the sign-off off the checklist and into its history; whether there was one.
    fn end_sign_off(&mut self) -> bool {
        let Some(by) = self.signed_by.take() else { return false };
        let (at, override_reason) = (self.signed_at.take(), self.override_reason.take());
        self.signed_from = None;
        self.ended.push(SignOff { by, at, override_reason });
        true
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/close/{period_end}", get(read).put(update))
        .route("/api/companies/{cid}/close/{period_end}/close", post(close))
}

fn end_of(raw: &str) -> AppResult<Date> {
    v::parse_date(raw).filter(|d| (2000..=2100).contains(&d.year())).ok_or_else(AppError::not_found)
}

/// The row a checklist is stored in, and its revision.
type Saved = (Uuid, OffsetDateTime);

async fn load(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, end: Date) -> AppResult<(Option<Saved>, Data)> {
    let row = sqlx::query("SELECT id, data, updated_at FROM close_periods WHERE company_id = $1 AND period_end = $2")
        .bind(ctx.id)
        .bind(end)
        .fetch_optional(db)
        .await?;
    Ok(match row {
        Some(r) => {
            let id: Uuid = r.get("id");
            (
                Some((id, r.get("updated_at"))),
                open_doc(&ctx.dek, "close_periods", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            )
        }
        None => (None, Data::default()),
    })
}

/// `409 close_changed` when the checklist is not the one read: another member's task would be dropped, or a sign-off
/// would cover tasks nobody saw. Without `updated_at` the caller saw one never saved.
fn unchanged(seen: &Option<String>, saved: Option<Saved>) -> AppResult<()> {
    if v::version(seen)? == saved.map(|(_, at)| at) {
        return Ok(());
    }
    Err(AppError::conflict("close_changed", "The checklist changed meanwhile: read it again and send its updated_at"))
}

async fn save(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    saved: Option<Saved>,
    end: Date,
    data: &Data,
) -> AppResult<()> {
    let id = saved.map_or_else(Uuid::now_v7, |(id, _)| id);
    sqlx::query(
        "INSERT INTO close_periods (id, company_id, period_end, data) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id, period_end) DO UPDATE SET data = EXCLUDED.data, \
         updated_at = greatest(now(), close_periods.updated_at + interval '1 microsecond')",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(end)
    .bind(seal_doc(&ctx.dek, "close_periods", id, data))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// One automatic check: how many records fail it, whether that blocks closing, and where to look.
fn item(key: &str, count: usize, blocking: bool, href: String) -> Value {
    json!({ "key": key, "count": count, "ok": count == 0, "blocking": blocking, "href": href })
}

/// The blocking checks run on the signing transaction's own connection, after all earlier writers.
async fn blocking(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    items: &[crate::items::Item],
    from: Date,
    to: Date,
) -> AppResult<Vec<Value>> {
    let c = ctx.id;
    let unmatched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bank_transactions WHERE company_id = $1 AND status = 'unmatched' AND date <= $2 \
         AND voided_at IS NULL",
    )
    .bind(c)
    .bind(to)
    .fetch_one(&mut *db)
    .await?;
    let in_period = |d: Option<Date>| d.is_some_and(|d| from <= d && d <= to);
    let drafts = sqlx::query("SELECT id, kind, status, number, data, imported_cutover, created_at, updated_at FROM invoices WHERE company_id = $1 AND deleted_at IS NULL AND kind <> 'self_billed' AND status = 'draft'")
        .bind(c).fetch_all(&mut *db).await?;
    let (mut draft_count, mut credit_notes, mut by_issue) = (0, 0, true);
    for row in drafts {
        let s = crate::invoices::decode(ctx, &row)?;
        let credit_note = s.kind == "credit_note";
        let dated = in_period(v::parse_date(&s.doc.input.issue_date));
        // Its goods may have left before both dates: issuing it moves the stock on that day.
        let moved = crate::lots::movement_day(&s, items);
        if dated || in_period(moved) || crate::invoices::draft_dates(s).into_iter().any(|d| in_period(Some(d))) {
            draft_count += 1;
            credit_notes += usize::from(credit_note);
            by_issue &= dated;
        }
    }
    let pending = crate::expenses::pending_ids(&mut *db, ctx, from, to).await?.len();
    let payroll: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM payroll_runs WHERE company_id = $1 AND status = 'draft' AND month <= $2 AND month >= $3",
    )
    .bind(c)
    .bind(to)
    .bind(from.replace_day(1).unwrap_or(from))
    .fetch_one(&mut *db)
    .await?;
    let base = format!("/c/{c}");
    // The list shows one kind at a time: the invoices first, the credit notes once only they are left.
    let kind = if draft_count > 0 && draft_count == credit_notes { "&kind=credit_note" } else { "" };
    // Its period is by issue date: left out when a draft is here for the day it posts on.
    let dates = if by_issue { format!("&from={from}&to={to}") } else { String::new() };
    Ok(vec![
        item("bank_unreconciled", unmatched as usize, true, format!("{base}/bank")),
        item("draft_invoices", draft_count, true, format!("{base}/invoices?filter=draft{dates}{kind}")),
        item("purchases_pending_approval", pending, true, format!("{base}/approvals")),
        item("payroll_not_approved", payroll as usize, true, format!("{base}/payroll")),
    ])
}

/// The automatic checks of the period `[from, to]`.
pub async fn checks(st: &AppState, ctx: &CompanyCtx, from: Date, to: Date) -> AppResult<Vec<Value>> {
    let c = ctx.id;
    let items = crate::items::load_items(st, ctx).await?;
    let mut list = blocking(&mut *st.db.acquire().await?, ctx, &items, from, to).await?;
    // The bank page leaves archived accounts out of its list: name those that hold some of the lines.
    let archived = crate::bank::archived_unmatched(st, ctx, to).await?;
    if let Some(bank) = list.iter_mut().find(|c| c["key"] == "bank_unreconciled" && !archived.is_empty()) {
        bank["accounts"] = json!(archived.iter().map(|(_, name, _)| name).collect::<Vec<_>>());
        if bank["count"] == json!(archived.iter().map(|(_, _, lines)| lines).sum::<usize>()) {
            bank["href"] = json!(format!("/c/{c}/bank?account={}", archived[0].0));
        }
    }
    let deliveries = crate::orders::to_invoice(st, ctx).await?["count"].as_u64().unwrap_or(0) as usize;
    // Balances the books hold at the period's end on the accounts that should be clear.
    let books = Box::pin(ledger::Books::load_for_revaluation(st, ctx)).await?;
    let postings = books.postings(ledger::Basis::Accrual);
    let custom = ledger::settings(st, ctx).await?.accounts;
    let undeposited =
        ledger::role_code(&custom, acct::UNDEPOSITED_FUNDS).unwrap_or_else(|| acct::UNDEPOSITED_FUNDS.into());
    let clearing = [acct::MARKETPLACE.to_string(), undeposited, "3999".to_string()];
    let mut balances: HashMap<&str, Decimal> = HashMap::new();
    for p in postings.iter().filter(|p| p.date <= to) {
        for l in p.lines.iter() {
            if let Some(code) = clearing.iter().find(|c| **c == l.account) {
                *balances.entry(code.as_str()).or_default() += l.debit - l.credit;
            }
        }
    }
    let left = balances.values().filter(|b| !b.is_zero()).count();
    let vals = crate::items::valuations_at(st, ctx, &items, Some(to)).await?;
    let negative = vals.values().filter(|v| v.on_hand < Decimal::ZERO).count();
    // Recorded for the units and costs known then; what came in before them later left them another result.
    let write_downs = vals
        .values()
        .flat_map(|v| &v.history)
        .filter(|a| a.kind == crate::items::EventKind::Value && from <= a.date && a.unit_cost != a.value);
    let write_downs = write_downs.count();
    let missing_rates = books.missing_closing_rates(to);
    let unrated = books.payments_without_rate(from, to);
    let unfiled = crate::filings::unfiled_returns(st, ctx, from, to).await?;
    // Purchases of a company not registered for VAT that still claim input tax (Decree-Law Arts. 54, 55(1)).
    let registered = crate::filings::purchase_registration(st, ctx).await?;
    let claimed = if registered(from) && registered(to) {
        0
    } else {
        crate::expenses::load_range(st, ctx, Some(from), Some(to))
            .await?
            .iter()
            .filter(|e| e.data.tax_point().is_some_and(|d| !registered(d)))
            .filter(|e| e.data.parts().iter().any(|p| !p.self_assessed() && !p.claimable_vat_aed().is_zero()))
            .count()
    };
    // Sales documents and bad debts of a day outside the registration whose VAT no return reports (Decree-Law Art. 65(4)).
    let charged = if registered(from) && registered(to) {
        0
    } else {
        let within = |d: Date| from <= d && d <= to;
        crate::invoices::load_all(st, ctx)
            .await?
            .iter()
            .filter(|s| {
                let dated = crate::filings::tax_date(s).is_some_and(within);
                let debts = s.doc.bad_debts().events;
                (dated && crate::invoices::vat_outside_registration(s, &registered))
                    || debts.iter().any(|e| within(e.date) && !registered(e.date) && !e.vat.is_zero())
            })
            .count()
    };
    let base = format!("/c/{c}");
    list.extend([
        item("deliveries_not_invoiced", deliveries, false, format!("{base}/deliveries")),
        item("clearing_balances", left, false, format!("{base}/accounting?tab=reports")),
        item("negative_stock", negative, false, format!("{base}/items")),
        item("write_down_changed", write_downs, false, format!("{base}/items")),
        item("fx_not_revalued", missing_rates, false, format!("{base}/accounting?tab=settings")),
        item("payments_without_rate", unrated, false, format!("{base}/accounting?tab=reports")),
        item("returns_not_filed", unfiled, false, format!("{base}/tax")),
        item("input_vat_not_registered", claimed, false, format!("{base}/expenses")),
        item("output_vat_not_registered", charged, false, format!("{base}/invoices")),
    ]);
    let on_bank = crate::bank::clearing_on_bank_code(st, ctx).await?;
    let mut check = item("clearing_on_bank_code", on_bank.len(), false, format!("{base}/bank"));
    check["accounts"] = json!(on_bank);
    list.push(check);
    if let Some(c) = crate::bank::stripe_comparison(st, ctx, Some(to)).await? {
        let mut check = item("stripe_balance", usize::from(c["ok"] != true), false, format!("{base}/bank"));
        check["comparison"] = c;
        list.push(check);
    }
    let unsigned = crate::bank::not_signed_off(st, ctx, to).await?;
    let mut check = item("reconciliation_not_signed", unsigned.len(), false, format!("{base}/bank"));
    check["accounts"] = json!(unsigned);
    list.push(check);
    // The control accounts against the open documents (docs/STATEMENTS.md "Ageing").
    for (key, payables) in [("receivables_difference", false), ("payables_difference", true)] {
        let buckets = &crate::statements::BUCKETS;
        let aged = crate::statements::aging_of(st, ctx, &books, payables, to, false, buckets).await?;
        let left = &aged["reconciliation"]["difference"];
        let differs = left.as_str().and_then(|d| d.parse::<Decimal>().ok()).is_some_and(|d| !d.is_zero());
        let mut check = item(key, usize::from(differs), false, format!("{base}/accounting?tab=reports"));
        check["amount"] = left.clone();
        list.push(check);
    }
    let form = ctx.profile(&st.db).await?.legal_form;
    if let Some(rate) = reserve_rate(&form) {
        let reports = format!("{base}/accounting?tab=reports");
        if crate::payroll::hidden(st, ctx).await? {
            list.push(item("capital_review", 1, false, reports));
        } else {
            let month = ledger::year_end_month(st, ctx).await?;
            let start = ledger::year_start(to, month);
            let bs = books.balance_sheet(&postings, to, start, ledger::Basis::Accrual);
            let equity = |code: &str| bs.equity.iter().find(|l| l.code == code).map(|l| l.amount).unwrap_or_default();
            let capital = equity(acct::SHARE_CAPITAL);
            // The retained earnings column includes distributions (3200 by default).
            let retained: Decimal = bs
                .equity
                .iter()
                .filter(|l| books.account(&l.code).subtype == "retained_earnings")
                .map(|l| l.amount)
                .sum();
            let loss = -(bs.prior_years_earnings + bs.current_year_earnings + retained);
            if capital > Decimal::ZERO && loss * Decimal::TWO >= capital {
                let key = if form == "llc" { "loss_llc" } else { "loss_jsc" };
                let mut check = item(key, 1, false, reports);
                check["amount"] = json!(crate::calc::round2(loss));
                list.push(check);
            }
            if u8::from(to.month()) == month && to.day() == to.month().length(to.year()) {
                // Use a named equity account so unrelated reserves never satisfy this check.
                let reserves: Vec<_> = custom
                    .iter()
                    .filter(|a| {
                        a.kind == ledger::AccountType::Equity
                            && matches!(
                                v::fold(&a.name).as_str(),
                                "statutory reserve" | "legal reserve" | "احتياطي قانوني" | "الاحتياطي القانوني"
                            )
                    })
                    .map(|a| a.code.as_str())
                    .collect();
                let balance: Decimal = reserves.iter().map(|code| equity(code)).sum();
                let posted: Decimal = postings
                    .iter()
                    .filter(|p| p.source == "journal" && start <= p.date && p.date <= to)
                    .map(|p| {
                        let retained: Decimal = p
                            .lines
                            .iter()
                            .filter(|l| l.account == acct::RETAINED_EARNINGS)
                            .map(|l| l.debit - l.credit)
                            .sum();
                        let credit: Decimal = p
                            .lines
                            .iter()
                            .filter(|l| reserves.contains(&l.account.as_str()))
                            .map(|l| l.credit - l.debit)
                            .sum();
                        // Exclude capital brought forward. A reversal cancels the credit.
                        if retained.is_sign_negative() {
                            credit.min(Decimal::ZERO).max(retained)
                        } else {
                            credit.max(Decimal::ZERO).min(retained)
                        }
                    })
                    .sum();
                let (due, half) = reserve_due(bs.current_year_earnings, rate, capital, balance - posted);
                let remaining = (due - posted.max(Decimal::ZERO)).max(Decimal::ZERO);
                let mut check = item(
                    "statutory_reserve",
                    usize::from(!remaining.is_zero()),
                    false,
                    format!("{base}/accounting?tab=journal"),
                );
                check["amount"] = json!(due);
                if let Some(half) = half {
                    check["half_capital"] = json!(half);
                }
                check["remaining"] = json!(crate::calc::round2(remaining));
                list.push(check);
            }
        }
    }
    Ok(list)
}

/// Federal Decree-Law 32/2021, Arts. 103 and 241. Free zone forms follow their own rules.
fn reserve_rate(form: &str) -> Option<Decimal> {
    match form {
        "llc" => Some(Decimal::new(5, 2)),
        "pjsc" | "private_jsc" => Some(Decimal::new(10, 2)),
        _ => None,
    }
}

/// The year's ordinary allocation, and half the capital when it takes the reserve past that: the partners or the general
/// assembly may then decide to stop, and without their decision the allocation goes on.
fn reserve_due(profit: Decimal, rate: Decimal, capital: Decimal, opening: Decimal) -> (Decimal, Option<Decimal>) {
    let amount = crate::calc::round2(profit.max(Decimal::ZERO) * rate);
    let half = crate::calc::round2(capital / Decimal::TWO);
    (amount, (capital > Decimal::ZERO && opening + amount > half).then_some(half))
}

/// The checklists of the days after `day`, for closing and reopening the books (the caller holds the company).
async fn checklists_after(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    day: Option<Date>,
) -> AppResult<Vec<(Date, Saved, Data)>> {
    let rows = sqlx::query(
        "SELECT id, period_end, data, updated_at FROM close_periods WHERE company_id = $1 \
         AND ($2::date IS NULL OR period_end > $2) ORDER BY period_end",
    )
    .bind(ctx.id)
    .bind(day)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let data = open_doc(&ctx.dek, "close_periods", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok((r.get("period_end"), (id, r.get("updated_at")), data))
        })
        .collect()
}

/// The books are open again after `until`: the sign-offs of the days after it end, since the tasks and the entries they
/// covered may change. Each stays in its checklist's history.
pub(crate) async fn end_sign_offs(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, until: Option<Date>) -> AppResult<()> {
    for (end, saved, mut data) in checklists_after(&mut *tx, ctx, until).await? {
        if data.end_sign_off() {
            save(&mut *tx, ctx, Some(saved), end, &data).await?;
        }
    }
    Ok(())
}

/// `409 sign_off_needed` when closing to `until` outside the checklist would close days that were signed off before they
/// were reopened: they need a new sign-off, which the checklist gives.
pub(crate) async fn ensure_not_signed_before(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    until: Date,
) -> AppResult<()> {
    let closed = crate::filings::books_closed_until(&mut *tx, ctx.id).await?;
    let signed = checklists_after(&mut *tx, ctx, closed)
        .await?
        .into_iter()
        .find(|(end, _, data)| *end <= until && (data.signed_by.is_some() || !data.ended.is_empty()));
    match signed {
        Some((end, ..)) => Err(AppError::conflict(
            "sign_off_needed",
            format!(
                "The checklist of this day was signed off before the books were reopened; close with Accounting → Close, which signs it again: {end}"
            ),
        )),
        None => Ok(()),
    }
}

/// The period a checklist closed to `end` covers (`closed_from`).
async fn period(st: &AppState, ctx: &CompanyCtx, end: Date) -> AppResult<(Date, Option<Date>)> {
    let closed = crate::filings::books_closed_until(&st.db, ctx.id).await?;
    Ok((closed_from(closed, end, ledger::year_end_month(st, ctx).await?), closed))
}

/// After taking the company lock, keep a closed period's signed tasks and override reason intact.
async fn open_period(st: &AppState, db: &mut sqlx::PgConnection, ctx: &CompanyCtx, end: Date) -> AppResult<Date> {
    let closed = crate::filings::books_closed_until(db, ctx.id).await?;
    if closed.is_some_and(|date| date >= end) {
        return Err(AppError::conflict("already_closed", "The books are closed to this day already"));
    }
    Ok(closed_from(closed, end, ledger::year_end_month(st, ctx).await?))
}

/// The first day closing the books to `end` closes: the day after the date they were closed to, or the start of `end`'s
/// financial year (ending in `year_end`) when they never were.
pub fn closed_from(closed: Option<Date>, end: Date, year_end: u8) -> Date {
    closed.and_then(|c| c.next_day()).filter(|d| *d <= end).unwrap_or_else(|| ledger::year_start(end, year_end))
}

fn blocked(checks: &[Value], data: &Data) -> bool {
    checks.iter().any(|c| c["blocking"] == true && c["ok"] == false) || data.tasks.iter().any(|t| t.status != "done")
}

async fn to_json(st: &AppState, ctx: &CompanyCtx, end: Date) -> AppResult<Value> {
    let (from, closed) = period(st, ctx, end).await?;
    let (saved, mut data) = load(&st.db, ctx, end).await?;
    if closed.is_none_or(|c| c < end) {
        data.end_sign_off(); // reopened before sign-offs ended with it
    }
    let from = data.signed_from.as_deref().and_then(v::parse_date).unwrap_or(from);
    let checks = checks(st, ctx, from, end).await?;
    let blocked = blocked(&checks, &data);
    Ok(json!({
        "period_start": from.to_string(), "period_end": end.to_string(),
        "closed": closed.is_some_and(|c| c >= end), "books_closed_until": closed.map(|d| d.to_string()),
        "checks": checks, "tasks": data.tasks, "ready": !blocked,
        "updated_at": saved.map(|(_, at)| rfc3339(at)),
        "signed": data.signed_by.as_ref().map(|by| json!({ "by": by, "at": data.signed_at, "override_reason": data.override_reason })),
        "signed_before": data.ended,
    }))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, end)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    Ok(Json(to_json(&st, &ctx, end_of(&end)?).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TasksIn {
    tasks: Vec<Task>,
    /// The revision read (`unchanged`).
    updated_at: Option<String>,
}

/// Replaces the checklist's own tasks (accountants and above); a task marked done keeps who did it.
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, end)): Path<(Uuid, String)>,
    Input(req): Input<TasksIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let end = end_of(&end)?;
    let mut e = Errors::default();
    if req.tasks.len() > 50 {
        e.add("tasks", "too_long");
    }
    let members: Vec<Uuid> = sqlx::query_scalar("SELECT user_id FROM memberships WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    for (i, t) in req.tasks.iter().enumerate() {
        e.text(&format!("tasks.{i}.title"), t.title.trim(), 1, 200);
        e.opt_text(&format!("tasks.{i}.note"), &t.note, 1000);
        if !["open", "done"].contains(&t.status.as_str()) {
            e.add(format!("tasks.{i}.status"), "invalid");
        }
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // The row's lock: of two members saving at once, the second is refused.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("close_periods:{}:{end}", ctx.id))
        .execute(&mut *tx)
        .await?;
    open_period(&st, &mut tx, &ctx, end).await?;
    let (saved, mut data) = load(&mut *tx, &ctx, end).await?;
    unchanged(&req.updated_at, saved)?;
    let mut e = Errors::default();
    for (i, t) in req.tasks.iter().enumerate() {
        let held = data.tasks.iter().filter(|o| o.id == t.id).filter_map(|o| o.assignee);
        if v::new_refs(t.assignee, held).iter().any(|a| !members.contains(a)) {
            e.add(format!("tasks.{i}.assignee"), "invalid");
        }
    }
    e.finish()?;
    let now = rfc3339(OffsetDateTime::now_utc());
    data.tasks = req
        .tasks
        .into_iter()
        .map(|t| {
            let old = data.tasks.iter().find(|o| o.id == t.id && t.id != Uuid::nil());
            let kept = old.filter(|o| o.status == "done" && t.status == "done");
            Task {
                id: old.map_or_else(Uuid::now_v7, |o| o.id),
                title: t.title.trim().into(),
                done_by: kept
                    .map_or_else(|| (t.status == "done").then(|| ctx.auth.name.clone()), |o| o.done_by.clone()),
                done_at: kept.map_or_else(|| (t.status == "done").then(|| now.clone()), |o| o.done_at.clone()),
                ..t
            }
        })
        .collect();
    save(&mut tx, &ctx, saved, end, &data).await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "ledger.close_checklist_updated",
        json!({ "period_end": end.to_string(), "tasks": data.tasks.len() }),
    )
    .await;
    Ok(Json(to_json(&st, &ctx, end).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CloseIn {
    /// An owner closing with checks failing or tasks open says why.
    reason: Option<String>,
    /// The revision read (`unchanged`).
    updated_at: Option<String>,
}

/// Signs the checklist off and closes the books to its period's end (owners and admins). `409 close_checks_failed`
/// while a blocking check fails or a task is open, unless an owner gives the reason; `409 close_changed` when the tasks
/// are not those read.
async fn close(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, end)): Path<(Uuid, String)>,
    Input(req): Input<CloseIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let end = end_of(&end)?;
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let from = open_period(&st, &mut tx, &ctx, end).await?;
    let (saved, mut data) = load(&mut *tx, &ctx, end).await?;
    unchanged(&req.updated_at, saved)?;
    let items = crate::items::load_items(&st, &ctx).await?;
    let checks = blocking(&mut tx, &ctx, &items, from, end).await?;
    let override_needed = blocked(&checks, &data);
    let reason = req.reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    if override_needed {
        match &reason {
            None => {
                let failing: Vec<&str> =
                    checks.iter().filter(|c| c["ok"] == false).filter_map(|c| c["key"].as_str()).collect();
                return Err(AppError::conflict(
                    "close_checks_failed",
                    format!("Resolve these first, or an owner closes with a reason: {failing:?}"),
                ));
            }
            Some(r) => {
                ctx.require(Role::Owner)?;
                let mut e = Errors::default();
                e.text("reason", r, 3, 500);
                e.finish()?;
            }
        }
    }
    let action = ledger::close_books(&st, &ctx, &mut tx, end).await?;
    data.end_sign_off();
    (data.signed_by, data.signed_at) = (Some(ctx.auth.name.clone()), Some(rfc3339(OffsetDateTime::now_utc())));
    data.signed_from = Some(from.to_string());
    data.override_reason = reason.filter(|_| override_needed);
    save(&mut tx, &ctx, saved, end, &data).await?;
    if let Some((action, details)) = action {
        ctx.audit_tx(&mut tx, action, details).await?;
    }
    let details = json!({ "period_end": end.to_string(), "override": data.override_reason.is_some() });
    ctx.audit_tx(&mut tx, "ledger.close_signed", details).await?;
    tx.commit().await?;
    // The period's audit files and return files, kept in Files (B099).
    let fresh = ctx.refreshed(&st.db).await?;
    crate::return_file::archive_books_or_log(&st, &fresh, from, end).await;
    Ok(Json(to_json(&st, &fresh, end).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    /// A March year end: the first close looks at the whole year from April, a later one from the day after the last.
    #[test]
    fn the_first_close_covers_the_financial_year() {
        let end = date!(2026 - 03 - 31);
        assert_eq!(closed_from(None, end, 3), date!(2025 - 04 - 01));
        assert_eq!(closed_from(None, end, 12), date!(2026 - 01 - 01));
        assert_eq!(closed_from(Some(date!(2025 - 12 - 31)), end, 3), date!(2026 - 01 - 01));
        assert_eq!(closed_from(Some(date!(2026 - 06 - 30)), end, 3), date!(2025 - 04 - 01), "closed already");
    }

    #[test]
    fn a_sign_off_ends_once_and_is_kept() {
        let mut data =
            Data { signed_by: Some("Aisha".into()), signed_from: Some("2026-01-01".into()), ..Default::default() };
        assert!(data.end_sign_off() && !data.end_sign_off());
        assert_eq!((data.signed_by, data.signed_from, data.ended.len()), (None, None, 1));
    }

    #[test]
    fn reserve_limits() {
        let due = |form, profit: i64, opening: i64| {
            reserve_rate(form).map(|r| reserve_due(profit.into(), r, 1000.into(), opening.into()))
        };
        let half = Some(Decimal::from(500));
        assert_eq!(due("llc", 1000, 0), Some((50.into(), None)));
        assert_eq!(
            due("llc", 1000, 450),
            Some((50.into(), None)),
            "just reaches half the capital: nothing to stop yet"
        );
        assert_eq!(due("llc", 1000, 480), Some((50.into(), half)));
        assert_eq!(due("llc", 1000, 500), Some((50.into(), half)), "no decision to stop is assumed");
        assert_eq!(due("pjsc", 1000, 0), Some((100.into(), None)));
        assert_eq!(due("private_jsc", 1000, 490), Some((100.into(), half)));
        assert_eq!(due("llc", -10, 0), Some((0.into(), None)));
        assert_eq!(due("free_zone_company", 1000, 0), None);
        let no_capital = reserve_due(1000.into(), Decimal::new(5, 2), Decimal::ZERO, 900.into());
        assert_eq!(no_capital, (50.into(), None));
    }
}
