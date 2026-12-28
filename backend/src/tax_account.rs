//! The company's account with the FTA (docs/TAX-FILING.md "FTA account"): what each filed return and each submitted
//! voluntary disclosure assessed, the payments, the penalties the FTA charged, and the credits (excess recoverable tax)
//! with their offset and refund deadlines.
//!
//! - A return or disclosure with tax payable is a liability due on its due date; one with a negative payable is a
//!   credit. The FTA offsets credits against payable tax and penalties (Decree-Law 8/2017 Art. 74(2); Tax Procedures
//!   Law Art. 9(3)), oldest credit first; what is neither refunded nor used within five years from the end of the
//!   period it arose in normally lapses (Art. 74(3)), subject to the Tax Procedures Law exceptions below.
//! - Late payment: 14% a year, charged monthly on the tax still unsettled, from the day after the due date and on the
//!   same date of each month after it, a month without that date on the 1st of the next (Cabinet Decision 40/2017 Table 1
//!   item 9 as amended by Cabinet Decision 129/2025 from 14 April 2026, with Cabinet Decision 49/2021; Corporate Tax:
//!   Cabinet Decision 75/2023). The app shows an estimate; what the FTA charged is recorded as a `penalty`.
//!
//! Amounts and FTA references are sealed with the company key (`tax_account_entries.data`). The daily reminders run
//! without it: every write leaves in plaintext what they need, whether a return is settled and until when a credit can
//! be claimed (`mark`), next to the kinds and dates of the tax calendar.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use time::{Date, Month};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::filings::{self, Period};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, mail};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "tax_account_entries.data",
    aad: TABLE,
    select: "SELECT id, data FROM tax_account_entries WHERE company_id = $1 AND data IS NOT NULL",
    update: "UPDATE tax_account_entries SET data = $2 WHERE id = $1",
}];
const TABLE: &str = "tax_account_entries";

pub const KINDS: [&str; 3] = ["vat", "excise", "ct"];
/// Entries a person records; `assessed` is written by filing a return or submitting a disclosure.
const RECORDED: [&str; 7] =
    ["payment", "penalty", "opening", "offset", "refund_requested", "refund_decided", "refund_paid"];

fn day(y: i32, m: Month, d: u8) -> Date {
    Date::from_calendar_date(y, m, d).expect("valid date")
}

/// The day Cabinet Decision 129/2025 changed the VAT and Excise penalties (14% a year for late payment, 1% a month for a
/// voluntary disclosure), and the day Cabinet Decision 49/2021 had changed them before (60 days after 28 April 2021).
pub const RULE_2026: Date = time::macros::date!(2026 - 04 - 14);
pub const RULE_2021: Date = time::macros::date!(2021 - 06 - 28);

/// The first day the 14% a year rule charges a late payment of `kind`: VAT and Excise from 14 April 2026 (Cabinet
/// Decision 129/2025); Corporate Tax from 1 August 2023 (Cabinet Decision 75/2023).
fn monthly_rule_from(kind: &str) -> Date {
    if kind == "ct" { day(2023, Month::August, 1) } else { RULE_2026 }
}

/// Normal offset deadline (VAT Art. 74(3)). A period ending 29 February runs to 28 February.
pub fn expiry(origin_end: Date) -> Date {
    years_after(origin_end, 5)
}

fn years_after(origin_end: Date, years: i32) -> Date {
    let y = origin_end.year() + years;
    Date::from_calendar_date(y, origin_end.month(), origin_end.day())
        .or_else(|_| Date::from_calendar_date(y, origin_end.month(), origin_end.month().length(y)))
        .unwrap_or(Date::MAX) // a date past the calendar (a crafted backup): never lapses
}

/// The monthly dates of a penalty first charged on `first`: the same day of each following month, or the 1st of the
/// month after when a month has no such day (Cabinet Decision 49/2021).
pub fn monthly(first: Date) -> impl Iterator<Item = Date> {
    (0..).map_while(move |k: i32| {
        let index = first.year() * 12 + first.month() as i32 - 1 + k;
        let at = |i: i32, d: u8| -> Option<Date> {
            Date::from_calendar_date(i.div_euclid(12), Month::try_from((i.rem_euclid(12) + 1) as u8).ok()?, d).ok()
        };
        // Past the calendar's end (a crafted date) the dates stop.
        at(index, first.day()).or_else(|| at(index + 1, 1))
    })
}

/// "Each month or part thereof" from `first` up to and including `until`: how many monthly dates fall on or before it.
pub fn months_or_part(first: Date, until: Date) -> u32 {
    if until < first {
        return 0;
    }
    monthly(first).take_while(|d| *d <= until).take(1200).count() as u32
}

/// The late-payment penalty on tax `tax` due on `due`, settled by `settled` (`(date, amount)`, applied in order),
/// charged up to `today`, each charge by the rule in force on its day on what was still unsettled the day before: from
/// `monthly_rule_from` 14% a year, a twelfth on each monthly date from the day after the due date; before, for VAT and
/// Excise (Cabinet Decision 49/2021 Table 1 item 9), 2% on the day after the due date and 4% on each monthly date from
/// a month later (its 300% cap is out of reach before 14 April 2026). `None` for tax due before 28 June 2021 (the 2017
/// schedule, not estimated).
pub fn late_payment(kind: &str, tax: Decimal, due: Date, settled: &[(Date, Decimal)], today: Date) -> Option<Decimal> {
    let first = due.next_day()?;
    if first < RULE_2021 {
        return None;
    }
    let (rate, new_from) = (Decimal::new(14, 2) / Decimal::from(12), monthly_rule_from(kind));
    let mut total = Decimal::ZERO;
    for (k, charge) in monthly(first).take_while(|d| *d <= today).take(1200).enumerate() {
        let paid: Decimal = settled.iter().filter(|(d, _)| *d < charge).map(|(_, a)| *a).sum();
        let unsettled = tax - paid;
        if unsettled <= Decimal::ZERO {
            break;
        }
        total += unsettled * if charge >= new_from { rate } else { Decimal::new(if k == 0 { 2 } else { 4 }, 2) };
    }
    Some(round2(total))
}

// ---------------------------------------------------------------------------
// Entries and the account worked out from them
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub id: Uuid,
    pub kind: String,
    #[serde(serialize_with = "ymd_opt")]
    pub period_start: Option<Date>,
    pub disclosure_id: Option<Uuid>,
    pub entry: String,
    pub amount: Decimal,
    #[serde(serialize_with = "ymd")]
    pub on_date: Date,
    #[serde(serialize_with = "ymd_opt")]
    pub due_on: Option<Date>,
    #[serde(serialize_with = "ymd_opt")]
    pub origin_end: Option<Date>,
    pub refund_id: Option<Uuid>,
    pub reference: Option<String>,
    pub bank_tx_id: Option<Uuid>,
    #[serde(serialize_with = "ymd_opt")]
    pub arose_on: Option<Date>,
    pub authority_decision: bool,
}

const COLUMNS: &str = "id, kind, period_start, disclosure_id, entry, amount::text AS amount, data, on_date, due_on, \
                       origin_end, refund_id, reference, bank_tx_id, arose_on, authority_decision";

/// The part of an entry sealed with the company key.
#[derive(Serialize, Deserialize)]
struct Sealed {
    amount: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
}

/// An entry with its amount: sealed, or still in the old columns (`dek` is not needed then).
fn decode(dek: Option<&[u8; 32]>, r: &sqlx::postgres::PgRow) -> AppResult<Entry> {
    let id: Uuid = r.get("id");
    let sealed = match (r.get::<Option<Vec<u8>>, _>("data"), dek) {
        (Some(data), Some(dek)) => open_doc(dek, TABLE, id, &data)?,
        (Some(_), None) => return Err(AppError::internal("a sealed tax account entry needs the company key")),
        (None, _) => Sealed {
            amount: r.get::<Option<String>, _>("amount").and_then(|a| a.parse().ok()).unwrap_or_default(),
            reference: r.get("reference"),
        },
    };
    Ok(Entry {
        id,
        kind: r.get("kind"),
        period_start: r.get("period_start"),
        disclosure_id: r.get("disclosure_id"),
        entry: r.get("entry"),
        amount: sealed.amount,
        on_date: r.get("on_date"),
        due_on: r.get("due_on"),
        origin_end: r.get("origin_end"),
        refund_id: r.get("refund_id"),
        reference: sealed.reference,
        bank_tx_id: r.get("bank_tx_id"),
        arose_on: r.get("arose_on"),
        authority_decision: r.get::<Option<bool>, _>("authority_decision").unwrap_or(false),
    })
}

async fn select(db: impl sqlx::PgExecutor<'_>, company: Uuid, dek: Option<&[u8; 32]>) -> AppResult<Vec<Entry>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM tax_account_entries WHERE company_id = $1 ORDER BY on_date, created_at, id"
    )))
    .bind(company)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| decode(dek, r)).collect()
}

pub async fn load(db: &PgPool, ctx: &CompanyCtx) -> AppResult<Vec<Entry>> {
    select(db, ctx.id, Some(&ctx.dek)).await
}

/// Whether nothing was owed on the filed return `start` on the day `on`, for a member of a VAT group: the
/// representative files, and its key is not theirs. `None`: the return is not in the account.
pub(crate) async fn settled_by(
    db: &PgPool,
    company: Uuid,
    kind: &str,
    start: Date,
    on: Date,
) -> AppResult<Option<bool>> {
    mark_unsealed(db, company).await?;
    let row: Option<(Date, Option<Date>, Option<Vec<Date>>)> = sqlx::query_as(
        "SELECT on_date, settled_on, settled_changes FROM tax_account_entries WHERE company_id = $1 AND kind = $2 \
         AND period_start = $3 AND entry = 'assessed' AND disclosure_id IS NULL",
    )
    .bind(company)
    .bind(kind)
    .bind(start)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(filed, settled, changes)| match changes {
        Some(changes) => settled_at(&changes, on),
        // Marked before the days were kept, until the representative's next visit (`seal_existing`).
        None => filed <= on && settled.is_some_and(|d| d <= on),
    }))
}

/// Whether nothing was owed at the end of the day `on`: `changes` as in [`Obligation::changes`].
fn settled_at(changes: &[Date], on: Date) -> bool {
    changes.iter().filter(|d| **d <= on).count() % 2 == 1
}

/// Writes what is read without the company key from the whole account: for the reminders `settled_on` and
/// `credit_until`, for the members of a VAT group (`settled_by`) `settled_changes`. None depends on the day it is worked
/// out: only entries settle a return or use a credit.
async fn mark(tx: &mut sqlx::PgConnection, company: Uuid, entries: &[Entry], acc: &Account) -> AppResult<()> {
    let settled: HashMap<Uuid, Date> = acc
        .obligations
        .iter()
        .filter(|o| o.outstanding.is_zero())
        .filter_map(|o| Some((o.id, o.settled_on?)))
        .collect();
    // Each as an array's text: SQL has no array of arrays of different lengths.
    let list = |days: &[Date]| format!("{{{}}}", days.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(","));
    let changes: HashMap<Uuid, String> = acc.obligations.iter().map(|o| (o.id, list(&o.changes))).collect();
    let credit: HashMap<Uuid, Date> =
        acc.lots.iter().filter(|l| l.remaining > Decimal::ZERO).map(|l| (l.id, l.refund_by)).collect();
    sqlx::query(
        "UPDATE tax_account_entries e \
         SET settled_on = x.settled, credit_until = x.credit, settled_changes = x.changes::date[] \
         FROM unnest($2::uuid[], $3::date[], $4::date[], $5::text[]) AS x(id, settled, credit, changes) \
         WHERE e.id = x.id AND e.company_id = $1 \
           AND (e.settled_on, e.credit_until, e.settled_changes) \
               IS DISTINCT FROM (x.settled, x.credit, x.changes::date[])",
    )
    .bind(company)
    .bind(entries.iter().map(|e| e.id).collect::<Vec<_>>())
    .bind(entries.iter().map(|e| settled.get(&e.id).copied()).collect::<Vec<_>>())
    .bind(entries.iter().map(|e| credit.get(&e.id).copied()).collect::<Vec<_>>())
    .bind(entries.iter().map(|e| changes.get(&e.id).cloned()).collect::<Vec<_>>())
    .execute(tx)
    .await?;
    Ok(())
}

/// The same for a company whose entries are all still in the old columns, readable without its key.
async fn mark_unsealed(db: &PgPool, company: Uuid) -> AppResult<()> {
    let unsealed = "SELECT count(*) > 0 AND bool_and(data IS NULL) FROM tax_account_entries WHERE company_id = $1";
    if !sqlx::query_scalar::<_, bool>(unsealed).bind(company).fetch_one(db).await? {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    lock_account(&mut tx, company).await?;
    // Again under the lock: a visit may have sealed them meanwhile, and marked them.
    if sqlx::query_scalar::<_, bool>(unsealed).bind(company).fetch_one(&mut *tx).await? {
        let entries = select(&mut *tx, company, None).await?;
        mark(&mut tx, company, &entries, &compute(&entries, filings::today())).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Seals the entries still in the old columns, in the caller's transaction holding the account's lock, and marks the
/// account: whoever reads it without the key (`mark_unsealed`) can work nothing out of sealed entries.
async fn seal_plain(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    let rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT id, amount::text, reference FROM tax_account_entries WHERE company_id = $1 AND data IS NULL FOR UPDATE",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    for (id, amount, reference) in &rows {
        let amount = amount.parse().map_err(|_| AppError::internal(format!("{TABLE}:{id} has no amount")))?;
        sqlx::query("UPDATE tax_account_entries SET data = $2, amount = NULL, reference = NULL WHERE id = $1")
            .bind(id)
            .bind(seal_doc(&ctx.dek, TABLE, *id, &Sealed { amount, reference: reference.clone() }))
            .execute(&mut *tx)
            .await?;
    }
    if !rows.is_empty() {
        remark(tx, ctx).await?;
    }
    Ok(())
}

async fn remark(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    let entries = load_tx(tx, ctx).await?;
    mark(tx, ctx.id, &entries, &compute(&entries, filings::today())).await
}

/// The company's visit with its key: entries made before amounts were sealed are sealed, and returns marked before the
/// days they were settled were kept get them, once.
pub(crate) async fn seal_existing(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    let old: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tax_account_entries WHERE company_id = $1 \
         AND (data IS NULL OR (entry = 'assessed' AND settled_changes IS NULL)))",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    if old {
        let mut tx = ctx.begin(&st.db).await?;
        restored(&mut tx, ctx).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// The entries as a backup brought them, of any age: all sealed, and marked by what they say themselves.
pub(crate) async fn restored(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    lock_sealed(tx, ctx).await?;
    remark(tx, ctx).await
}

/// One return's or disclosure's settlement.
#[derive(Clone, Debug, Serialize)]
pub struct Obligation {
    /// The `assessed` entry.
    pub id: Uuid,
    pub kind: String,
    #[serde(serialize_with = "ymd_opt")]
    pub period_start: Option<Date>,
    #[serde(serialize_with = "ymd")]
    pub period_end: Date,
    pub disclosure_id: Option<Uuid>,
    /// The FTA's reference of the return or disclosure, as recorded: what tells two disclosures of a period apart.
    pub reference: Option<String>,
    #[serde(serialize_with = "ymd")]
    pub due: Date,
    pub assessed: Decimal,
    pub penalties: Decimal,
    pub paid: Decimal,
    /// Settled from credits (the FTA's offsets).
    pub offset: Decimal,
    pub outstanding: Decimal,
    /// The late-payment penalty so far, an estimate (`late_payment`); not in `outstanding`.
    pub penalty_estimate: Option<Decimal>,
    #[serde(serialize_with = "ymd_opt")]
    pub settled_on: Option<Date>,
    /// `paid`, `unpaid` (not due yet) or `overdue`.
    pub state: &'static str,
    #[serde(skip)]
    settlements: Vec<(Date, Decimal)>,
    /// The days at whose end it turned from owed to settled (the first, third…) or back (the second, fourth…): a penalty
    /// can follow a payment.
    #[serde(skip)]
    changes: Vec<Date>,
}

/// A credit with what used it.
#[derive(Clone, Debug, Serialize)]
pub struct Lot {
    /// The entry it came from (`assessed`, `opening`, or the payment that overpaid).
    pub id: Uuid,
    pub kind: String,
    /// `return`, `disclosure`, `opening` or `overpayment`.
    pub source: &'static str,
    #[serde(serialize_with = "ymd_opt")]
    pub period_start: Option<Date>,
    #[serde(serialize_with = "ymd")]
    pub origin_end: Date,
    pub amount: Decimal,
    pub offset: Decimal,
    pub refunded: Decimal,
    pub remaining: Decimal,
    /// What was left when it lapsed.
    pub lapsed: Decimal,
    #[serde(serialize_with = "ymd")]
    pub expires_on: Date,
    #[serde(serialize_with = "ymd")]
    pub refund_by: Date,
    /// `available`, `expiring` (within 90 days), `lapsed` or `used`.
    pub state: &'static str,
    #[serde(skip)]
    created: Date,
}

#[derive(Clone, Debug, Serialize)]
pub struct Refund {
    pub id: Uuid,
    pub kind: String,
    pub amount: Decimal,
    #[serde(serialize_with = "ymd")]
    pub submitted_on: Date,
    pub reference: Option<String>,
    #[serde(serialize_with = "ymd_opt")]
    pub decided_on: Option<Date>,
    pub approved: Option<Decimal>,
    pub paid: Decimal,
    #[serde(serialize_with = "ymd_opt")]
    pub paid_on: Option<Date>,
    /// `submitted`, `decided` or `paid`.
    pub status: &'static str,
    /// What it took from each credit, so a decision gives back the part refused.
    #[serde(skip)]
    taken: Vec<(usize, Decimal)>,
}

impl Refund {
    /// Tax Procedures Law Art. 46(6). The Art. 3(1) transitional application for a
    /// lapsed credit has its own two-year cap (Federal Decree-Law 17/2025 Art. 3(2)).
    pub(crate) fn disclosure_until(&self, end: Date) -> Date {
        let until = self.decided_on.or(self.paid_on).and_then(Date::previous_day).unwrap_or(Date::MAX);
        if (TRANSITION_START..=TRANSITION_END).contains(&self.submitted_on) && expiry(end) < self.submitted_on {
            until.min(years_after(self.submitted_on, 2))
        } else {
            until
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Account {
    pub obligations: Vec<Obligation>,
    pub lots: Vec<Lot>,
    pub refunds: Vec<Refund>,
}

fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

fn ymd_opt<S: serde::Serializer>(d: &Option<Date>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.collect_str(d),
        None => s.serialize_none(),
    }
}

const TRANSITION_START: Date = time::macros::date!(2026 - 01 - 01);
const TRANSITION_END: Date = time::macros::date!(2026 - 12 - 31);

impl Lot {
    fn new(e: &Entry, source: &'static str, amount: Decimal, origin_end: Date) -> Self {
        // FDL 17/2025 Art. 3 extends both uses through 2026. A late credit under
        // Tax Procedures Law Art. 38(3)-(4) extends the refund application only.
        let normal = expiry(origin_end);
        let expires_on = normal.max(TRANSITION_END);
        // Recording a balance brought forward today does not restart its clock.
        let arose = if source == "opening" { e.arose_on.unwrap_or(origin_end) } else { e.on_date };
        let refund_by = if (normal - arose).whole_days() < 90 {
            let extended = if e.authority_decision {
                years_after(arose, 1)
            } else {
                arose.saturating_add(time::Duration::days(90))
            };
            expires_on.max(extended)
        } else {
            expires_on
        };
        Self {
            id: e.id,
            kind: e.kind.clone(),
            source,
            period_start: e.period_start,
            origin_end,
            amount,
            offset: Decimal::ZERO,
            refunded: Decimal::ZERO,
            remaining: amount,
            lapsed: Decimal::ZERO,
            expires_on,
            refund_by,
            state: "available",
            created: e.on_date,
        }
    }

    fn eligible(&self, on: Date, refund: bool) -> bool {
        let until = if on < TRANSITION_START {
            expiry(self.origin_end)
        } else if refund {
            self.refund_by
        } else {
            self.expires_on
        };
        self.created <= on && on <= until
    }
}

impl Account {
    /// The application actually drew on this period's credit (including an opening balance).
    pub(crate) fn refunds_for<'a>(&'a self, kind: &'a str, start: Date, end: Date) -> impl Iterator<Item = &'a Refund> {
        self.refunds.iter().filter(move |r| {
            r.kind == kind
                && r.taken.iter().any(|(i, x)| {
                    let lot = &self.lots[*i];
                    *x > Decimal::ZERO && (lot.period_start == Some(start) || lot.origin_end == end)
                })
        })
    }

    /// Credit of `kind` that can still be used on `on`.
    pub fn available(&self, kind: &str, on: Date) -> Decimal {
        self.lots.iter().filter(|l| l.kind == kind && l.eligible(on, false)).map(|l| l.remaining).sum()
    }

    pub fn refundable(&self, kind: &str, on: Date) -> Decimal {
        self.lots.iter().filter(|l| l.kind == kind && l.eligible(on, true)).map(|l| l.remaining).sum()
    }

    pub fn obligation(&self, kind: &str, period_start: Date) -> Option<&Obligation> {
        self.obligations
            .iter()
            .find(|o| o.kind == kind && o.period_start == Some(period_start) && o.disclosure_id.is_none())
    }
}

/// Takes up to `want` from the credits of `kind` usable on `on`, oldest first: what each gave.
fn take(
    lots: &mut [Lot],
    kind: &str,
    on: Date,
    mut want: Decimal,
    refund: bool,
    period: Option<Date>,
) -> Vec<(usize, Decimal)> {
    let mut order: Vec<usize> = (0..lots.len()).collect();
    order.sort_by_key(|i| (lots[*i].origin_end, lots[*i].created, *i));
    let mut out = Vec::new();
    for i in order {
        let l = &mut lots[i];
        if want <= Decimal::ZERO {
            break;
        }
        if l.kind != kind || !l.eligible(on, refund) || l.remaining <= Decimal::ZERO {
            continue;
        }
        // VAT201 Box 15 asks about this period's excess. A separate VAT311
        // application without a period continues to draw the oldest credit.
        if refund && period.is_some() && (l.source != "return" || l.period_start != period) {
            continue;
        }
        let x = l.remaining.min(want);
        l.remaining -= x;
        want -= x;
        out.push((i, x));
    }
    out
}

/// The account as the entries make it on `today`.
pub fn compute(entries: &[Entry], today: Date) -> Account {
    replay(entries, today).0
}

/// Replay every draw at its own date. Record the shortfall by entry so an edit
/// can repair older inconsistent records without creating another shortfall.
fn replay(entries: &[Entry], today: Date) -> (Account, BTreeMap<Uuid, Decimal>) {
    let mut shortfalls = BTreeMap::new();
    let mut acc = Account::default();
    let mut index: HashMap<Uuid, usize> = HashMap::new();
    // Process by day; on one day credits and liabilities arise first, then the FTA offsets, then what people recorded.
    let rank = |e: &Entry| match e.entry.as_str() {
        "assessed" | "opening" => 0,
        "penalty" => 1,
        "payment" => 2,
        // Preserve the entry order of same-day requests, decisions and
        // offsets: a refusal releases credit only for subsequent draws.
        _ => 3,
    };
    // A payment or a penalty dated before its return was marked filed here (paid first, or filed on EmaraTax before
    // it was recorded) counts from that filing, when the return is in the account; its own date still dates the
    // settlement (the late-payment estimate, `settled_on`).
    let key =
        |e: &Entry| (e.kind.clone(), if e.disclosure_id.is_some() { None } else { e.period_start }, e.disclosure_id);
    let assessed_on: HashMap<_, Date> =
        entries.iter().filter(|e| e.entry == "assessed").map(|e| (key(e), e.on_date)).collect();
    let day = |e: &Entry| match e.entry.as_str() {
        "payment" | "penalty" => assessed_on.get(&key(e)).map_or(e.on_date, |a| e.on_date.max(*a)),
        _ => e.on_date,
    };
    let mut sorted: Vec<(Date, &Entry)> = entries.iter().map(|e| (day(e), e)).collect();
    sorted.sort_by_key(|(on, e)| (*on, rank(e)));
    let owner = |acc: &Account, e: &Entry| {
        acc.obligations.iter().position(|o| {
            o.kind == e.kind
                && match e.disclosure_id {
                    Some(d) => o.disclosure_id == Some(d),
                    None => o.disclosure_id.is_none() && o.period_start == e.period_start,
                }
        })
    };
    for (n, &(on, e)) in sorted.iter().enumerate() {
        // VAT Art. 74(2)-(3): the FTA applies available credit to existing
        // liabilities before an external offset or refund can reserve it.
        if matches!(e.entry.as_str(), "offset" | "refund_requested") {
            settle(&mut acc, on);
        }
        let origin = e.origin_end.unwrap_or(e.on_date);
        match e.entry.as_str() {
            "assessed" if e.amount > Decimal::ZERO => acc.obligations.push(Obligation {
                id: e.id,
                kind: e.kind.clone(),
                period_start: e.period_start,
                period_end: origin,
                disclosure_id: e.disclosure_id,
                reference: e.reference.clone(),
                due: e.due_on.unwrap_or(e.on_date),
                assessed: e.amount,
                penalties: Decimal::ZERO,
                paid: Decimal::ZERO,
                offset: Decimal::ZERO,
                outstanding: e.amount,
                penalty_estimate: None,
                settled_on: None,
                state: "unpaid",
                settlements: Vec::new(),
                changes: Vec::new(),
            }),
            "assessed" => {
                let source = if e.disclosure_id.is_some() { "disclosure" } else { "return" };
                // A return with nothing payable is still a return the FTA has: paid, nothing to pay.
                acc.obligations.push(Obligation {
                    id: e.id,
                    kind: e.kind.clone(),
                    period_start: e.period_start,
                    period_end: origin,
                    disclosure_id: e.disclosure_id,
                    reference: e.reference.clone(),
                    due: e.due_on.unwrap_or(e.on_date),
                    assessed: e.amount,
                    penalties: Decimal::ZERO,
                    paid: Decimal::ZERO,
                    offset: Decimal::ZERO,
                    outstanding: Decimal::ZERO,
                    penalty_estimate: None,
                    settled_on: Some(e.on_date),
                    state: "paid",
                    settlements: Vec::new(),
                    changes: Vec::new(),
                });
                if e.amount < Decimal::ZERO {
                    acc.lots.push(Lot::new(e, source, -e.amount, origin));
                }
            }
            "opening" => acc.lots.push(Lot::new(e, "opening", e.amount, origin)),
            "penalty" => {
                if let Some(i) = owner(&acc, e) {
                    acc.obligations[i].penalties += e.amount;
                    acc.obligations[i].outstanding += e.amount;
                }
            }
            "payment" => {
                if let Some(i) = owner(&acc, e) {
                    let o = &mut acc.obligations[i];
                    o.paid += e.amount;
                    o.settlements.push((e.on_date, e.amount));
                    let over = e.amount - o.outstanding;
                    o.outstanding = (o.outstanding - e.amount).max(Decimal::ZERO);
                    // Tax paid above what is payable is excess recoverable tax (Art. 74(1)(b)).
                    if over > Decimal::ZERO {
                        let end = o.period_end;
                        acc.lots.push(Lot::new(e, "overpayment", over, end));
                    }
                }
            }
            "offset" | "refund_requested" => {
                let refund = e.entry == "refund_requested";
                let taken = take(&mut acc.lots, &e.kind, e.on_date, e.amount, refund, e.period_start);
                let covered: Decimal = taken.iter().map(|(_, x)| x).sum();
                if covered < e.amount {
                    shortfalls.insert(e.id, e.amount - covered);
                }
                if !refund {
                    for (i, x) in taken {
                        acc.lots[i].offset += x;
                    }
                } else {
                    for (i, x) in &taken {
                        acc.lots[*i].refunded += *x;
                    }
                    index.insert(e.id, acc.refunds.len());
                    acc.refunds.push(Refund {
                        id: e.id,
                        kind: e.kind.clone(),
                        amount: e.amount,
                        submitted_on: e.on_date,
                        reference: e.reference.clone(),
                        decided_on: None,
                        approved: None,
                        paid: Decimal::ZERO,
                        paid_on: None,
                        status: "submitted",
                        taken,
                    });
                }
            }
            "refund_decided" => {
                let Some(r) = e.refund_id.and_then(|id| index.get(&id)).copied() else { continue };
                let reserved: Decimal = acc.refunds[r].taken.iter().map(|(_, x)| x).sum();
                let refused = (reserved - e.amount).max(Decimal::ZERO);
                (acc.refunds[r].decided_on, acc.refunds[r].approved) = (Some(e.on_date), Some(e.amount));
                // What the FTA refused stays a credit on its own clock, from the last credit taken back.
                let mut back = refused;
                for (i, x) in acc.refunds[r].taken.clone().iter().rev() {
                    let y = back.min(*x);
                    acc.lots[*i].refunded -= y;
                    acc.lots[*i].remaining += y;
                    back -= y;
                }
            }
            "refund_paid" => {
                let Some(r) = e.refund_id.and_then(|id| index.get(&id)).copied() else { continue };
                acc.refunds[r].paid += e.amount;
                acc.refunds[r].paid_on = Some(e.on_date);
            }
            _ => {}
        }
        // Also settle days without draws and credits restored by a refusal.
        if sorted.get(n + 1).is_none_or(|next| next.0 != on) {
            settle(&mut acc, on);
            for o in &mut acc.obligations {
                if o.outstanding.is_zero() != settled_at(&o.changes, on) {
                    o.changes.push(on);
                }
            }
        }
    }
    for o in &mut acc.obligations {
        if o.outstanding.is_zero() && o.settled_on.is_none() {
            o.settled_on = o.settlements.iter().map(|(d, _)| *d).max();
        }
        let tax_settled: Vec<(Date, Decimal)> = o.settlements.clone();
        if o.assessed > Decimal::ZERO {
            o.penalty_estimate = late_payment(&o.kind, o.assessed, o.due, &tax_settled, today);
        }
        o.state = if o.outstanding.is_zero() {
            "paid"
        } else if today > o.due {
            "overdue"
        } else {
            "unpaid"
        };
    }
    // Paid once all of what was approved (undecided: asked for) is in, whichever came first.
    for r in &mut acc.refunds {
        r.status = if r.paid > Decimal::ZERO && r.paid >= r.approved.unwrap_or(r.amount) {
            "paid"
        } else if r.decided_on.is_some() {
            "decided"
        } else {
            "submitted"
        };
    }
    for l in &mut acc.lots {
        (l.lapsed, l.state) = if l.remaining.is_zero() {
            (Decimal::ZERO, "used")
        } else if today > l.refund_by {
            (l.remaining, "lapsed")
        } else if (l.refund_by - today).whole_days() <= 90 {
            (Decimal::ZERO, "expiring")
        } else {
            (Decimal::ZERO, "available")
        };
    }
    (acc, shortfalls)
}

/// The end of every write: brings the reminders' marks up to date and validates the draws. Even a backdated settlement
/// or deletion can spend a later reservation, so the actual order stored by PostgreSQL is what counts, before the
/// transaction can commit.
async fn check_draws(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, before: &[Entry], new_draw: bool) -> AppResult<()> {
    let today = filings::today();
    let entries = load_tx(tx, ctx).await?;
    let (acc, gaps) = replay(&entries, today);
    mark(tx, ctx.id, &entries, &acc).await?;
    if !new_draw && !before.iter().any(|e| matches!(e.entry.as_str(), "offset" | "refund_requested")) {
        return Ok(());
    }
    if !gaps.is_empty() {
        let old = replay(before, today).1;
        if gaps.iter().any(|(id, gap)| *gap > old.get(id).copied().unwrap_or_default()) {
            if new_draw {
                return Err(AppError::field("amount", "above_available_credit"));
            }
            return Err(AppError::conflict("credit_in_use", "A refund or offset already needs this credit"));
        }
    }
    Ok(())
}

/// The FTA's offsets on `on`: usable credits against liabilities of the same tax, the oldest due first.
fn settle(acc: &mut Account, on: Date) {
    let mut owed: Vec<usize> =
        (0..acc.obligations.len()).filter(|i| acc.obligations[*i].outstanding > Decimal::ZERO).collect();
    owed.sort_by_key(|i| (acc.obligations[*i].due, *i));
    for i in owed {
        let (kind, want) = (acc.obligations[i].kind.clone(), acc.obligations[i].outstanding);
        let taken = take(&mut acc.lots, &kind, on, want, false, None);
        for (lot, x) in taken {
            acc.lots[lot].offset += x;
            let o = &mut acc.obligations[i];
            o.offset += x;
            o.outstanding -= x;
            o.settlements.push((on, x));
        }
    }
}

// ---------------------------------------------------------------------------
// Writes from filing and disclosures
// ---------------------------------------------------------------------------

/// What filing a return writes in the caller's transaction: the tax it assessed (`payable`, negative for a credit),
/// due on `p.due`, and, when `paid_on` is given, its payment of whatever the FTA's offsets left. A return whose filed mark
/// is taken back takes its assessment along (`take_back_return`).
#[allow(clippy::too_many_arguments)] // what one filing writes, from mark_filed's own variables
pub async fn assess_return(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    p: &Period,
    payable: Decimal,
    filed_on: Date,
    paid_on: Option<Date>,
    refund: bool,
) -> AppResult<()> {
    lock_sealed(tx, ctx).await?;
    let id = Uuid::now_v7();
    let written = sqlx::query(
        "INSERT INTO tax_account_entries (id, company_id, kind, period_start, entry, data, on_date, due_on, origin_end, created_by) \
         VALUES ($1, $2, $3, $4, 'assessed', $5, $6, $7, \
         COALESCE((SELECT reported_until FROM filings WHERE company_id=$2 AND kind=$3 AND period_start=$4), $8), $9) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(kind)
    .bind(p.start)
    .bind(seal_doc(&ctx.dek, TABLE, id, &Sealed { amount: round2(payable), reference: None }))
    .bind(filed_on)
    .bind(p.due)
    .bind(p.end)
    .bind(ctx.auth.user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if written == 0 {
        return Ok(());
    }
    let mut entries = load_tx(tx, ctx).await?;
    let acc = compute(&entries, filings::today());
    // A payment date still to come is no payment yet.
    if let (Some(on), Some(o)) = (paid_on.filter(|d| *d <= filings::today()), acc.obligation(kind, p.start)) {
        if o.outstanding > Decimal::ZERO {
            insert(tx, ctx, &NewEntry::payment(kind, Some(p.start), None, o.outstanding, on)).await?;
        }
    }
    // Box 15 can reserve at most this return's excess left after offsets
    // on filing day. Later liabilities must not reduce an earlier application.
    if refund && payable < Decimal::ZERO {
        let end = entries.partition_point(|e| e.on_date <= filed_on);
        let at_filing = compute(&entries[..end], filed_on);
        if let Some(lot) =
            at_filing.lots.iter().find(|l| l.id == id && l.eligible(filed_on, true) && l.remaining > Decimal::ZERO)
        {
            let mut e = NewEntry::payment(kind, Some(p.start), None, lot.remaining, filed_on);
            e.entry = "refund_requested";
            insert(tx, ctx, &e).await?;
        }
    }
    entries.retain(|e| e.id != id);
    check_draws(tx, ctx, &entries, false).await
}

/// When the FTA first answered the refund requested with return `start` (box 15), if it did.
async fn filed_refund(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
) -> AppResult<Option<Date>> {
    Ok(sqlx::query_scalar(
        "SELECT min(a.on_date) FROM tax_account_entries a JOIN tax_account_entries r ON r.id = a.refund_id \
         WHERE r.company_id = $1 AND r.kind = $2 AND r.period_start = $3 AND r.entry = 'refund_requested'",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .fetch_one(&mut *tx)
    .await?)
}

/// A corrected filing date in the caller's transaction: the assessment, and the refund requested with the return, move to
/// the day `on`.
pub(crate) async fn redate_return(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
    on: Date,
) -> AppResult<()> {
    lock_sealed(tx, ctx).await?;
    if filed_refund(tx, ctx, kind, start).await?.is_some_and(|answered| answered < on) {
        return Err(AppError::field("filed_at", "out_of_range"));
    }
    let before = load_tx(tx, ctx).await?;
    sqlx::query(
        "UPDATE tax_account_entries SET on_date = $4 WHERE company_id = $1 AND kind = $2 AND period_start = $3 \
         AND disclosure_id IS NULL AND entry IN ('assessed', 'refund_requested')",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .bind(on)
    .execute(&mut *tx)
    .await?;
    check_draws(tx, ctx, &before, false).await
}

/// Takes the assessment of return `start` out of the account with its filed mark, and the refund requested with it, in the
/// caller's transaction. Nothing while payments or penalties are recorded against it: those, to remove first.
pub(crate) async fn take_back_return(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    start: Date,
) -> AppResult<Vec<Entry>> {
    lock_sealed(tx, ctx).await?;
    let before = load_tx(tx, ctx).await?;
    let mine = |e: &&Entry| e.kind == kind && e.period_start == Some(start) && e.disclosure_id.is_none();
    let hung: Vec<Entry> = before
        .iter()
        .filter(mine)
        .filter(|e| !["assessed", "refund_requested", "opening"].contains(&e.entry.as_str()))
        .cloned()
        .collect();
    if !hung.is_empty() {
        return Ok(hung);
    }
    if filed_refund(tx, ctx, kind, start).await?.is_some() {
        return Err(AppError::conflict("refund_answered", "Remove the refund's decision and payments first"));
    }
    sqlx::query(
        "DELETE FROM tax_account_entries WHERE company_id = $1 AND kind = $2 AND period_start = $3 \
         AND disclosure_id IS NULL AND entry IN ('assessed', 'refund_requested')",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .execute(&mut *tx)
    .await?;
    check_draws(tx, ctx, &before, false).await?;
    Ok(Vec::new())
}

/// The account is replayed as a whole. Serialize writers before any eligibility
/// check, including deletes and writes from the bank, returns and disclosures.
async fn lock_account(tx: &mut sqlx::PgConnection, company: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("tax-account:{company}"))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// [`lock_account`] for a write with the company key, which seals what is still in the old columns first.
async fn lock_sealed(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    lock_account(tx, ctx.id).await?;
    seal_plain(tx, ctx).await
}

async fn load_tx(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<Entry>> {
    select(tx, ctx.id, Some(&ctx.dek)).await
}

pub(crate) struct NewEntry<'a> {
    pub entry: &'a str,
    pub kind: &'a str,
    pub period_start: Option<Date>,
    pub disclosure_id: Option<Uuid>,
    pub amount: Decimal,
    pub on_date: Date,
    pub due_on: Option<Date>,
    pub origin_end: Option<Date>,
    pub refund_id: Option<Uuid>,
    pub reference: Option<String>,
    pub bank_tx_id: Option<Uuid>,
    pub arose_on: Option<Date>,
    pub authority_decision: bool,
}

impl<'a> NewEntry<'a> {
    pub fn payment(
        kind: &'a str,
        period_start: Option<Date>,
        disclosure_id: Option<Uuid>,
        amount: Decimal,
        on: Date,
    ) -> Self {
        Self {
            entry: "payment",
            kind,
            period_start,
            disclosure_id,
            amount,
            on_date: on,
            due_on: None,
            origin_end: None,
            refund_id: None,
            reference: None,
            bank_tx_id: None,
            arose_on: None,
            authority_decision: false,
        }
    }
}

pub(crate) async fn assess_disclosure(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    e: &NewEntry<'_>,
) -> AppResult<()> {
    lock_sealed(tx, ctx).await?;
    let before = load_tx(tx, ctx).await?;
    insert(tx, ctx, e).await?;
    check_draws(tx, ctx, &before, false).await
}

async fn insert(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, e: &NewEntry<'_>) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tax_account_entries (id, company_id, kind, period_start, disclosure_id, entry, data, on_date, due_on, \
         origin_end, refund_id, bank_tx_id, created_by, arose_on, authority_decision) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(e.kind)
    .bind(e.period_start)
    .bind(e.disclosure_id)
    .bind(e.entry)
    .bind(seal_doc(&ctx.dek, TABLE, id, &Sealed { amount: round2(e.amount), reference: e.reference.clone() }))
    .bind(e.on_date)
    .bind(e.due_on)
    .bind(e.origin_end)
    .bind(e.refund_id)
    .bind(e.bank_tx_id)
    .bind(ctx.auth.user_id)
    .bind(e.arose_on)
    .bind(e.authority_decision)
    .execute(&mut *tx)
    .await?;
    Ok(id)
}

/// The ledger account a bank line pays `kind` from: VAT 2100, Excise 2150, Corporate Tax 2600.
pub fn payable_account(kind: &str) -> &'static str {
    use crate::ledger::acct;
    match kind {
        "vat" => acct::VAT_OUTPUT,
        "excise" => acct::EXCISE_PAYABLE,
        _ => acct::CORPORATE_TAX_PAYABLE,
    }
}

/// A bank line categorised to a tax payable account with the return it pays (`bank::categorise`): its payment, in the
/// line's transaction. `None` clears what an earlier categorisation of the line recorded.
pub(crate) async fn link_bank_line(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    line: Uuid,
    payment: Option<(&str, Date, Decimal, Date)>,
) -> AppResult<()> {
    lock_sealed(tx, ctx).await?;
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tax_account_entries WHERE company_id = $1 AND bank_tx_id = $2)",
    )
    .bind(ctx.id)
    .bind(line)
    .fetch_one(&mut *tx)
    .await?;
    if !linked && payment.is_none() {
        return Ok(());
    }
    let before = load_tx(tx, ctx).await?;
    sqlx::query("DELETE FROM tax_account_entries WHERE company_id = $1 AND bank_tx_id = $2")
        .bind(ctx.id)
        .bind(line)
        .execute(&mut *tx)
        .await?;
    let Some((kind, start, amount, on)) = payment else { return check_draws(tx, ctx, &before, false).await };
    let tracked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tax_account_entries WHERE company_id = $1 AND kind = $2 AND period_start = $3 \
         AND entry = 'assessed' AND disclosure_id IS NULL)",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(start)
    .fetch_one(&mut *tx)
    .await?;
    if !tracked {
        return Err(AppError::field("tax_period", "not_filed"));
    }
    let mut e = NewEntry::payment(kind, Some(start), None, amount, on);
    e.bank_tx_id = Some(line);
    insert(tx, ctx, &e).await?;
    check_draws(tx, ctx, &before, false).await
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/tax-account", get(read))
        .route("/api/companies/{cid}/tax-account/entries", axum::routing::post(add))
        .route("/api/companies/{cid}/tax-account/entries/{id}", delete(remove))
        .route("/api/companies/{cid}/filings/vat/{start}/refund-documents", get(refund_documents))
}

/// The account, its entries, and the returns and disclosures it knows (for the forms' pickers).
pub async fn account_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    Ok(shown(&load(&st.db, ctx).await?))
}

fn shown(entries: &[Entry]) -> Value {
    let today = filings::today();
    let acc = compute(entries, today);
    let available: BTreeMap<&str, Decimal> = KINDS.iter().map(|k| (*k, acc.available(k, today))).collect();
    let refundable: BTreeMap<&str, Decimal> = KINDS.iter().map(|k| (*k, acc.refundable(k, today))).collect();
    let outstanding: BTreeMap<&str, Decimal> = KINDS
        .iter()
        .map(|k| (*k, acc.obligations.iter().filter(|o| o.kind == *k).map(|o| o.outstanding).sum()))
        .collect();
    json!({
        "obligations": acc.obligations, "lots": acc.lots, "refunds": acc.refunds,
        "entries": entries, "available": available, "refundable": refundable, "outstanding": outstanding,
    })
}

async fn read(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(account_json(&st, &ctx).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EntryIn {
    entry: String,
    kind: String,
    period_start: Option<String>,
    disclosure_id: Option<Uuid>,
    refund_id: Option<Uuid>,
    on_date: String,
    amount: Decimal,
    reference: Option<String>,
    /// `opening`: the last day of the period the credit arose in.
    origin_end: Option<String>,
    arose_on: Option<String>,
    authority_decision: bool,
    /// `payment` (money out) or `refund_paid` (money in): the bank line, categorised to the tax's payable account.
    bank_tx_id: Option<Uuid>,
}

/// Records a payment, a penalty the FTA charged, a credit from before the app, an FTA offset or a refund's request,
/// decision or payment (owners and admins; every entry audited).
async fn add(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<EntryIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if !RECORDED.contains(&req.entry.as_str()) {
        e.add("entry", "invalid");
    }
    if !KINDS.contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    let today = filings::today();
    let on = v::parse_date(&req.on_date);
    match on {
        None => e.add("on_date", "invalid_date"),
        Some(d) if d > today => e.add("on_date", "out_of_range"),
        _ => {}
    }
    let max = Decimal::from(1_000_000_000_000i64);
    // A refund the FTA refused in full is decided at zero.
    let low = if req.entry == "refund_decided" { Decimal::ZERO } else { Decimal::new(1, 2) };
    e.decimal("amount", req.amount, low, max, 2);
    e.opt_text("reference", &req.reference, 60);
    let start = match req.period_start.as_deref().map(v::parse_date) {
        Some(None) => {
            e.add("period_start", "invalid_date");
            None
        }
        other => other.flatten(),
    };
    let origin = match req.origin_end.as_deref().map(v::parse_date) {
        Some(None) => {
            e.add("origin_end", "invalid_date");
            None
        }
        other => other.flatten(),
    };
    e.finish()?;
    let on = on.expect("validated");
    let mut tx = ctx.begin(&st.db).await?;
    // Same order as bank reset and categorisation: lock the line first,
    // then the FTA account. Keep both until the payment is committed.
    if let Some(line) = req.bank_tx_id {
        if !matches!(req.entry.as_str(), "payment" | "refund_paid") {
            return Err(AppError::field("bank_tx_id", "invalid"));
        }
        let amount = crate::bank::tax_line(&mut tx, &ctx, line, payable_account(&req.kind)).await?;
        if (amount > Decimal::ZERO) != (req.entry == "refund_paid") || amount.abs() != round2(req.amount) {
            return Err(AppError::field("bank_tx_id", "amount_mismatch"));
        }
    }
    lock_sealed(&mut tx, &ctx).await?;
    let entries = load_tx(&mut tx, &ctx).await?;
    let acc = compute(&entries, on);
    let kind = req.kind.as_str();
    let mut new = NewEntry::payment(kind, None, None, req.amount, on);
    new.entry = match req.entry.as_str() {
        "payment" => "payment",
        "penalty" => "penalty",
        "opening" => "opening",
        "offset" => "offset",
        "refund_requested" => "refund_requested",
        "refund_decided" => "refund_decided",
        _ => "refund_paid",
    };
    new.reference = req.reference.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    match new.entry {
        "payment" | "penalty" => {
            let known = acc.obligations.iter().any(|o| {
                o.kind == kind
                    && match req.disclosure_id {
                        Some(d) => o.disclosure_id == Some(d),
                        None => o.disclosure_id.is_none() && Some(o.period_start).flatten() == start && start.is_some(),
                    }
            });
            if !known {
                // Only returns filed here (and disclosures submitted here) have an assessment to pay.
                return Err(AppError::field(
                    if req.disclosure_id.is_some() { "disclosure_id" } else { "period_start" },
                    "not_filed",
                ));
            }
            (new.period_start, new.disclosure_id) = (start, req.disclosure_id);
            if req.disclosure_id.is_some() {
                new.period_start =
                    acc.obligations.iter().find(|o| o.disclosure_id == req.disclosure_id).and_then(|o| o.period_start);
            }
        }
        "opening" => {
            let Some(end) = origin.filter(|d| *d <= today) else {
                return Err(AppError::field("origin_end", "required"));
            };
            if let Some(arose) = req.arose_on.as_deref() {
                let arose = v::parse_date(arose).ok_or_else(|| AppError::field("arose_on", "invalid_date"))?;
                if arose > on {
                    return Err(AppError::field("arose_on", "out_of_range"));
                }
                new.arose_on = Some(arose);
            } else if req.authority_decision {
                return Err(AppError::field("arose_on", "required"));
            }
            new.authority_decision = req.authority_decision;
            (new.origin_end, new.period_start) = (Some(end), start);
        }
        "offset" | "refund_requested" => {} // check_draws replays the full sequence after inserting.
        _ => {
            let Some(r) = acc.refunds.iter().find(|r| Some(r.id) == req.refund_id && r.kind == kind) else {
                return Err(AppError::field("refund_id", "invalid"));
            };
            if on < r.submitted_on {
                return Err(AppError::field("on_date", "before_request"));
            }
            if new.entry == "refund_decided" {
                if r.decided_on.is_some() {
                    return Err(AppError::conflict("already_decided", "This refund is already decided"));
                }
                if req.amount > r.amount {
                    return Err(AppError::field("amount", "above_requested"));
                }
                // Recorded after the money came: what it refuses goes back to credit, so never what was paid out.
                if req.amount < r.paid {
                    return Err(AppError::field("amount", "below_paid"));
                }
            } else if r.paid + req.amount > r.approved.unwrap_or(r.amount) {
                return Err(AppError::field("amount", "above_approved"));
            }
            new.refund_id = Some(r.id);
        }
    }
    if let Some(line) = req.bank_tx_id {
        let linked: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tax_account_entries WHERE bank_tx_id = $1)")
                .bind(line)
                .fetch_one(&mut *tx)
                .await?;
        if linked {
            return Err(AppError::conflict("already_linked", "That bank line is already in the FTA account"));
        }
        new.bank_tx_id = Some(line);
    }
    let id = insert(&mut tx, &ctx, &new).await?;
    check_draws(&mut tx, &ctx, &entries, matches!(new.entry, "offset" | "refund_requested")).await?;
    ctx.audit_tx(
        &mut tx,
        "tax_account.entry_added",
        json!({ "entry_id": id, "entry": new.entry, "kind": kind, "period_start": new.period_start.map(|d| d.to_string()),
                "disclosure_id": new.disclosure_id, "bank_tx_id": new.bank_tx_id }),
    )
    .await?;
    // Read before the commit: after it, nothing may fail.
    let out = shown(&load_tx(&mut tx, &ctx).await?);
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Removes an entry recorded by mistake; an assessment stays (filing wrote it), and a refund request goes only once
/// its decision and payments are removed.
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_sealed(&mut tx, &ctx).await?;
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT entry, bank_tx_id FROM tax_account_entries WHERE id = $1 AND company_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    let (entry, line) = row.ok_or_else(AppError::not_found)?;
    if entry == "assessed" {
        return Err(AppError::conflict("assessed", "Filing the return recorded this; it cannot be removed"));
    }
    if line.is_some() {
        return Err(AppError::conflict("bank_linked", "A bank line recorded this: reset that line instead"));
    }
    let answered: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tax_account_entries WHERE refund_id = $1)")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if answered {
        return Err(AppError::conflict("refund_answered", "Remove the refund's decision and payments first"));
    }
    let before = load_tx(&mut tx, &ctx).await?;
    sqlx::query("DELETE FROM tax_account_entries WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    check_draws(&mut tx, &ctx, &before, false).await?;
    ctx.audit_tx(&mut tx, "tax_account.entry_removed", json!({ "entry_id": id, "entry": entry })).await?;
    let out = shown(&load_tx(&mut tx, &ctx).await?);
    tx.commit().await?;
    Ok(Json(out))
}

#[derive(Deserialize)]
struct DocsQuery {
    format: Option<String>,
    limit: Option<usize>,
}

/// The period's purchases with the most input tax, largest first: what a refund application (VAT311) is asked to
/// support. Sealed CSV, XLSX or PDF.
async fn refund_documents(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Query(q): Query<DocsQuery>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let s = filings::settings(&st.db, ctx.id)
        .await?
        .ok_or_else(|| AppError::conflict("tax_settings_missing", "Set up the tax calendar first"))?;
    let d = v::parse_date(&start).ok_or_else(AppError::not_found)?;
    let p = filings::vat_period(&s, d);
    if p.start != d {
        return Err(AppError::not_found());
    }
    let limit = q.limit.unwrap_or(20).clamp(1, 200);
    let mut docs = Box::pin(filings::refund_purchases(&st, &ctx, p)).await?;
    docs.sort_by_key(|d| std::cmp::Reverse(d.0));
    docs.truncate(limit);
    let rows: Vec<Vec<String>> = docs
        .iter()
        .enumerate()
        .map(|(i, (vat, company, e))| {
            let t = e.data.totals();
            vec![
                (i + 1).to_string(),
                e.data.date.clone(),
                e.data.document_number.clone().unwrap_or_default(),
                e.data.supplier_name.clone(),
                e.data.supplier_trn.clone().unwrap_or_default(),
                t.net_aed.to_string(),
                vat.to_string(),
                company.to_string(),
            ]
        })
        .collect();
    let header =
        ["#", "Date", "Tax invoice", "Supplier", "Supplier TRN", "Net (AED)", "Input tax claimed (AED)", "Company ID"]
            .map(String::from)
            .to_vec();
    let notes =
        vec![format!("VAT period {} – {} · the {} purchases with the most input tax", p.start, p.end, docs.len())];
    let key = crate::return_file::key(&st.db).await?;
    let format = q.format.as_deref().unwrap_or("csv");
    let res = crate::return_file::table(
        &key,
        format,
        &format!("VAT311-support-{}-{}", p.start, p.end),
        "Refund application support: largest input tax",
        notes,
        header,
        rows,
    )
    .await?;
    ctx.audit(
        &st.db,
        "filing.exported",
        json!({ "kind": "vat", "period_start": start, "schedule": "refund_documents", "format": format }),
    )
    .await;
    Ok(res)
}

// ---------------------------------------------------------------------------
// Notices and reminders
// ---------------------------------------------------------------------------

/// The bell's and the Tax page's notices: returns and disclosures filed but unpaid after their due date, and credits
/// that lapse within 90 days.
pub fn notices(acc: &Account, cid: Uuid, today: Date) -> Vec<Value> {
    let mut out = Vec::new();
    let href = format!("/c/{cid}/tax?tab=account");
    for o in acc.obligations.iter().filter(|o| o.state == "overdue") {
        out.push(
            json!({ "code": "tax_unpaid", "kind": o.kind, "date": o.due.to_string(), "tone": "danger", "href": href,
                         "key": format!("tax_unpaid:{}", o.id), "period_end": o.period_end.to_string() }),
        );
    }
    for l in acc.lots.iter().filter(|l| l.state == "expiring") {
        let days = (l.refund_by - today).whole_days();
        out.push(json!({ "code": "tax_credit_lapses", "kind": l.kind, "date": l.refund_by.to_string(), "n": days,
                         "tone": if days <= 30 { "danger" } else { "warn" }, "href": href,
                         "key": format!("tax_credit_lapses:{}", l.id), "period_end": l.origin_end.to_string() }));
    }
    out
}

/// The daily reminders (no company key needed, so no amounts): one email when a filed return or a disclosure stays
/// unpaid after its due date, and one 90 and 30 days before a credit lapses.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    if st.mailer.is_none() {
        return Ok(0);
    }
    let today = filings::today();
    let unsealed: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT company_id FROM tax_account_entries WHERE data IS NULL")
            .fetch_all(&st.db)
            .await?;
    for company in unsealed {
        mark_unsealed(&st.db, company).await?;
    }
    // An overpayment's credit arose in the period of the return it paid.
    let rows = sqlx::query(
        "SELECT e.id, e.company_id, e.kind, e.disclosure_id, e.period_start, COALESCE(e.due_on, e.on_date) AS due, \
                e.entry = 'assessed' AND e.settled_on IS NULL AND COALESCE(e.due_on, e.on_date) < $1 AS unpaid, e.credit_until, \
                COALESCE(CASE WHEN e.entry = 'payment' THEN ( \
                    SELECT a.origin_end FROM tax_account_entries a WHERE a.company_id = e.company_id AND a.kind = e.kind \
                    AND a.entry = 'assessed' AND a.disclosure_id IS NOT DISTINCT FROM e.disclosure_id \
                    AND (e.disclosure_id IS NOT NULL OR a.period_start = e.period_start) LIMIT 1 \
                ) ELSE e.origin_end END, e.on_date) AS period_end \
         FROM tax_account_entries e JOIN companies c ON c.id = e.company_id \
         WHERE c.reminders AND ((e.entry = 'assessed' AND e.settled_on IS NULL AND COALESCE(e.due_on, e.on_date) < $1) \
                                OR e.credit_until BETWEEN $1 AND $1 + 90) \
         ORDER BY e.company_id, e.on_date, e.id",
    )
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for r in &rows {
        let (id, cid, kind): (Uuid, Uuid, String) = (r.get("id"), r.get("company_id"), r.get("kind"));
        let period_end: Date = r.get("period_end");
        let mut due: Vec<(String, Date, String, (String, String))> = Vec::new();
        if r.get("unpaid") {
            let stage = match r.get::<Option<Uuid>, _>("disclosure_id") {
                Some(d) => format!("unpaid:{d}"),
                None => "unpaid".to_string(),
            };
            let start = r.get::<Option<Date>, _>("period_start").unwrap_or(period_end);
            due.push((kind.clone(), start, stage, mail::tax_unpaid(&kind, period_end, r.get("due"))));
        }
        let left = r.get::<Option<Date>, _>("credit_until").map(|until| (until, (until - today).whole_days()));
        if let Some((until, days)) = left
            && let Some(stage) = [30, 90].into_iter().find(|t| (0..=*t).contains(&days))
        {
            let letter = mail::credit_lapses(&kind, period_end, until);
            due.push((format!("{kind}_credit"), period_end, format!("lapse_{stage}:{id}"), letter));
        }
        for (kind, start, stage, (subject, body)) in due {
            let link = format!("{}/c/{cid}/tax?tab=account", st.cfg.public_url);
            if !mail::send_tax_reminder(
                st,
                cid,
                &kind,
                start,
                &stage,
                false,
                (subject, format!("{body}\n{link}{}", mail::FOOTER)),
            )
            .await?
            {
                continue;
            }
            crate::audit(
                &st.db,
                Some(cid),
                None,
                "tax.reminder_sent",
                json!({ "kind": kind, "period_start": start.to_string(), "stage": stage }),
                "",
            )
            .await;
            sent += 1;
        }
    }
    Ok(sent)
}

/// The state of a filed return for the tax calendar: `None` when the return is not in the account (filed before it
/// existed), else its outstanding tax.
pub fn outstanding(acc: &Account, kind: &str, start: Date) -> Option<Decimal> {
    acc.obligation(kind, start).map(|o| o.outstanding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn entry(entry: &str, kind: &str, start: Option<Date>, amount: &str, on: Date) -> Entry {
        Entry {
            id: Uuid::now_v7(),
            kind: kind.into(),
            period_start: start,
            disclosure_id: None,
            entry: entry.into(),
            amount: d(amount),
            on_date: on,
            due_on: None,
            origin_end: None,
            refund_id: None,
            reference: None,
            bank_tx_id: None,
            arose_on: None,
            authority_decision: false,
        }
    }

    fn assessed(start: Date, end: Date, due: Date, amount: &str, on: Date) -> Entry {
        Entry { due_on: Some(due), origin_end: Some(end), ..entry("assessed", "vat", Some(start), amount, on) }
    }

    /// What a member of a VAT group is told of a day is what the account showed at its end: 100 assessed on 20 July and
    /// paid on 25 July, a penalty of 20 on 1 August paid on 1 October, 10 too much on 20 October.
    #[test]
    fn settled_days_match_the_account_of_each_day() {
        let start = date!(2026 - 04 - 01);
        let entries = [
            // Dated before the return was marked filed: it counts from then.
            entry("payment", "vat", Some(start), "30", date!(2026 - 07 - 10)),
            assessed(start, date!(2026 - 06 - 30), date!(2026 - 07 - 28), "100", date!(2026 - 07 - 20)),
            entry("payment", "vat", Some(start), "70", date!(2026 - 07 - 25)),
            entry("penalty", "vat", Some(start), "20", date!(2026 - 08 - 01)),
            entry("payment", "vat", Some(start), "20", date!(2026 - 10 - 01)),
            entry("payment", "vat", Some(start), "10", date!(2026 - 10 - 20)),
        ];
        let changes = compute(&entries, date!(2026 - 12 - 01)).obligations[0].changes.clone();
        assert_eq!(changes, [date!(2026 - 07 - 25), date!(2026 - 08 - 01), date!(2026 - 10 - 01)]);
        for day in std::iter::successors(Some(date!(2026 - 07 - 01)), |d| d.next_day()).take(150) {
            let then: Vec<Entry> = entries.iter().filter(|e| e.on_date <= day).cloned().collect();
            let owed = compute(&then, day).obligation("vat", start).map(|o| o.outstanding);
            assert_eq!(settled_at(&changes, day), owed.is_some_and(|o| o.is_zero()), "{day}");
        }
    }

    #[test]
    fn penalty_dates_follow_the_month_rule() {
        // Due 28 January 2027: charged 29 January, 1 March (no 29 February), 29 March.
        let dates: Vec<Date> = monthly(date!(2027 - 01 - 29)).take(3).collect();
        assert_eq!(dates, [date!(2027 - 01 - 29), date!(2027 - 03 - 01), date!(2027 - 03 - 29)]);
        // A 31st: 31 March, 1 May (no 31 April), 31 May.
        let dates: Vec<Date> = monthly(date!(2027 - 03 - 31)).take(3).collect();
        assert_eq!(dates, [date!(2027 - 03 - 31), date!(2027 - 05 - 01), date!(2027 - 05 - 31)]);
        // Month or part: three from 29 April 2026 to 1 July 2026, four to 20 August.
        assert_eq!(months_or_part(date!(2026 - 04 - 29), date!(2026 - 07 - 01)), 3);
        assert_eq!(months_or_part(date!(2026 - 04 - 29), date!(2026 - 08 - 20)), 4);
        assert_eq!(months_or_part(date!(2026 - 04 - 29), date!(2026 - 04 - 28)), 0);
        assert_eq!(months_or_part(date!(2026 - 04 - 29), date!(2026 - 04 - 29)), 1);
    }

    #[test]
    fn late_payment_is_fourteen_percent_a_year_monthly() {
        // 100,000.00 due 28 January 2027: 1,166.67 on 29 January, then on 1 March and 29 March.
        let p = |today| late_payment("vat", d("100000"), date!(2027 - 01 - 28), &[], today);
        assert_eq!(p(date!(2027 - 01 - 28)), Some(d("0.00")), "nothing on the due date");
        assert_eq!(p(date!(2027 - 01 - 29)), Some(d("1166.67")));
        assert_eq!(p(date!(2027 - 02 - 28)), Some(d("1166.67")));
        assert_eq!(p(date!(2027 - 03 - 01)), Some(d("2333.33")));
        assert_eq!(p(date!(2027 - 03 - 29)), Some(d("3500.00")));
        // 10,000 due 28 October 2026, paid 15 November: one month; paid 1 December: two.
        let paid =
            |on| late_payment("vat", d("10000"), date!(2026 - 10 - 28), &[(on, d("10000"))], date!(2027 - 06 - 01));
        assert_eq!(paid(date!(2026 - 11 - 15)), Some(d("116.67")));
        assert_eq!(paid(date!(2026 - 12 - 01)), Some(d("233.33")));
        // Paid on the due date: nothing; on the day after: the first month.
        assert_eq!(paid(date!(2026 - 10 - 28)), Some(d("0.00")));
        assert_eq!(paid(date!(2026 - 10 - 29)), Some(d("116.67")));
        // 6,000 on time and 4,000 on 10 December: 93.33.
        let parts = [(date!(2026 - 10 - 28), d("6000")), (date!(2026 - 12 - 10), d("4000"))];
        assert_eq!(
            late_payment("vat", d("10000"), date!(2026 - 10 - 28), &parts, date!(2027 - 06 - 01)),
            Some(d("93.33"))
        );
        // Corporate Tax had the monthly rule from August 2023.
        let ct = late_payment("ct", d("1200"), date!(2025 - 09 - 30), &[], date!(2025 - 12 - 01));
        assert_eq!(ct, Some(d("42.00")), "14 a month on 1 October, 1 November and 1 December");
    }

    #[test]
    fn late_payment_before_14_april_2026_follows_the_earlier_rule() {
        let p = |due, today| late_payment("vat", d("10000"), due, &[], today);
        // Due 28 January 2026: 2% on 29 January, 4% on 1 March and 29 March, then 14% a year from 29 April.
        let due = date!(2026 - 01 - 28);
        assert_eq!(p(due, date!(2026 - 01 - 28)), Some(d("0.00")));
        assert_eq!(p(due, date!(2026 - 01 - 29)), Some(d("200.00")));
        assert_eq!(p(due, date!(2026 - 03 - 01)), Some(d("600.00")));
        assert_eq!(p(due, date!(2026 - 03 - 29)), Some(d("1000.00")));
        assert_eq!(p(due, date!(2026 - 04 - 28)), Some(d("1000.00")));
        assert_eq!(p(due, date!(2026 - 04 - 29)), Some(d("1116.67")));
        // A charge on 13 April 2026 is the earlier 4%, one on 14 April the new twelfth of 14%.
        assert_eq!(p(date!(2026 - 03 - 12), date!(2026 - 04 - 13)), Some(d("600.00")));
        assert_eq!(p(date!(2026 - 03 - 13), date!(2026 - 04 - 14)), Some(d("316.67")));
        // Paid on 28 February, before the first 4%: only the 2%.
        let paid = late_payment("vat", d("10000"), due, &[(date!(2026 - 02 - 28), d("10000"))], date!(2026 - 12 - 01));
        assert_eq!(paid, Some(d("200.00")));
        // From the first day of Cabinet Decision 49/2021: 2% and 57 times 4% to 13 April 2026.
        assert_eq!(p(date!(2021 - 06 - 28), date!(2026 - 04 - 13)), Some(d("23000.00")));
        // Due before 28 June 2021 (the 2017 schedule): no estimate.
        assert_eq!(p(date!(2021 - 06 - 26), date!(2026 - 06 - 01)), None);
        assert!(p(date!(2021 - 06 - 27), date!(2026 - 06 - 01)).is_some());
    }

    #[test]
    fn credits_lapse_five_years_after_their_period() {
        assert_eq!(expiry(date!(2026 - 03 - 31)), date!(2031 - 03 - 31));
        assert_eq!(expiry(date!(2028 - 02 - 29)), date!(2033 - 02 - 28));
        // 1,000 from the quarter ending 31 March 2026: usable on 31 March 2031, lapsed on 1 April 2031.
        let q1 = assessed(
            date!(2026 - 01 - 01),
            date!(2026 - 03 - 31),
            date!(2026 - 04 - 28),
            "-1000",
            date!(2026 - 04 - 20),
        );
        let entries = vec![q1.clone()];
        assert_eq!(compute(&entries, date!(2031 - 03 - 31)).available("vat", date!(2031 - 03 - 31)), d("1000"));
        let later = compute(&entries, date!(2031 - 04 - 01));
        assert_eq!((later.available("vat", date!(2031 - 04 - 01)), later.lots[0].lapsed), (d("0"), d("1000")));
        assert_eq!(later.lots[0].state, "lapsed");
        // A refund of 400 leaves 600 on the same clock.
        let refund = entry("refund_requested", "vat", None, "400", date!(2027 - 01 - 10));
        let acc = compute(&[q1, refund], date!(2031 - 03 - 31));
        assert_eq!((acc.lots[0].remaining, acc.lots[0].expires_on), (d("600"), date!(2031 - 03 - 31)));
    }

    #[test]
    fn credits_offset_later_liabilities_and_refunds() {
        // January 2026 (monthly): -8,000 lot to 31 January 2031; February +3,000 offsets it; a refund of 2,000 paid.
        let jan = assessed(
            date!(2026 - 01 - 01),
            date!(2026 - 01 - 31),
            date!(2026 - 03 - 02),
            "-8000",
            date!(2026 - 02 - 20),
        );
        let feb = assessed(
            date!(2026 - 02 - 01),
            date!(2026 - 02 - 28),
            date!(2026 - 03 - 30),
            "3000",
            date!(2026 - 03 - 20),
        );
        let acc = compute(&[jan.clone(), feb.clone()], date!(2026 - 04 - 01));
        assert_eq!((acc.lots[0].remaining, acc.lots[0].expires_on), (d("5000"), date!(2031 - 01 - 31)));
        let o = acc.obligation("vat", date!(2026 - 02 - 01)).unwrap();
        assert_eq!((o.offset, o.outstanding, o.state), (d("3000"), d("0"), "paid"));
        let request = entry("refund_requested", "vat", None, "2000", date!(2026 - 05 - 01));
        let decided = Entry {
            refund_id: Some(request.id),
            ..entry("refund_decided", "vat", None, "2000", date!(2026 - 06 - 01))
        };
        let paid =
            Entry { refund_id: Some(request.id), ..entry("refund_paid", "vat", None, "2000", date!(2026 - 06 - 10)) };
        let all = [jan, feb, request, decided, paid];
        let acc = compute(&all, date!(2031 - 01 - 31));
        assert_eq!((acc.lots[0].remaining, acc.refunds[0].status), (d("3000"), "paid"));
        // On 1 February 2031 what is left has lapsed.
        let acc = compute(&all, date!(2031 - 02 - 01));
        assert_eq!((acc.lots[0].lapsed, acc.available("vat", date!(2031 - 02 - 01))), (d("3000"), d("0")));
    }

    #[test]
    fn a_refused_refund_comes_back_on_its_clock() {
        let q = assessed(
            date!(2026 - 01 - 01),
            date!(2026 - 03 - 31),
            date!(2026 - 04 - 28),
            "-5000",
            date!(2026 - 04 - 20),
        );
        let request = entry("refund_requested", "vat", None, "5000", date!(2026 - 05 - 01));
        let decided = Entry {
            refund_id: Some(request.id),
            ..entry("refund_decided", "vat", None, "3500", date!(2026 - 07 - 01))
        };
        let acc = compute(&[q, request, decided], date!(2026 - 08 - 01));
        assert_eq!(
            (acc.lots[0].remaining, acc.lots[0].refunded, acc.refunds[0].approved),
            (d("1500"), d("3500"), Some(d("3500")))
        );
    }

    /// A refund of 5,000 approved at 4,000 and paid in two parts: decided until the last part is in, then paid. The
    /// 1,000 refused is credit again on the clock of its quarter (usable to 31 March 2031, lapsed the next day); paid
    /// before the decision is recorded, it is paid once the decision is in.
    #[test]
    fn a_refund_paid_in_parts_is_paid_with_its_last_part() {
        let q = assessed(
            date!(2026 - 01 - 01),
            date!(2026 - 03 - 31),
            date!(2026 - 04 - 28),
            "-5000",
            date!(2026 - 04 - 20),
        );
        let request = entry("refund_requested", "vat", None, "5000", date!(2026 - 05 - 01));
        let id = request.id;
        let answer =
            |e: &str, amount: &str, on: Date| Entry { refund_id: Some(id), ..entry(e, "vat", None, amount, on) };
        let decided = answer("refund_decided", "4000", date!(2026 - 06 - 01));
        let first = answer("refund_paid", "1500", date!(2026 - 06 - 10));
        let mut all = vec![q, request.clone(), decided.clone(), first];
        let r = |acc: &Account| (acc.refunds[0].status, acc.refunds[0].paid, acc.refunds[0].paid_on);
        let acc = compute(&all, date!(2026 - 07 - 01));
        assert_eq!(r(&acc), ("decided", d("1500"), Some(date!(2026 - 06 - 10))));
        all.push(answer("refund_paid", "2500", date!(2026 - 07 - 10)));
        let acc = compute(&all, date!(2031 - 03 - 31));
        assert_eq!(r(&acc), ("paid", d("4000"), Some(date!(2026 - 07 - 10))));
        assert_eq!(acc.available("vat", date!(2031 - 03 - 31)), d("1000"));
        let acc = compute(&all, date!(2031 - 04 - 01));
        assert_eq!((acc.lots[0].state, acc.lots[0].lapsed), ("lapsed", d("1000")));
        // The money came before the decision was recorded: submitted while not all of the request is paid.
        let early = vec![all[0].clone(), request, answer("refund_paid", "4000", date!(2026 - 05 - 20))];
        assert_eq!(compute(&early, date!(2026 - 05 - 25)).refunds[0].status, "submitted");
        let mut decided_late = early.clone();
        decided_late.push(Entry { on_date: date!(2026 - 06 - 15), ..decided });
        assert_eq!(compute(&decided_late, date!(2026 - 06 - 15)).refunds[0].status, "paid");
    }

    #[test]
    fn payments_settle_and_overpayments_become_credit() {
        let q = assessed(
            date!(2026 - 07 - 01),
            date!(2026 - 09 - 30),
            date!(2026 - 10 - 28),
            "10000",
            date!(2026 - 10 - 20),
        );
        let first = entry("payment", "vat", Some(date!(2026 - 07 - 01)), "6000", date!(2026 - 10 - 28));
        let acc = compute(&[q.clone(), first.clone()], date!(2026 - 11 - 01));
        let o = acc.obligation("vat", date!(2026 - 07 - 01)).unwrap();
        assert_eq!((o.outstanding, o.state, o.penalty_estimate), (d("4000"), "overdue", Some(d("46.67"))));
        let second = entry("payment", "vat", Some(date!(2026 - 07 - 01)), "4000", date!(2026 - 12 - 10));
        let acc = compute(&[q.clone(), first.clone(), second], date!(2027 - 01 - 01));
        let o = acc.obligation("vat", date!(2026 - 07 - 01)).unwrap();
        assert_eq!(
            (o.outstanding, o.state, o.settled_on, o.penalty_estimate),
            (d("0"), "paid", Some(date!(2026 - 12 - 10)), Some(d("93.33")))
        );
        let over = entry("payment", "vat", Some(date!(2026 - 07 - 01)), "4500", date!(2026 - 12 - 10));
        let acc = compute(&[q, first, over], date!(2027 - 01 - 01));
        assert_eq!((acc.lots.len(), acc.lots[0].remaining, acc.lots[0].source), (1, d("500"), "overpayment"));
        // A penalty the FTA charged is owed too, and a later credit pays it.
        let filed = assessed(
            date!(2026 - 10 - 01),
            date!(2026 - 12 - 31),
            date!(2027 - 01 - 28),
            "1000",
            date!(2027 - 01 - 20),
        );
        let penalty = entry("penalty", "vat", Some(date!(2026 - 10 - 01)), "1000", date!(2027 - 02 - 15));
        let credit = assessed(
            date!(2027 - 01 - 01),
            date!(2027 - 03 - 31),
            date!(2027 - 04 - 28),
            "-5000",
            date!(2027 - 04 - 10),
        );
        let acc = compute(&[filed, penalty, credit], date!(2027 - 05 - 01));
        let o = acc.obligation("vat", date!(2026 - 10 - 01)).unwrap();
        assert_eq!((o.outstanding, o.offset, acc.lots[0].remaining), (d("0"), d("2000"), d("3000")));
    }

    #[test]
    fn a_payment_dated_before_the_filing_was_recorded_counts() {
        // Paid on 20 October, the return marked filed here on 30 October (due 28 October): paid on time, and a credit
        // of the account is not used for it.
        let credit = assessed(
            date!(2026 - 04 - 01),
            date!(2026 - 06 - 30),
            date!(2026 - 07 - 28),
            "-500",
            date!(2026 - 07 - 20),
        );
        let q = assessed(
            date!(2026 - 07 - 01),
            date!(2026 - 09 - 30),
            date!(2026 - 10 - 28),
            "10000",
            date!(2026 - 10 - 30),
        );
        let paid = entry("payment", "vat", Some(date!(2026 - 07 - 01)), "10000", date!(2026 - 10 - 20));
        let acc = compute(&[credit, q, paid], date!(2027 - 01 - 01));
        let o = acc.obligation("vat", date!(2026 - 07 - 01)).unwrap();
        assert_eq!(
            (o.outstanding, o.offset, o.state, o.settled_on, o.penalty_estimate),
            (d("0"), d("0"), "paid", Some(date!(2026 - 10 - 20)), Some(d("0.00")))
        );
        assert_eq!(acc.available("vat", date!(2027 - 01 - 01)), d("500"));
    }
}
