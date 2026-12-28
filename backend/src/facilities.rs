//! Bank facilities (B082-B084): credit lines with a limit; loans with their schedules (term loans, and trust receipts
//! that settle an import bill); letters of credit for purchase orders; bank guarantees issued for the company or
//! received from suppliers. Money they move reaches the books as bank lines matched to them (`bank::match_facility`,
//! `plan`): a loan's drawdown and instalments, a margin held or released, the bank's charges. What moves no money is
//! posted here (`postings`): a loan's interest accrued month by month, a margin used when a guarantee is invoked. A bill
//! the bank paid with a loan is paid from the borrowings account (`expenses::BillPayment` method `loan`).
use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration};
use uuid::Uuid;

use crate::AppState;
use crate::access::Area;
use crate::bank::Split;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{self, PostLine, Posting, acct};
use crate::validate::{self as v, Edit, Errors, Input};

/// `line`: a credit line with a limit the others draw on; `loan`; `lc`: a letter of credit; `guarantee`.
pub const KINDS: [&str; 4] = ["line", "loan", "lc", "guarantee"];
/// How a loan is repaid: equal instalments, equal principal, all at maturity (a trust receipt), or the bank's own
/// schedule typed in.
const METHODS: [&str; 4] = ["annuity", "equal", "bullet", "custom"];
/// Interest of a period: a twelfth of the yearly rate a month (30/360), or by days over 360 or 365.
const DAY_COUNTS: [&str; 3] = ["30/360", "act/360", "act/365"];
const GUARANTEE_KINDS: [&str; 8] =
    ["performance", "advance_payment", "tender", "retention", "financial", "customs", "labour", "other"];
/// What a bank line moves (`plan`): a loan's money drawn or repaid, a margin held or released, a charge of the bank, or
/// what the bank paid on an invoked guarantee beyond its margin.
pub const PARTS: [&str; 6] = ["drawdown", "instalment", "margin", "release", "charge", "invocation"];
/// Events (`EventIn`): of a letter of credit, a guarantee, or a loan paying a bill.
const EVENTS: [&str; 11] = [
    "amended",
    "documents",
    "settled",
    "trust_receipt",
    "bill_paid",
    "extended",
    "released",
    "invoked",
    "claimed",
    "expired",
    "cancelled",
];
/// A facility's expiry or maturity this close: a notice in the bell and a weekly email (`send_reminders`).
const REMIND_DAYS: i64 = 30;

/// The facility a bank line moves money of (`bank::TxData::facility`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Ref {
    pub id: Uuid,
    pub part: String,
    /// A loan's final settlement: the principal the app still showed beyond the bank's, booked against interest
    /// (`plan`), so interest earlier instalments overstated is trued up here (`trued_up`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trued_up: Option<Decimal>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub payoff: bool,
}

fn legacy_periods() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct FacilityData {
    /// Existing facilities keep their original schedules and closed accruals.
    #[serde(default = "legacy_periods")]
    legacy_periods: bool,
    pub name: String,
    /// The bank (a received guarantee: the bank that issued it).
    pub bank: String,
    /// The bank's number of the loan, credit or guarantee.
    pub reference: Option<String>,
    /// The bank-module account its money moves through (suggestions look for it there).
    pub account_id: Option<Uuid>,
    /// The credit line it draws on (`utilisation`).
    pub line_id: Option<Uuid>,
    pub currency: String,
    /// AED per unit when not in AED (a letter of credit or guarantee in dollars).
    pub rate: Option<Decimal>,
    /// A line's limit, a loan's principal (AED), a credit's or guarantee's amount.
    pub amount: Decimal,
    /// Opened, issued, or the day a loan is drawn and starts accruing interest.
    pub start: String,
    /// Expiry, or a loan's maturity.
    pub expiry: Option<String>,
    pub notes: Option<String>,
    pub loan: Option<LoanTerms>,
    /// A letter of credit's supplier and purchase order.
    pub supplier: Option<String>,
    pub purchase_order_id: Option<Uuid>,
    /// A guarantee: `issued` (for the company, a contingent liability) or `received` (from a supplier, a memo).
    pub direction: Option<String>,
    pub guarantee_kind: Option<String>,
    /// The beneficiary of an issued guarantee, or who gave a received one.
    pub counterparty: Option<String>,
    /// The last day a claim may be made under it.
    pub claim_expiry: Option<String>,
    /// The order, project or contract it secures (`files` link kinds).
    pub link: Option<crate::files::RecordLink>,
    /// The cash margin the bank holds, a percentage of the amount (restricted cash, the 1190 role).
    pub margin_percent: Decimal,
    /// A guarantee's commission, a percentage a year, charged every `commission_months`.
    pub commission_percent: Decimal,
    pub commission_months: u32,
    pub events: Vec<Event>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LoanTerms {
    /// Percent a year.
    pub rate: Decimal,
    pub method: String,
    /// Months between instalments (annuity, equal).
    pub every: u32,
    pub day_count: String,
    /// The bank's schedule (`custom`).
    pub schedule: Vec<Instalment>,
    /// The rate floats (EIBOR-linked): the schedule's interest is an estimate, and every repayment is matched with the
    /// interest from the bank's statement (`plan`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub variable: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Instalment {
    pub date: String,
    pub principal: Decimal,
    pub interest: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Event {
    pub kind: String,
    pub date: String,
    /// Amended, released, invoked or claimed amount; documents presented; a bill paid (in the bill's currency).
    pub amount: Option<Decimal>,
    /// A direct payment's denomination stays with the event, even once the bill is closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_currency: Option<String>,
    /// A new expiry (amended, extended), or the trust receipt's maturity.
    pub expiry: Option<String>,
    pub expense_id: Option<Uuid>,
    /// The bill's payment this event recorded (`trust_receipt`, `bill_paid`).
    pub payment_id: Option<Uuid>,
    /// The loan a trust receipt made.
    pub loan_id: Option<Uuid>,
    pub note: Option<String>,
    pub by: Option<String>,
}

pub struct Stored {
    pub id: Uuid,
    pub kind: String,
    pub data: FacilityData,
    pub updated_at: time::OffsetDateTime,
}

/// Money a facility expects to move (bank suggestions): signed as the line would be, in `currency`, on the account
/// with ledger code `code` when it names one.
pub struct Expected {
    pub id: Uuid,
    pub part: &'static str,
    pub label: String,
    pub amount: Decimal,
    pub currency: String,
    pub code: Option<String>,
    pub date: Date,
    /// Words the bank text may carry: the bank and the facility's reference.
    pub words: Vec<String>,
    /// A loan instalment's principal outstanding.
    pub outstanding: Option<Decimal>,
    /// A variable-rate loan's instalment: matched only with the interest of the bank's statement (`plan`).
    pub variable: bool,
}

/// A term loan's repayments never replenish the draw limit.
fn check_draw(loan: &Stored, m: &Moved, aed: Decimal, field: &'static str) -> AppResult<()> {
    if m.payoff.is_some() {
        return Err(AppError::field(field, "loan_repaid"));
    }
    if m.drawn + aed > loan.data.amount {
        return Err(AppError::field(field, "exceeds_facility"));
    }
    Ok(())
}

/// What matching a line does (`bank::match_facility`).
pub enum Plan {
    /// Post it across these accounts; a loan's final settlement with what it trues up (`Ref::trued_up`).
    Post(Vec<Split>, Option<Decimal>),
    /// Make it the bank's charge: a purchase of bank charges from the bank.
    Charge { supplier: String, treatment: String },
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "bank_facilities.data",
    aad: "bank_facilities",
    select: "SELECT id, data FROM bank_facilities WHERE company_id = $1",
    update: "UPDATE bank_facilities SET data = $2 WHERE id = $1",
}];

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Stored> {
    let id: Uuid = r.get("id");
    Ok(Stored {
        id,
        kind: r.get("kind"),
        data: open_doc(&ctx.dek, "bank_facilities", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        updated_at: r.get("updated_at"),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    let rows =
        sqlx::query("SELECT id, kind, data, updated_at FROM bank_facilities WHERE company_id = $1 ORDER BY created_at")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    let r = sqlx::query("SELECT id, kind, data, updated_at FROM bank_facilities WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// Writes a facility with its plaintext status and the date its reminders read: a new date reminds again.
async fn save(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, f: &Stored, insert: bool) -> AppResult<()> {
    crate::revisions::track(&mut *db, ctx, "bank_facilities", f.id, &f.data).await?;
    let (status, due) = (if closed(f) { "closed" } else { "open" }, reminder_date(f));
    let sealed = seal_doc(&ctx.dek, "bank_facilities", f.id, &f.data);
    let sql = if insert {
        "INSERT INTO bank_facilities (id, company_id, kind, status, expires_on, data) VALUES ($1, $2, $3, $4, $5, $6)"
    } else {
        "UPDATE bank_facilities SET status = $4, data = $6, updated_at = now(), \
         reminded_on = CASE WHEN expires_on IS DISTINCT FROM $5 THEN NULL ELSE reminded_on END, expires_on = $5 \
         WHERE id = $1 AND company_id = $2 AND kind = $3"
    };
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(f.id)
        .bind(ctx.id)
        .bind(&f.kind)
        .bind(status)
        .bind(due)
        .bind(sealed)
        .execute(db)
        .await?;
    Ok(())
}

/// One change of a facility at a time: two events recorded at once would each save over the other (a bank line matched
/// to it holds it too, `bank::match_facility`).
pub(crate) async fn hold(st: &AppState, id: Uuid) -> AppResult<crate::Lease> {
    crate::try_lock(&st.db, &format!("facility:{id}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "This facility is being changed right now; try again"))
}

/// A facility's name, for a file linked to it (B081).
pub(crate) async fn label(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    Ok(load(st, ctx, id).await?.data.name)
}

// ---------------------------------------------------------------------------
// Figures
// ---------------------------------------------------------------------------

fn day(s: &str) -> Option<Date> {
    v::parse_date(s)
}

/// AED per unit of the facility's currency.
fn fx(d: &FacilityData) -> Decimal {
    if d.currency == "AED" { Decimal::ONE } else { d.rate.unwrap_or(Decimal::ONE) }
}

/// Its expiry after the events that moved it (amended, extended).
fn expiry(d: &FacilityData) -> Option<Date> {
    d.events
        .iter()
        .rev()
        .find_map(|e| e.expiry.as_deref().filter(|_| e.kind != "trust_receipt"))
        .or(d.expiry.as_deref())
        .and_then(day)
}

fn has(d: &FacilityData, kinds: &[&str]) -> bool {
    d.events.iter().any(|e| kinds.contains(&e.kind.as_str()))
}

fn total(d: &FacilityData, kind: &str) -> Decimal {
    d.events.iter().filter(|e| e.kind == kind).filter_map(|e| e.amount).sum()
}

/// A letter of credit's or guarantee's amount after amendments.
fn face(d: &FacilityData) -> Decimal {
    d.events.iter().rev().find(|e| e.kind == "amended" && e.amount.is_some()).and_then(|e| e.amount).unwrap_or(d.amount)
}

/// What a guarantee still secures (released and invoked parts are gone), or a credit leaves undrawn.
fn open_amount(f: &Stored) -> Decimal {
    match f.kind.as_str() {
        "guarantee" => (face(&f.data) - total(&f.data, "released") - total(&f.data, "invoked")).max(Decimal::ZERO),
        "lc" => (face(&f.data) - total(&f.data, "documents")).max(Decimal::ZERO),
        _ => f.data.amount,
    }
}

fn closed(f: &Stored) -> bool {
    match f.kind.as_str() {
        "lc" => has(&f.data, &["settled", "trust_receipt", "expired", "cancelled"]),
        "guarantee" => has(&f.data, &["expired", "cancelled", "claimed"]) || open_amount(f).is_zero(),
        "loan" => has(&f.data, &["cancelled"]),
        _ => false,
    }
}

/// The plaintext date reminders read: a loan's maturity, a credit's or guarantee's expiry (the claim expiry when later).
fn reminder_date(f: &Stored) -> Option<Date> {
    if closed(f) {
        return None;
    }
    let claim = f.data.claim_expiry.as_deref().and_then(day);
    expiry(&f.data).max(claim)
}

/// Loan instalments still to pay from `from` to `to`, for the cash-flow forecast (B152): of each open loan, the
/// instalments the repayments so far have not covered (earliest first, as `expected` finds the next), in AED.
pub async fn instalments(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<Vec<(Date, Decimal, String)>> {
    let all = load_all(st, ctx).await?;
    if !all.iter().any(|f| f.kind == "loan") {
        return Ok(Vec::new());
    }
    let moved = moved(st, ctx).await?;
    let mut out = Vec::new();
    for f in all.iter().filter(|f| f.kind == "loan" && !closed(f)) {
        let m = moved.get(&f.id).cloned().unwrap_or_default();
        for (r, p, i) in remaining(&f.data, &m) {
            let Some(date) = day(&r.date) else { continue };
            if date <= to && !(p + i).is_zero() {
                out.push((date.max(from), p + i, f.data.name.clone()));
            }
        }
    }
    Ok(out)
}

/// Allocate principal and accrued interest independently, earliest first. Only variable-rate rows
/// use the count of interest payments because their scheduled amounts are estimates. The bank rounds each
/// instalment its own way: what principal, and fixed-rate interest, differ by in all, up to `SETTLEMENT_GAP`, is neither
/// the next instalment nor taken off it. The last row with principal asks all that is left of it; interest stays on
/// 2620 until the last repayment.
fn remaining(d: &FacilityData, m: &Moved) -> impl Iterator<Item = (Instalment, Decimal, Decimal)> {
    let mut principal = m.repaid;
    let settled = closed_on(d, m).is_some();
    let variable = d.loan.as_ref().is_some_and(|t| t.variable);
    let mut applied = m.interest;
    let mut paid = m.interest_paid;
    let payoff = m.payoff.is_some();
    let rows = schedule(d);
    let last = rows.iter().rposition(|r| !r.principal.is_zero());
    // What the rows before the last were repaid short of their principal (negative: beyond it) and still count as paid.
    let mut carried = Decimal::ZERO;
    rows.into_iter().enumerate().map(move |(i, row)| {
        let p = row.principal.min(principal);
        principal -= p;
        let left = row.principal - p;
        let principal_due = if payoff || left.is_zero() {
            Decimal::ZERO
        } else if Some(i) == last {
            (left + carried).max(Decimal::ZERO)
        } else if p > Decimal::ZERO && left <= SETTLEMENT_GAP {
            carried += left;
            Decimal::ZERO
        } else if p <= SETTLEMENT_GAP {
            carried -= p;
            row.principal
        } else {
            left
        };
        let interest = if settled {
            Decimal::ZERO
        } else if !variable {
            let used = row.interest.min(applied);
            applied -= used;
            let left = row.interest - used;
            if left.is_zero() || (used > Decimal::ZERO && principal_due.is_zero() && left <= SETTLEMENT_GAP) {
                Decimal::ZERO
            } else if used <= SETTLEMENT_GAP {
                row.interest
            } else {
                left
            }
        } else if !row.interest.is_zero() && paid > 0 {
            paid -= 1;
            Decimal::ZERO
        } else {
            row.interest
        };
        (row, principal_due, interest)
    })
}

/// A loan's schedule: its instalments with what each repays and its interest.
pub fn schedule(d: &FacilityData) -> Vec<Instalment> {
    let (Some(t), Some(start), Some(end)) = (&d.loan, day(&d.start), d.expiry.as_deref().and_then(day)) else {
        return Vec::new();
    };
    if t.method == "custom" {
        return t.schedule.clone();
    }
    let rate = t.rate / Decimal::ONE_HUNDRED;
    // 30/360 counts a regular month as 30 days, including one ending on the last day
    // of February. Only a short final period needs a fraction of a month.
    let period = |from: Date, to: Date, months: u32, regular: bool| {
        let days = Decimal::from((to - from).whole_days());
        match t.day_count.as_str() {
            "act/360" => (days, Decimal::from(360)),
            "act/365" => (days, Decimal::from(365)),
            _ if d.legacy_periods || regular => (Decimal::from(months), Decimal::from(12)),
            _ => {
                let months = (to.year() - from.year()) * 12 + to.month() as i32 - from.month() as i32;
                let days = 30 * months + i32::from(to.day().min(30)) - i32::from(from.day().min(30));
                (Decimal::from(days), Decimal::from(360))
            }
        }
    };
    let principal = d.amount;
    if t.method == "bullet" {
        let months = ((end.year() - start.year()) * 12 + end.month() as i32 - start.month() as i32).max(1) as u32;
        return vec![Instalment {
            date: end.to_string(),
            principal,
            interest: {
                let (units, year) =
                    period(start, end, months, crate::expenses::add_months(start, months as i32) == end);
                round2(principal * rate * units / year)
            },
        }];
    }
    let every = t.every.max(1);
    let mut dates = Vec::new();
    let mut k = 1;
    loop {
        let due = crate::expenses::add_months(start, (k * every) as i32);
        if due >= end || dates.len() >= 600 {
            dates.push(end);
            break;
        }
        dates.push(due);
        k += 1;
    }
    let n = dates.len();
    // Discount backwards. A stub at maturity has its own discount factor, and even a
    // century of annual payments at 100% never needs an unbounded growth factor.
    let periods: Vec<_> = dates
        .iter()
        .enumerate()
        .map(|(i, &to)| {
            let from = if i == 0 { start } else { dates[i - 1] };
            let regular = crate::expenses::add_months(start, ((i + 1) as u32 * every) as i32) == to;
            period(from, to, every, regular)
        })
        .collect();
    let equal = t.method == "equal";
    let payment = if equal || rate.is_zero() {
        round2(principal / Decimal::from(n))
    } else {
        let value = periods.iter().rev().try_fold(Decimal::ZERO, |pv, &(units, year)| {
            let r =
                if d.legacy_periods { rate * Decimal::from(every) / Decimal::from(12) } else { rate * units / year };
            pv.checked_add(Decimal::ONE)?.checked_div(Decimal::ONE + r)
        });
        let Some(payment) = value.and_then(|pv| principal.checked_div(pv)) else { return Vec::new() };
        round2(payment)
    };
    let (mut owed, mut out) = (principal, Vec::with_capacity(n));
    for (i, due) in dates.into_iter().enumerate() {
        let (units, year) = periods[i];
        let i_k = round2(owed * rate * units / year);
        let p_k = if i + 1 == n {
            owed
        } else if equal {
            payment.min(owed)
        } else {
            (payment - i_k).clamp(Decimal::ZERO, owed)
        };
        out.push(Instalment { date: due.to_string(), principal: p_k, interest: i_k });
        owed -= p_k;
    }
    out
}

/// Interest as it accrues (IAS 23, accruals basis): each instalment's interest over its period by days, a share at each
/// month end in it and the rest on its due date (`ledger::spread`); nothing after the loan is repaid (`until`).
pub fn accruals(d: &FacilityData, until: Option<Date>) -> Vec<(Date, Decimal)> {
    let Some(start) = day(&d.start) else { return Vec::new() };
    let mut from = start;
    let mut out = Vec::new();
    for row in schedule(d) {
        let Some(due) = day(&row.date) else { continue };
        if due > from && !row.interest.is_zero() {
            out.extend(ledger::spread(row.interest, from.next_day().unwrap_or(from), due));
        }
        from = due;
    }
    out.retain(|(d, _)| until.is_none_or(|u| *d <= u));
    out
}

/// What the lines matched to a facility moved, in AED: a loan's money drawn (lines, and bills it paid), principal and
/// interest repaid, its last repayment; the margin held.
#[derive(Default, Debug, Clone)]
pub struct Moved {
    pub drawn: Decimal,
    pub repaid: Decimal,
    /// Interest paid out of 2620 (what accrued).
    pub interest: Decimal,
    /// Variable-rate repayments that paid interest: each pays one scheduled row's (`remaining`).
    pub interest_paid: usize,
    pub payoff: Option<Date>,
    pub last_repaid: Option<(Date, time::OffsetDateTime)>,
    pub margin: Decimal,
    pub charges: usize,
    pub lines: Vec<(Date, String, Decimal)>,
}

/// The accounts reserved for facilities (`ledger::ROLE_ACCOUNTS`): borrowings, accrued interest, interest expense and
/// margin deposits, at the company's codes.
struct Roles {
    borrowings: String,
    accrued: String,
    interest: String,
    margin: String,
}

impl Roles {
    fn of(custom: &[ledger::CustomAccount]) -> AppResult<Self> {
        Ok(Self {
            borrowings: ledger::role_code_for(custom, acct::BORROWINGS)?,
            accrued: ledger::role_code_for(custom, acct::ACCRUED_INTEREST)?,
            interest: ledger::role_code_for(custom, acct::INTEREST_EXPENSE)?,
            margin: ledger::role_code_for(custom, acct::MARGIN_DEPOSITS)?,
        })
    }
}

/// The company's loans and the bank lines that moved them, to read their principal on any day (`ledger::Books`).
#[derive(Default)]
pub(crate) struct Loans {
    loans: Vec<Stored>,
    lines: Vec<BankLine>,
    roles: Option<Roles>,
}

impl Loans {
    pub(crate) async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Self> {
        let mut loans = load_all(st, ctx).await?;
        loans.retain(|f| f.kind == "loan");
        if loans.is_empty() {
            return Ok(Self::default());
        }
        let roles = Roles::of(&ledger::settings(st, ctx).await?.accounts).ok();
        Ok(Self { loans, lines: crate::bank::facility_lines(st, ctx).await?, roles })
    }

    /// The principal outstanding on `on`: due within twelve months, and later (IAS 1.69).
    pub(crate) fn principal(&self, expenses: &[crate::expenses::StoredExpense], on: Date) -> (Decimal, Decimal) {
        if self.loans.is_empty() {
            return Default::default();
        }
        let moved = moved_of(&self.lines, expenses, self.roles.as_ref(), Some(on));
        let figures = self.loans.iter().filter_map(|f| Some(loan_figures(&f.data, moved.get(&f.id)?, on)));
        figures.fold(Default::default(), |(short, long), (all, current, _)| (short + current, long + all - current))
    }
}

/// `bank::facility_lines`: the facility and part a bank line is matched to, its day, when it was matched, its AED and its
/// split.
type BankLine = (Ref, Date, time::OffsetDateTime, Decimal, Vec<Split>);

async fn moved(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, Moved>> {
    moved_through(st, ctx, None).await
}

async fn moved_through(st: &AppState, ctx: &CompanyCtx, through: Option<Date>) -> AppResult<HashMap<Uuid, Moved>> {
    let roles = Roles::of(&ledger::settings(st, ctx).await?.accounts).ok();
    let lines = crate::bank::facility_lines(st, ctx).await?;
    Ok(moved_of(&lines, &crate::expenses::load_range(st, ctx, None, None).await?, roles.as_ref(), through))
}

fn moved_of(
    lines: &[BankLine],
    expenses: &[crate::expenses::StoredExpense],
    roles: Option<&Roles>,
    through: Option<Date>,
) -> HashMap<Uuid, Moved> {
    let mut out: HashMap<Uuid, Moved> = HashMap::new();
    for (r, date, matched, aed, splits) in lines {
        let (date, matched, aed) = (*date, *matched, *aed);
        if through.is_some_and(|on| date > on) {
            continue;
        }
        let m = out.entry(r.id).or_default();
        m.lines.push((date, r.part.clone(), aed));
        let on = |code: Option<&str>| {
            splits.iter().filter(|s| Some(s.account.as_str()) == code).map(|s| s.amount).sum::<Decimal>()
        };
        match r.part.as_str() {
            "drawdown" => m.drawn += aed,
            "instalment" => {
                if r.payoff {
                    m.payoff = Some(date);
                }
                m.repaid += on(roles.map(|x| x.borrowings.as_str()));
                let interest = on(roles.map(|x| x.accrued.as_str()));
                m.interest += interest;
                m.interest_paid += usize::from(!(interest + on(roles.map(|x| x.interest.as_str()))).is_zero());
                m.last_repaid = m.last_repaid.max(Some((date, matched)));
            }
            "margin" => m.margin -= aed,
            "release" => m.margin -= aed,
            "charge" => m.charges += 1,
            _ => {}
        }
    }
    // Bills a loan paid (a trust receipt): drawn by paying the supplier.
    for e in expenses {
        for p in e.data.paid().iter().filter(|p| p.method == "loan") {
            if through.is_some_and(|on| day(&p.date).is_none_or(|d| d > on)) {
                continue;
            }
            if let Some(id) = p.by {
                let aed = round2(p.amount * p.rate.unwrap_or_else(|| e.data.fx()));
                out.entry(id).or_default().drawn += aed;
            }
        }
    }
    out
}

fn check_draw_undo(m: &Moved) -> AppResult<()> {
    if m.last_repaid.is_some() {
        return Err(AppError::conflict("facility_used", "Undo the loan repayments first"));
    }
    Ok(())
}

/// The caller holds the facility through the line update. Even a repayment of
/// interest alone can affect the principal and accrued interest of the next one.
pub(crate) async fn ensure_reset(
    st: &AppState,
    ctx: &CompanyCtx,
    r: &Ref,
    date: Date,
    matched: time::OffsetDateTime,
    amount: Decimal,
) -> AppResult<()> {
    let mut m = moved(st, ctx).await?.remove(&r.id).unwrap_or_default();
    if r.payoff {
        let f = load(st, ctx, r.id).await?;
        check_later_accruals(st, ctx, &f.data, date).await?;
    }
    match r.part.as_str() {
        "margin" | "release" => {
            let f = load(st, ctx, r.id).await?;
            if matches!(f.kind.as_str(), "lc" | "guarantee") {
                check_invocation_dates(st, ctx, &f, date).await?;
                m.lines.push((date, r.part.clone(), -amount));
                margin_limits(&f, &m)
                    .map_err(|_| AppError::conflict("facility_used", "Undo the dependent bank lines first"))?;
            }
            Ok(())
        }
        "drawdown" => check_draw_undo(&m),
        "instalment" if m.last_repaid.is_some_and(|last| (date, matched) < last) => {
            Err(AppError::conflict("facility_used", "Undo the later loan repayments first"))
        }
        _ => Ok(()),
    }
}

/// A loan's figures on `day`: principal outstanding, of it due within the next 12 months (current, IAS 1.69), interest
/// accrued and not paid.
fn loan_figures(d: &FacilityData, m: &Moved, on: Date) -> (Decimal, Decimal, Decimal) {
    let outstanding = (m.drawn - m.repaid).max(Decimal::ZERO);
    let rows = schedule(d);
    let year = crate::expenses::add_months(on, 12);
    // What the schedule asks for in the next 12 months, after what was repaid ahead of it.
    let mut ahead = m.repaid;
    let mut current = Decimal::ZERO;
    for r in &rows {
        let p = r.principal.min(ahead);
        ahead -= p;
        if day(&r.date).is_some_and(|d| d <= year) {
            current += r.principal - p;
        }
    }
    let accrued: Decimal = accruals(d, closed_on(d, m)).iter().filter(|(x, _)| *x <= on).map(|x| x.1).sum();
    (outstanding, current.min(outstanding), accrued - m.interest)
}

async fn check_later_accruals(st: &AppState, ctx: &CompanyCtx, d: &FacilityData, date: Date) -> AppResult<()> {
    crate::filings::ensure_unlocked_all(
        &st.db,
        ctx.id,
        accruals(d, None).into_iter().map(|x| x.0).filter(|day| *day > date),
    )
    .await
}

/// The day a loan was repaid in full: no interest accrues after it.
fn closed_on(d: &FacilityData, m: &Moved) -> Option<Date> {
    m.payoff.or_else(|| (m.repaid >= d.amount && !d.amount.is_zero()).then_some(m.last_repaid).flatten().map(|x| x.0))
}

/// Date, margin used and remaining debit of each invocation. The margin is what its lines held that day less what
/// earlier invocations took (`postings`: Dr 7900, Cr 1190); the bank's line pays the rest (`invocation`).
fn invocation_parts(f: &Stored, m: &Moved) -> Vec<(Date, Decimal, Decimal)> {
    let mut invoked: Vec<(Date, Decimal)> =
        f.data.events.iter().filter(|e| e.kind == "invoked").filter_map(|e| Some((day(&e.date)?, e.amount?))).collect();
    invoked.sort_by_key(|x| x.0);
    let mut taken = Decimal::ZERO;
    let mut out = Vec::with_capacity(invoked.len());
    for (date, amount) in invoked {
        // A margin line is money out (placed), a release money in.
        let placed: Decimal =
            m.lines.iter().filter(|(d, p, _)| *d <= date && (p == "margin" || p == "release")).map(|x| -x.2).sum();
        let claim = round2(amount * fx(&f.data));
        let used = claim.min(placed - taken).max(Decimal::ZERO);
        taken += used;
        out.push((date, used, claim - used));
    }
    out
}

/// A claim is paid out of the margin first, then by bank debits. Check each
/// date so neither future claims nor deposits can fund an earlier movement.
fn margin_limits(f: &Stored, m: &Moved) -> Result<(), &'static str> {
    let mut changes = BTreeMap::<Date, (Decimal, Decimal)>::new();
    for (date, part, amount) in &m.lines {
        match part.as_str() {
            "margin" | "release" | "settlement" => changes.entry(*date).or_default().0 -= amount,
            "invocation" => changes.entry(*date).or_default().1 += amount,
            _ => {}
        }
    }
    for (date, used, debit) in invocation_parts(f, m) {
        let change = changes.entry(date).or_default();
        change.0 -= used;
        change.1 += debit;
    }
    let (mut held, mut unpaid) = (Decimal::ZERO, Decimal::ZERO);
    for (margin, claim) in changes.into_values() {
        held += margin;
        unpaid += claim;
        if held < Decimal::ZERO {
            return Err("exceeds_margin");
        }
        if unpaid < Decimal::ZERO {
            return Err("exceeds_invocation");
        }
    }
    Ok(())
}

/// Adjusting the margin or an invocation can change a later invocation's posting.
async fn check_invocation_dates(st: &AppState, ctx: &CompanyCtx, f: &Stored, from: Date) -> AppResult<()> {
    let dates =
        f.data.events.iter().filter(|e| e.kind == "invoked").filter_map(|e| day(&e.date)).filter(|&d| d >= from);
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates).await
}

/// A positive difference on the margin role means the bank covered part of a bill
/// from its LC deposit. Identify it by the presented bill, never by amount or name.
pub(crate) async fn settlement(
    st: &AppState,
    ctx: &CompanyCtx,
    bill: Uuid,
    date: Date,
    amount: Decimal,
) -> AppResult<(Ref, crate::Lease)> {
    let invalid = || AppError::field("links", "facility_part");
    let presented = |f: &Stored| {
        f.kind == "lc"
            && f.data
                .events
                .iter()
                .any(|e| e.kind == "documents" && e.expense_id == Some(bill) && day(&e.date).is_some_and(|d| d <= date))
    };
    let credits: Vec<_> = load_all(st, ctx).await?.into_iter().filter(presented).collect();
    let [credit] = credits.as_slice() else { return Err(invalid()) };
    let id = credit.id;
    let lease = hold(st, id).await?;
    let result = async {
        if !presented(&load(st, ctx, id).await?) {
            return Err(invalid());
        }
        let mut m = moved(st, ctx).await?.remove(&id).unwrap_or_default();
        m.lines.push((date, "settlement".into(), amount));
        margin_limits(credit, &m).map_err(|code| AppError::field("links", code))?;
        Ok(())
    }
    .await;
    if let Err(e) = result {
        lease.release().await;
        return Err(e);
    }
    Ok((Ref { id, part: "settlement".into(), ..Default::default() }, lease))
}

/// The margin the bank still holds: placed, less released, less what invocations took (nothing of it comes back).
fn margin_held(f: &Stored, m: &Moved) -> Decimal {
    let held = m.margin - invocation_parts(f, m).iter().map(|x| x.1).sum::<Decimal>();
    m.lines.iter().filter(|x| x.1 == "settlement").fold(held, |balance, x| balance - x.2)
}

// ---------------------------------------------------------------------------
// Bank lines
// ---------------------------------------------------------------------------

/// A fils: what the app's principal of a loan may differ from the bank's and still be repaid in full.
const CENT: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
/// The most principal the bank's final settlement may leave of the app's, and the most the principal and a fixed rate's
/// interest paid may differ from the schedule's: the rounding of its schedule, AED 1.00.
const SETTLEMENT_GAP: Decimal = Decimal::ONE;
/// How many days before an instalment's due date the bank's final settlement may come and still be that instalment,
/// with no confirmation of what it leaves: a debit brought forward over a weekend or a holiday.
const PAYOFF_DAYS: i64 = 7;

/// What matching a line of `amount` (signed, in the account's `currency`) on `date` to facility `id` as `part` posts;
/// of a loan instalment, `interest`: the interest the bank's statement shows, `payoff`: the bank's final settlement, and
/// `book_gap`: what an early one leaves of the principal, which the user confirmed is the bank's figure.
pub async fn plan(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    part: &str,
    (date, amount): (Date, Decimal),
    (currency, _code): (&str, &str),
    (interest, payoff, book_gap): (Option<Decimal>, bool, Option<Decimal>),
) -> AppResult<Plan> {
    let invalid = |code: &'static str| AppError::field("links", code);
    let f = load(st, ctx, id).await.map_err(|_| invalid("invalid"))?;
    // A suggestion can predate cancellation. A fully invoked guarantee may
    // still need its bank debit, so this check is specific to cancelled loans.
    if f.kind == "loan" && closed(&f) {
        return Err(invalid("closed"));
    }
    let roles = Roles::of(&ledger::settings(st, ctx).await?.accounts)?;
    let money_in = amount > Decimal::ZERO;
    let x = amount.abs();
    let fits = match (f.kind.as_str(), part) {
        ("loan", "drawdown") => money_in,
        ("loan", "instalment") | ("lc" | "guarantee", "margin") | (_, "charge") => !money_in,
        // Only what the company had issued is claimed from it: a credit pays its bills, a received guarantee claims.
        ("guarantee", "invocation") => !money_in && f.data.direction.as_deref() != Some("received"),
        ("lc" | "guarantee", "release") => money_in,
        _ => false,
    };
    // shortcut: a facility's money moves through dirham accounts; a margin held in dollars would need its own rate.
    let loan_only = interest.is_some() || payoff || book_gap.is_some();
    if !fits || currency != "AED" || !PARTS.contains(&part) || (loan_only && part != "instalment") {
        return Err(invalid("facility_part"));
    }
    let mut m = moved(st, ctx).await?.remove(&id).unwrap_or_default();
    if (f.kind == "guarantee" && matches!(part, "margin" | "release" | "invocation"))
        || (f.kind == "lc" && matches!(part, "margin" | "release"))
    {
        if part == "invocation" {
            if !has(&f.data, &["invoked"]) {
                return Err(invalid("not_invoked"));
            }
        } else {
            check_invocation_dates(st, ctx, &f, date).await?;
        }
        m.lines.push((date, part.to_string(), amount));
        margin_limits(&f, &m).map_err(invalid)?;
    }
    let post = |account: &str, amount: Decimal| Split { account: account.into(), amount, ..Default::default() };
    Ok(match part {
        "drawdown" => {
            check_draw(&f, &m, x, "links")?;
            Plan::Post(vec![post(&roles.borrowings, x)], None)
        }
        "instalment" => {
            // Prior splits already consumed principal and accrued interest. A backdated payment
            // would reuse those later allocations in an earlier period.
            if m.last_repaid.is_some_and(|last| date < last.0) {
                return Err(invalid("repayment_order"));
            }
            let outstanding = (m.drawn - m.repaid).max(Decimal::ZERO);
            // Money drawn later repays nothing before it: repayments are matched in date order, so this day's balance
            // is what was drawn by then less all that was repaid.
            let drawn = moved_through(st, ctx, Some(date)).await?.remove(&id).unwrap_or_default().drawn;
            let next = remaining(&f.data, &m).find(|(_, p, i)| !(p + i).is_zero());
            if drawn.is_zero() {
                return Err(invalid("not_drawn")); // its drawdown is matched first
            }
            if outstanding.is_zero() {
                return Err(invalid("loan_repaid"));
            }
            // Principal and interest as the bank split them: the schedule's for exactly the instalment it asks next of
            // a fixed rate; anything else (a prepayment, an early payoff, less than due) and every repayment of a
            // variable rate, whose schedule only estimates the interest even when the bank keeps the instalment, only
            // with the interest from the bank's statement. Guessed, principal would be expensed or interest
            // capitalised, and principal repaid is not interest expenditure (IFRS 9 3.3.1; Decree-Law 47/2022 Art. 30).
            let variable = f.data.loan.as_ref().is_some_and(|t| t.variable);
            let interest = match interest {
                Some(i) if i.is_sign_negative() || i > x || i.scale() > 2 => return Err(invalid("out_of_range")),
                Some(i) => i,
                None => match next {
                    Some((_, p, i)) if !payoff && !variable && p + i == x && p <= outstanding + CENT => i,
                    _ => return Err(invalid("interest_required")),
                },
            };
            let principal = x - interest;
            // Repaid in full, the entry clears the whole principal (below).
            let full = payoff || outstanding - principal <= CENT;
            let booked = if full { outstanding } else { principal };
            if principal > outstanding + CENT || booked > (drawn - m.repaid).max(Decimal::ZERO) + CENT {
                return Err(invalid("exceeds_balance"));
            }
            // What a final settlement's own split leaves of the app's principal is what earlier instalments matched at
            // the schedule's split repaid short of the bank's (a variable rate's): interest charged beyond what was due,
            // trued up here. While an instalment is still due after the line, that much is more likely a prepayment or
            // an instalment marked by mistake, which would book what the bank still holds as negative interest
            // (Decree-Law 47/2022 Art. 30): refused unless the user confirms it. A bank debiting the last instalment a
            // few days early is not one (`PAYOFF_DAYS`).
            let gap = outstanding - principal;
            let later = || {
                let after = date.saturating_add(Duration::days(PAYOFF_DAYS));
                remaining(&f.data, &m)
                    .filter(|(_, p, i)| !(p + i).is_zero())
                    .any(|(r, ..)| day(&r.date).is_some_and(|d| d > after))
            };
            // The gap confirmed is the one booked, to the fils: the loan's principal moved since the user saw it, or
            // another figure, is asked again.
            if book_gap.is_some_and(|g| g != round2(gap))
                || (payoff && gap > SETTLEMENT_GAP && book_gap.is_none() && later())
            {
                return Err(invalid("principal_left"));
            }
            let mut parts = Vec::new();
            let mut trued_up = None;
            if full {
                check_later_accruals(st, ctx, &f.data, date).await?;
                // Repaid in full, to the fils or as the bank's final settlement: 2610 and 2620 clear, and what the
                // payment leaves beyond them is interest, what the bank charged beyond or short of what accrued
                // (IFRS 9 3.3.3). Nothing accrues after this day (`closed_on`).
                let left = accruals(&f.data, Some(date)).iter().map(|x| x.1).sum::<Decimal>() - m.interest;
                parts.push(post(&roles.borrowings, outstanding));
                parts.push(post(&roles.accrued, left));
                let mut trued = post(&roles.interest, x - outstanding - left);
                if gap > SETTLEMENT_GAP {
                    trued.note = Some(format!(
                        "{TRUED_NOTE}{} of principal the bank no longer held, booked against interest",
                        round2(gap)
                    ));
                    trued_up = Some(round2(gap)); // kept on the line: the 7150 split may net to nothing
                }
                parts.push(trued);
            } else {
                // Out of what accrued unpaid by this day, or by the due date of the instalment it pays (paid early);
                // beyond it the period's interest expense.
                let on = next.as_ref().and_then(|(r, ..)| day(&r.date)).map_or(date, |d| d.max(date));
                let owed = |on: Date| {
                    (accruals(&f.data, Some(on)).iter().map(|x| x.1).sum::<Decimal>() - m.interest).max(Decimal::ZERO)
                };
                let mut accrued = interest.min(owed(on));
                // A variable rate's schedule only estimates: the bank's interest settles all that accrued by the day it
                // is paid (or by the due date a few days later), and what it charged less comes off interest expense.
                if variable && !interest.is_zero() {
                    let by = if on <= date.saturating_add(Duration::days(PAYOFF_DAYS)) { on } else { date };
                    accrued = accrued.max(owed(by));
                }
                parts.push(post(&roles.borrowings, principal));
                parts.push(post(&roles.accrued, accrued));
                parts.push(post(&roles.interest, interest - accrued));
            }
            parts.retain(|p| !p.amount.is_zero());
            Plan::Post(parts, trued_up)
        }
        "margin" => {
            let most = round2(face(&f.data) * fx(&f.data));
            if m.margin + x > most {
                return Err(invalid("exceeds_facility"));
            }
            Plan::Post(vec![post(&roles.margin, x)], None)
        }
        "release" => {
            if x > margin_held(&f, &m) {
                return Err(invalid("exceeds_margin"));
            }
            Plan::Post(vec![post(&roles.margin, x)], None)
        }
        "invocation" => Plan::Post(vec![post(acct::OTHER_EXPENSES, x)], None),
        _ => Plan::Charge { supplier: f.data.bank.clone(), treatment: "standard".into() },
    })
}

/// `plan`'s note on a final settlement's interest split, before the amount it trued up.
const TRUED_NOTE: &str = "Final settlement: AED ";

/// What a final settlement matched before its line kept `Ref::trued_up` trued up: the amount in `plan`'s note.
fn noted_gap(splits: &[Split], interest: &str) -> Option<Decimal> {
    let noted = |x: &Split| x.note.as_deref()?.strip_prefix(TRUED_NOTE)?.split(' ').next()?.parse().ok();
    splits.iter().filter(|x| x.account == interest).find_map(noted)
}

/// A loan's final settlement that booked principal the app still showed against interest (`Ref::trued_up`), with the
/// share of that amount of each earlier Tax Period, the status of the return that covers the settlement period
/// (`filings::ct_status`) and whether that return is a Tax Group's.
#[derive(Serialize)]
pub(crate) struct TrueUp {
    pub loan: Uuid,
    pub name: String,
    pub date: String,
    pub amount: Decimal,
    pub status: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub group: bool,
    pub periods: Vec<Share>,
}

/// An earlier Tax Period's share of a true-up: its first day, the amount, the status of the return that covers that
/// period and whether that return is a Tax Group's.
#[derive(Serialize)]
pub(crate) struct Share {
    pub start: String,
    pub amount: Decimal,
    pub status: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub group: bool,
}

/// The final settlements dated within `within` of each loan (or of loan `only`) that trued up interest, each with the
/// share of every earlier Tax Period that has a Corporate Tax return (`filings::ct_applies`): in proportion to the
/// interest that period's instalments of the loan booked (Dr 2620 and 7150) of all its instalments before the
/// settlement. Instalments split by the schedule overstated their periods' interest expenditure, which those returns
/// deducted (Decree-Law 47/2022 Art. 30); the share of the settlement's own period, and of any before Corporate Tax,
/// stays where it was booked.
pub(crate) async fn trued_up(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &crate::filings::Settings,
    within: (Date, Date),
    only: Option<Uuid>,
) -> AppResult<Vec<TrueUp>> {
    let Ok(roles) = Roles::of(&ledger::settings(st, ctx).await?.accounts) else { return Ok(Vec::new()) };
    let lines = crate::bank::facility_lines(st, ctx).await?;
    let (mut out, mut groups) = (Vec::new(), None);
    for (r, d, _, _, splits) in &lines {
        let mine = r.part == "instalment" && (within.0..=within.1).contains(d) && only.is_none_or(|id| id == r.id);
        let Some(amount) = r.trued_up.or_else(|| noted_gap(splits, &roles.interest)).filter(|_| mine) else { continue };
        if groups.is_none() {
            groups = Some(crate::tax_group::memberships(st, ctx).await?);
        }
        let groups = groups.as_deref().unwrap_or_default();
        let status = |q: Date| crate::filings::ct_status(st, ctx, groups, crate::filings::ct_period(s, q));
        let own = crate::filings::ct_period(s, *d).start;
        let (mut total, mut by) = (Decimal::ZERO, BTreeMap::<Date, Decimal>::new());
        for (_, on, _, _, splits) in lines.iter().filter(|(e, on, ..)| e.id == r.id && e.part == "instalment" && on < d)
        {
            let interest: Decimal = splits
                .iter()
                .filter(|x| x.account == roles.accrued || x.account == roles.interest)
                .map(|x| x.amount)
                .sum();
            total += interest;
            let q = crate::filings::ct_period(s, *on).start;
            if q < own && crate::filings::ct_applies(s, q) {
                *by.entry(q).or_default() += interest;
            }
        }
        let mut periods = Vec::new();
        for (q, i) in by.into_iter().filter(|_| total > Decimal::ZERO) {
            let share = round2(amount * i / total);
            if share > Decimal::ZERO {
                let (status, group) = status(q).await?;
                periods.push(Share { start: q.to_string(), amount: share, status, group });
            }
        }
        let name = label(st, ctx, r.id).await.unwrap_or_default();
        let (status, group) = status(*d).await?;
        out.push(TrueUp { loan: r.id, name, date: d.to_string(), amount, status, group, periods });
    }
    Ok(out)
}

/// What a loan line just matched trued up of earlier Tax Periods (`trued_up`), for the match's response.
pub(crate) async fn match_warnings(
    st: &AppState,
    ctx: &CompanyCtx,
    r: Option<&Ref>,
    date: Date,
) -> AppResult<Vec<Value>> {
    let Some(r) = r.filter(|r| r.trued_up.is_some()) else { return Ok(Vec::new()) };
    let Some(s) = crate::filings::settings(&st.db, ctx.id).await? else { return Ok(Vec::new()) };
    Ok(trued_up(st, ctx, &s, (date, date), Some(r.id))
        .await?
        .into_iter()
        .filter(|t| !t.periods.is_empty())
        .map(|t| {
            let mut w =
                json!({ "code": "interest_trued_up", "amount": t.amount, "status": t.status, "periods": t.periods });
            if t.group {
                w["group"] = json!(true);
            }
            w
        })
        .collect())
}

/// What a match's true-up warning (`match_warnings`) asks of the user, in English for the assistant's card: each share
/// with whether its return is marked filed here, as information only (a return may be submitted outside the app);
/// what Art. 10(1) of the Executive Regulation of the Tax Procedures Law (Cabinet Decision 74/2023 as amended by
/// 17/2026) asks of an earlier return submitted to the FTA, and that one not submitted yet is corrected first; where a
/// share of the company's own earlier Tax Period is added back, which while the settlement period is a Tax Group's is no
/// return of this period (Decree-Law 47/2022 Art. 40(5)), and who corrects a Tax Group period's share, as the app
/// records it; the settlement period's return once approved or filed here; and the interest limitation (Art. 30). As
/// `trueUpNotes` in the web app.
pub(crate) fn advice(w: &Value) -> String {
    let shares = w["periods"].as_array().map(Vec::as_slice).unwrap_or_default();
    let group = |p: &Value| p["group"] == true;
    let listed: Vec<String> = shares
        .iter()
        .map(|p| {
            format!(
                "from {} AED {} ({}return {}marked filed here)",
                p["start"].as_str().unwrap_or(""),
                p["amount"].as_str().unwrap_or(""),
                if group(p) { "Tax Group " } else { "" },
                if p["status"] == "filed" { "" } else { "not " }
            )
        })
        .collect();
    let mut out = format!(
        ". AED {} of principal booked against interest trues up interest these earlier Tax Periods deducted: {}. Take a \
         share out of this period's taxable income with the Corporate Tax adjustment \"Less: other deductions\" only \
         where you add it back, as follows; then it is not taxed twice. A share you add back nowhere stays taxed in this \
         period. If an earlier return has been submitted to the FTA and correcting it raises its Payable Tax by \"more \
         than (10,000) ten thousand Dirhams\", \"submit a Voluntary Disclosure within (20) twenty Business Days from \
         the date when the Taxable Person became aware of the error\" (Executive Regulation of the Tax Procedures Law, \
         Art. 10(1)(a)). If by an amount \"equal to (10,000) ten thousand Dirhams or less\": \"If the Taxable Person is \
         obligated to submit a Tax Return to the Authority, correct the error in the Tax Return that has not become due \
         for submission for a previous Tax Period or in the Tax Return for the Tax Period in which the error has been \
         discovered, whichever is earlier\" (Art. 10(1)(b)(1)); \"in the event that there is no Tax Return through \
         which the error can be corrected according to subparagraph 1 of this Clause\", \"submit a Voluntary \
         Disclosure within (20) twenty Business Days from the date of becoming aware of the error\" (Art. \
         10(1)(b)(2)). To prepare a Voluntary Disclosure in the app, mark that return filed here first. If it has not \
         been submitted yet, correct it before you submit it. The AED 10,000 threshold applies to the combined \
         Payable Tax impact of all errors affecting the same prior Tax Period (FTA Corporate Tax Returns Guide §9.5.1)",
        w["amount"].as_str().unwrap_or(""),
        listed.join(", ")
    );
    if shares.iter().any(|p| !group(p)) {
        out += if w["group"] == true {
            ". This period is a Tax Group's, and the company files no return of its own for it (Corporate Tax Law, Art. \
             40(5)), so neither this period's return nor the group's takes a share of one of the company's own earlier \
             Tax Periods. Unless a return of its own for an earlier Tax Period that is not due yet can take it (Art. \
             10(1)(b)(1)), there is no return through which the error can be corrected, and a Voluntary Disclosure of \
             the return of the share's period is due within 20 Business Days (Art. 10(1)(b)(2)). To prepare it in the \
             app, mark that return filed here first"
        } else {
            ". Add a share of one of the company's own earlier Tax Periods back on an earlier return, by a Voluntary \
             Disclosure, or under \"Errors of earlier Tax Periods\" on this period's return or a later one, as the rules \
             above require"
        };
    }
    if shares.iter().any(group) {
        out += ". A share of a Tax Group period is the group's: the Parent corrects the group's returns as the rules \
                above require, as members do not file returns of their own (Corporate Tax Law, Art. 40(5)), and no \
                return of the company's own takes it. In the app a Voluntary Disclosure of the group's return is \
                prepared on the group's page once that return is marked filed here, with the share taken out of this \
                period by \"Less: other deductions\" on the company's own return of it, which in a Tax Group period \
                the group's return reads. If this period is one of the same group's, correcting the group's return of \
                the share's period raises its Payable Tax by an amount \"equal to (10,000) ten thousand Dirhams or \
                less\" across all errors affecting that prior Tax Period (FTA Corporate Tax Returns Guide §9.5.1), and \
                the group's return of this period is the one Art. 10(1)(b)(1) names (\"correct the error \
                in the Tax Return that has not become due for submission for a previous Tax Period or in the Tax \
                Return for the Tax Period in which the error has been discovered, whichever is earlier\"), the Parent \
                enters the share under \"Errors of earlier Tax Periods\" in that return in EmaraTax instead and takes \
                it out there as a deduction too: the two cancel out, so neither is entered here and the group's \
                figures here stay equal to that return. By \"more than (10,000) ten thousand Dirhams\" it is the \
                Voluntary Disclosure, \"within (20) twenty Business Days from the date when the Taxable Person became \
                aware of the error\" (Art. 10(1)(a))";
    }
    match w["status"].as_str() {
        Some("filed") => {
            out += ". This period's return is marked filed here (for a Tax Group, the group's return), so \"Less: other \
                    deductions\" on it, or on a member's own return, no longer reaches it: take the shares you add back \
                    elsewhere out of it by a Voluntary Disclosure of that return instead"
        }
        Some("approved" | "submitted") => {
            out += ". This period's return is approved or submitted here: if it has not been submitted to the FTA, \
                    reopen it to make that adjustment; if it has, mark it filed here and correct it by a Voluntary \
                    Disclosure"
        }
        _ => {}
    }
    out + ". Where net interest expenditure exceeds AED 12 million, neither \"Less: other deductions\" nor an add-back \
           changes it, so the share does not go through the interest limitation (Corporate Tax Law, Art. 30): ask your \
           tax adviser to adjust net interest expenditure instead, in this period and in the earlier one"
}

/// What facilities expect to move, for the bank suggestions: a loan's drawdown and next instalment, a margin to place
/// or to come back, a guarantee's next commission (with 5% VAT, a bank's fee is taxable: Executive Regulation Art.
/// 42(1)).
pub async fn expected(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Expected>> {
    let all = load_all(st, ctx).await?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let moved = moved(st, ctx).await?;
    let codes = crate::bank::account_codes(st, ctx).await?;
    let mut out = Vec::new();
    for f in &all {
        let d = &f.data;
        let m = moved.get(&f.id).cloned().unwrap_or_default();
        let code = d.account_id.and_then(|a| codes.get(&a).cloned());
        let words: Vec<String> = [Some(d.bank.clone()), d.reference.clone()].into_iter().flatten().collect();
        let mut push = |part: &'static str, amount: Decimal, date: Option<Date>| {
            if let (false, Some(date)) = (amount.is_zero(), date) {
                out.push(Expected {
                    id: f.id,
                    part,
                    label: d.name.clone(),
                    amount: round2(amount),
                    currency: "AED".into(),
                    code: code.clone(),
                    date,
                    words: words.clone(),
                    outstanding: (part == "instalment").then_some((m.drawn - m.repaid).max(Decimal::ZERO)),
                    variable: part == "instalment" && d.loan.as_ref().is_some_and(|t| t.variable),
                });
            }
        };
        let start = day(&d.start);
        match f.kind.as_str() {
            "loan" if !closed(f) => {
                if m.drawn.is_zero() {
                    push("drawdown", d.amount, start);
                }
                if let Some((r, p, i)) = remaining(d, &m).find(|(_, p, i)| !(p + i).is_zero()) {
                    push("instalment", -(p + i), day(&r.date));
                }
            }
            "lc" | "guarantee" if d.direction.as_deref() != Some("received") => {
                let margin = round2(face(d) * fx(d) * d.margin_percent / Decimal::ONE_HUNDRED);
                if !closed(f) && m.margin < margin {
                    push("margin", -(margin - m.margin), start);
                }
                let held = margin_held(f, &m);
                if closed(f) && held > Decimal::ZERO {
                    let when = d.events.iter().rev().find_map(|e| day(&e.date));
                    push("release", held, when);
                }
                if f.kind == "guarantee" && !closed(f) && d.commission_months > 0 && !d.commission_percent.is_zero() {
                    let fee = face(d) * fx(d) * d.commission_percent / Decimal::ONE_HUNDRED
                        * Decimal::from(d.commission_months)
                        / Decimal::from(12);
                    let due =
                        start.map(|s| crate::expenses::add_months(s, (m.charges as u32 * d.commission_months) as i32));
                    push("charge", -round2(round2(fee) * Decimal::new(105, 2)), due);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Entries that move no money (`registry::module_postings`): a loan's interest accrued (accrual basis: Dr interest
/// expense, Cr accrued interest; on the cash basis interest is a cost when paid, `ledger::derive`), and the margin a
/// guarantee's invocation used (Dr other expenses, Cr margin deposits).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<ledger::Basis>, Posting)>> {
    let all = load_all(st, ctx).await?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let custom = ledger::settings(st, ctx).await?.accounts;
    let role = |c: &str| ledger::role_code(&custom, c).unwrap_or_else(|| c.into());
    let moved = moved(st, ctx).await?;
    let mut out = Vec::new();
    for f in &all {
        let m = moved.get(&f.id).cloned().unwrap_or_default();
        let entry = |date: Date, memo: String, lines: Vec<PostLine>| Posting {
            date,
            source: "facility",
            source_id: Some(f.id),
            reference: f.data.reference.clone().unwrap_or_default(),
            memo,
            lines,
        };
        if f.kind == "loan" && !has(&f.data, &["cancelled"]) {
            for (date, amount) in accruals(&f.data, closed_on(&f.data, &m)) {
                let lines = vec![
                    PostLine::debit(&role(acct::INTEREST_EXPENSE), amount),
                    PostLine::credit(&role(acct::ACCRUED_INTEREST), amount),
                ];
                out.push((
                    Some(ledger::Basis::Accrual),
                    entry(date, format!("Interest accrued: {}", f.data.name), lines),
                ));
            }
        }
        if f.kind == "guarantee" {
            // Each invocation uses what is left of the margin first; the bank's line pays the rest (`invocation`).
            for (date, used, _) in invocation_parts(f, &m).into_iter().filter(|x| !x.1.is_zero()) {
                let lines = vec![
                    PostLine::debit(acct::OTHER_EXPENSES, used),
                    PostLine::credit(&role(acct::MARGIN_DEPOSITS), used),
                ];
                out.push((None, entry(date, format!("Guarantee invoked: {}", f.data.name), lines)));
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct FacilityIn {
    kind: String,
    #[serde(flatten)]
    data: FacilityData,
}

async fn validate(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    d: &mut FacilityData,
    own: Option<Uuid>,
) -> AppResult<()> {
    let mut e = Errors::default();
    if !KINDS.contains(&kind) {
        e.add("kind", "invalid");
    }
    d.name = d.name.trim().to_string();
    d.bank = d.bank.trim().to_string();
    e.text("name", &d.name, 1, 100);
    e.text("bank", &d.bank, 1, 100);
    e.opt_text("reference", &d.reference, 100);
    e.opt_text("notes", &d.notes, 1000);
    e.opt_text("supplier", &d.supplier, 200);
    e.opt_text("counterparty", &d.counterparty, 200);
    d.currency = if d.currency.is_empty() { "AED".into() } else { d.currency.to_ascii_uppercase() };
    if !v::is_currency(&d.currency) || (kind == "loan" && d.currency != "AED") {
        e.add("currency", "invalid"); // shortcut: loans in dirhams; a foreign-currency loan needs 2610 revalued (fx.rs)
    }
    match d.rate {
        _ if d.currency == "AED" => d.rate = None,
        Some(r) => e.decimal("rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
        None => e.add("rate", "required"),
    }
    e.decimal("amount", d.amount, Decimal::new(1, 2), Decimal::from(100_000_000_000i64), 2);
    let start = day(&d.start);
    if start.is_none() {
        e.add("start", "invalid_date");
    }
    let end = d.expiry.as_deref().and_then(day);
    if d.expiry.is_some() && end.is_none() || (kind != "line" && end.is_none()) {
        e.add("expiry", "invalid_date");
    }
    if let (Some(s), Some(x)) = (start, end)
        && x <= s
    {
        e.add("expiry", "before_start");
    }
    if d.claim_expiry.as_deref().is_some_and(|c| day(c).is_none()) {
        e.add("claim_expiry", "invalid_date");
    }
    e.decimal("margin_percent", d.margin_percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    e.decimal("commission_percent", d.commission_percent, Decimal::ZERO, Decimal::from(50), 4);
    if d.commission_months > 12 {
        e.add("commission_months", "out_of_range");
    }
    let accounts = crate::bank::account_codes(st, ctx).await?;
    if d.account_id.is_some_and(|a| !accounts.contains_key(&a)) {
        e.add("account_id", "invalid");
    }
    if let Some(line) = d.line_id {
        let ok = Some(line) != own && load(st, ctx, line).await.is_ok_and(|l| l.kind == "line");
        if !ok || kind == "line" {
            e.add("line_id", "invalid");
        }
    }
    match kind {
        "loan" => match &mut d.loan {
            None => e.add("loan", "required"),
            Some(t) => {
                e.decimal("loan.rate", t.rate, Decimal::ZERO, Decimal::from(100), 4);
                if !METHODS.contains(&t.method.as_str()) {
                    e.add("loan.method", "invalid");
                }
                if t.day_count.is_empty() {
                    t.day_count = "30/360".into();
                }
                if !DAY_COUNTS.contains(&t.day_count.as_str()) {
                    e.add("loan.day_count", "invalid");
                }
                if ["annuity", "equal"].contains(&t.method.as_str()) && !(1..=12).contains(&t.every) {
                    e.add("loan.every", "out_of_range");
                }
                if t.method == "custom" {
                    // Each row within the limits of the loan's amount: a sum, an interest spread over days or an
                    // instalment (principal + interest) beyond them would overflow in every report that reads it.
                    for (n, r) in t.schedule.iter().enumerate() {
                        for (k, x) in [("principal", r.principal), ("interest", r.interest)] {
                            let max = Decimal::from(100_000_000_000i64);
                            e.decimal(&format!("loan.schedule.{n}.{k}"), x, Decimal::ZERO, max, 2);
                        }
                    }
                    let principal = t.schedule.iter().fold(Decimal::ZERO, |a, r| a.saturating_add(r.principal));
                    let dates: Vec<Option<Date>> = t.schedule.iter().map(|r| day(&r.date)).collect();
                    let ordered = dates.windows(2).all(|w| w[0] < w[1]) && dates.iter().all(Option::is_some);
                    let after = dates.first().copied().flatten().zip(start).is_none_or(|(f, s)| f > s);
                    if t.schedule.is_empty() || t.schedule.len() > 600 || !ordered || !after || principal != d.amount {
                        e.add("loan.schedule", "invalid"); // dated after the start, in order, adding up to the principal
                    }
                    if let Some(last) = t.schedule.last() {
                        d.expiry = Some(last.date.clone()); // the last instalment is the maturity
                    }
                } else {
                    t.schedule.clear();
                }
            }
        },
        _ => d.loan = None,
    }
    if kind == "guarantee" {
        if !d.direction.as_deref().is_some_and(|x| ["issued", "received"].contains(&x)) {
            e.add("direction", "invalid");
        }
        if !d.guarantee_kind.as_deref().is_some_and(|x| GUARANTEE_KINDS.contains(&x)) {
            e.add("guarantee_kind", "invalid");
        }
    } else {
        (d.direction, d.guarantee_kind, d.claim_expiry) = (None, None, None);
        (d.commission_percent, d.commission_months) = (Decimal::ZERO, 0);
    }
    if d.direction.as_deref() == Some("received") || kind == "line" || kind == "loan" {
        d.margin_percent = Decimal::ZERO; // a received guarantee is a memo: the company holds no margin for it
    }
    if kind != "lc" {
        (d.supplier, d.purchase_order_id) = (None, None);
    }
    if let Some(po) = d.purchase_order_id {
        let found: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM purchase_orders WHERE id = $1 AND company_id = $2)")
                .bind(po)
                .bind(ctx.id)
                .fetch_one(&st.db)
                .await?;
        if !found {
            e.add("purchase_order_id", "invalid");
        }
    }
    e.finish()?;
    if let Some(l) = d.link.take() {
        // The record it secures, as a file links to one (it must exist and this member must see it).
        let asked = crate::files::LinkIn { kind: l.kind, id: Some(l.id) };
        if !["sales_order", "purchase_order", "project", "contract", "customer", "supplier"]
            .contains(&asked.kind.as_str())
        {
            return Err(AppError::field("link", "invalid"));
        }
        d.link = crate::files::resolve_one(st, ctx, &asked).await?;
    }
    Ok(())
}

/// A facility with what its lines and events make of it.
fn json_of(f: &Stored, m: &Moved, all: &[Stored], moved: &HashMap<Uuid, Moved>, on: Date) -> Value {
    let d = &f.data;
    let mut j = json!(d);
    j.as_object_mut().expect("facility object").remove("legacy_periods");
    j["updated_at"] = json!(crate::rfc3339(f.updated_at));
    (j["id"], j["kind"], j["status"]) = (json!(f.id), json!(f.kind), json!(if closed(f) { "closed" } else { "open" }));
    j["expiry"] = json!(expiry(d).map(|x| x.to_string()));
    j["margin_held"] = json!(margin_held(f, m));
    j["lines"] = json!(
        m.lines.iter().map(|(d, p, a)| json!({ "date": d.to_string(), "part": p, "amount": a })).collect::<Vec<_>>()
    );
    match f.kind.as_str() {
        "loan" => {
            let (outstanding, current, accrued) = loan_figures(d, m, on);
            let rows: Vec<Value> = remaining(d, m)
                .map(|(r, p, i)| {
                    json!({ "date": r.date, "principal": r.principal, "interest": r.interest, "paid": (p + i).is_zero() })
                })
                .collect();
            j["schedule"] = json!(rows);
            (j["drawn"], j["repaid"], j["outstanding"]) = (json!(m.drawn), json!(m.repaid), json!(outstanding));
            (j["current"], j["non_current"], j["accrued_interest"]) =
                (json!(current), json!(outstanding - current), json!(accrued));
        }
        "line" => {
            let (used, available) = line_use(f, all, moved, on);
            (j["utilised"], j["available"]) = (json!(used), json!(available));
        }
        _ => {
            j["open_amount"] = json!(open_amount(f));
            j["drawn"] = json!(total(d, "documents"));
        }
    }
    j
}

/// What the instruments of credit line `f` use of it and what it leaves, in AED: its limit at its rate.
fn line_use(f: &Stored, all: &[Stored], moved: &HashMap<Uuid, Moved>, on: Date) -> (Decimal, Decimal) {
    let used: Decimal = all.iter().filter(|x| x.data.line_id == Some(f.id)).map(|x| utilised(x, moved, on)).sum();
    (used, (round2(f.data.amount * fx(&f.data)) - used).max(Decimal::ZERO))
}

/// What an instrument uses of its credit line, in AED: a loan's principal outstanding, a credit's or guarantee's
/// amount until it is closed (a credit settled by a trust receipt passes to the loan).
fn utilised(f: &Stored, moved: &HashMap<Uuid, Moved>, on: Date) -> Decimal {
    let m = moved.get(&f.id).cloned().unwrap_or_default();
    match f.kind.as_str() {
        "loan" => loan_figures(&f.data, &m, on).0,
        "lc" if !closed(f) => round2(face(&f.data) * fx(&f.data)),
        "guarantee" if !closed(f) && f.data.direction.as_deref() == Some("issued") => {
            round2(open_amount(f) * fx(&f.data))
        }
        _ => Decimal::ZERO,
    }
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let all = load_all(&st, &ctx).await?;
    let moved = moved(&st, &ctx).await?;
    let on = crate::filings::today();
    let empty = Moved::default();
    Ok(Json(json!(
        all.iter().map(|f| json_of(f, moved.get(&f.id).unwrap_or(&empty), &all, &moved, on)).collect::<Vec<_>>()
    )))
}

async fn one(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Json<Value>> {
    let all = load_all(&st, &ctx).await?;
    let f = all.iter().find(|f| f.id == id).ok_or_else(AppError::not_found)?;
    let moved = moved(&st, &ctx).await?;
    Ok(Json(json_of(f, moved.get(&id).unwrap_or(&Moved::default()), &all, &moved, crate::filings::today())))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<FacilityIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut data = req.data;
    data.events = Vec::new();
    data.legacy_periods = false;
    validate(&st, &ctx, &req.kind, &mut data, None).await?;
    // A loan's interest accrues from its start: none of it may land in a closed period.
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&data, None).into_iter().map(|x| x.0)).await?;
    let f = Stored { id: Uuid::now_v7(), kind: req.kind, data, updated_at: time::OffsetDateTime::now_utc() };
    let mut tx = ctx.begin(&st.db).await?;
    save(&mut tx, &ctx, &f, true).await?;
    ctx.audit_tx(&mut tx, "facility.created", json!({ "facility_id": f.id, "kind": f.kind })).await?;
    tx.commit().await?;
    let f = load(&st, &ctx, f.id).await?;
    let all = load_all(&st, &ctx).await?;
    let out = json_of(&f, &Moved::default(), &all, &HashMap::new(), crate::filings::today());
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Edits a facility. Once lines are matched to it (or its interest posted in a closed period), what they were worked
/// out from stays: a loan's principal, start, rate and schedule (`422 terms_locked`).
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((cid, id)): Path<(Uuid, Uuid)>,
    req: Edit<FacilityIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let lease = hold(&st, id).await?;
    let done = update_held(State(st.clone()), ctx, Path((cid, id)), req).await;
    lease.release().await;
    done
}

async fn update_held(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<FacilityIn>,
) -> AppResult<Json<Value>> {
    let old = load(&st, &ctx, id).await?;
    let mut data = req.data;
    data.events = old.data.events.clone();
    // The record it secures already is not looked up again: it may be gone, or closed to this member.
    let secures = |l: &Option<crate::files::RecordLink>| l.as_ref().map(|l| (l.kind.clone(), l.id));
    let same = secures(&data.link) == secures(&old.data.link);
    if same {
        data.link = None;
    }
    validate(&st, &ctx, &old.kind, &mut data, Some(id)).await?;
    if same {
        data.link = old.data.link.clone();
    }
    let m = moved(&st, &ctx).await?.remove(&id).unwrap_or_default();
    let terms =
        |d: &FacilityData| (d.amount, d.start.clone(), d.expiry.clone(), d.loan.clone(), d.currency.clone(), d.rate);
    data.legacy_periods = old.data.legacy_periods && terms(&data) == terms(&old.data);
    if terms(&data) != terms(&old.data) {
        if !m.lines.is_empty() || !m.drawn.is_zero() {
            return Err(AppError::field("amount", "terms_locked"));
        }
        // Interest accrued in a closed period stays as it was posted.
        let before = accruals(&old.data, None).into_iter().map(|x| x.0);
        let after = accruals(&data, None).into_iter().map(|x| x.0);
        crate::filings::ensure_unlocked_all(&st.db, ctx.id, before.chain(after)).await?;
    }
    let f = Stored { data, ..old };
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "bank_facilities", ctx.id, id, seen).await?;
    save(&mut tx, &ctx, &f, false).await?;
    ctx.audit_tx(&mut tx, "facility.updated", json!({ "facility_id": id })).await?;
    tx.commit().await?;
    let f = load(&st, &ctx, id).await?;
    let all = load_all(&st, &ctx).await?;
    let moved = moved(&st, &ctx).await?;
    Ok(Json(json_of(&f, moved.get(&id).unwrap_or(&Moved::default()), &all, &moved, crate::filings::today())))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    // A line matched to it meanwhile would refer to nothing.
    let lease = hold(&st, id).await?;
    let done = remove_held(&st, &ctx, id).await;
    lease.release().await;
    done?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_held(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let f = load(st, ctx, id).await?;
    let m = moved(st, ctx).await?.remove(&id).unwrap_or_default();
    let used = load_all(st, ctx).await?.iter().any(|x| x.data.line_id == Some(id));
    if !m.lines.is_empty() || !m.drawn.is_zero() || !f.data.events.is_empty() || used {
        return Err(AppError::conflict("facility_used", "Lines, events or other facilities refer to it"));
    }
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&f.data, None).into_iter().map(|x| x.0)).await?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, ctx, "bank_facilities", id, &Value::Null).await?;
    sqlx::query("DELETE FROM bank_facilities WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "facility.deleted", json!({ "facility_id": id })).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EventIn {
    kind: String,
    date: String,
    amount: Option<Decimal>,
    amount_currency: Option<String>,
    expiry: Option<String>,
    expense_id: Option<Uuid>,
    note: Option<String>,
    /// A trust receipt's interest (`LoanTerms`), and its maturity in `expiry`.
    loan: Option<LoanTerms>,
}

/// Records what happened to a credit, guarantee or loan (`EVENTS`). A trust receipt settles the credit's bill with a
/// new loan: the bill is paid from the borrowings account (Dr 2000, Cr 2610) and the loan accrues its interest.
async fn add_event(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((cid, id)): Path<(Uuid, Uuid)>,
    req: Input<EventIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let lease = hold(&st, id).await?;
    let done = add_event_held(State(st.clone()), ctx, Path((cid, id)), req).await;
    lease.release().await;
    done
}

async fn add_event_held(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EventIn>,
) -> AppResult<Json<Value>> {
    let mut f = load(&st, &ctx, id).await?;
    let mut e = Errors::default();
    let date = day(&req.date);
    if date.is_none() {
        e.add("date", "invalid_date");
    }
    let allowed = match f.kind.as_str() {
        "lc" => {
            ["amended", "documents", "settled", "trust_receipt", "expired", "cancelled"].contains(&req.kind.as_str())
        }
        "guarantee" if f.data.direction.as_deref() == Some("received") => {
            ["amended", "extended", "claimed", "expired", "released"].contains(&req.kind.as_str())
        }
        "guarantee" => {
            ["amended", "extended", "released", "invoked", "expired", "cancelled"].contains(&req.kind.as_str())
        }
        "loan" => ["bill_paid", "cancelled"].contains(&req.kind.as_str()),
        _ => false,
    };
    if !EVENTS.contains(&req.kind.as_str()) || !allowed {
        e.add("kind", "invalid");
    }
    if closed(&f) {
        e.add("kind", "closed");
    }
    if let Some(a) = req.amount {
        e.decimal("amount", a, Decimal::new(1, 2), Decimal::from(100_000_000_000i64), 2);
    }
    if req.expiry.as_deref().is_some_and(|x| day(x).is_none()) {
        e.add("expiry", "invalid_date");
    }
    e.opt_text("note", &req.note, 500);
    let needs_amount = ["released", "invoked", "claimed", "documents", "bill_paid"].contains(&req.kind.as_str());
    if needs_amount && req.amount.is_none() {
        e.add("amount", "required");
    }
    if ["extended", "trust_receipt"].contains(&req.kind.as_str()) && req.expiry.is_none() {
        e.add("expiry", "required");
    }
    if ["released", "invoked", "claimed"].contains(&req.kind.as_str())
        && req.amount.is_some_and(|a| a > open_amount(&f))
    {
        e.add("amount", "exceeds_open");
    }
    e.finish()?;
    let date = date.expect("validated");
    // An invocation posts on its day.
    if req.kind == "invoked" {
        crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?;
    }
    // Cancelling a loan takes back all the interest it accrued (`postings`): only one never drawn, with none of that
    // interest in a closed period.
    if f.kind == "loan" && req.kind == "cancelled" {
        let m = moved(&st, &ctx).await?.remove(&id).unwrap_or_default();
        if !m.lines.is_empty() || !m.drawn.is_zero() {
            return Err(AppError::conflict("facility_used", "Lines or a bill it paid refer to this loan"));
        }
        crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&f.data, None).into_iter().map(|x| x.0)).await?;
    }
    let mut event = Event {
        kind: req.kind.clone(),
        date: date.to_string(),
        amount: req.amount,
        expiry: req.expiry.clone(),
        expense_id: req.expense_id,
        note: req.note.clone(),
        by: Some(ctx.auth.name.clone()),
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    match req.kind.as_str() {
        "documents" => {
            if req.expense_id.is_none() {
                return Err(AppError::field("expense_id", "required"));
            }
            crate::expenses::load_one(&st, &ctx, req.expense_id.unwrap_or_default())
                .await
                .map_err(|_| AppError::field("expense_id", "invalid"))?;
            if total(&f.data, "documents") + req.amount.unwrap_or_default() > face(&f.data) {
                return Err(AppError::field("amount", "exceeds_open"));
            }
        }
        "trust_receipt" | "bill_paid" => {
            ctx.need(Area::Purchases, true)?;
            let bill = req.expense_id.ok_or_else(|| AppError::field("expense_id", "required"))?;
            crate::expenses::lock_unbatched(&mut tx, &ctx, &[bill]).await?;
            let e = crate::expenses::load_locked(&mut tx, &ctx, bill, false)
                .await
                .map_err(|_| AppError::field("expense_id", "invalid"))?;
            if req.kind == "bill_paid" {
                // Earlier clients could only confirm an amount labelled in the loan's own currency.
                if req.amount_currency.as_deref().unwrap_or(&f.data.currency) != e.data.currency {
                    return Err(AppError::field("amount_currency", "other_currency"));
                }
                event.amount_currency = Some(e.data.currency.clone());
            }
            let new_loan;
            let (loan, movements) = if req.kind == "trust_receipt" {
                // The loan the bank gives for the bill, in dirhams at the credit's rate, repaid at maturity.
                let terms = req.loan.clone().unwrap_or_default();
                if e.data.currency != f.data.currency {
                    return Err(AppError::field("expense_id", "other_currency"));
                }
                // A presentation already draws on the face value. Only its bill, by the
                // financing date, can become a trust receipt under this credit.
                let presented: Decimal = f
                    .data
                    .events
                    .iter()
                    .filter(|ev| {
                        ev.kind == "documents"
                            && ev.expense_id == Some(bill)
                            && day(&ev.date).is_some_and(|d| d <= date)
                    })
                    .filter_map(|ev| ev.amount)
                    .sum();
                if presented.is_zero() {
                    return Err(AppError::field("expense_id", "not_presented"));
                }
                let open = e.open_balance();
                if open > presented || total(&f.data, "documents") > face(&f.data) {
                    return Err(AppError::field("amount", "exceeds_open"));
                }
                let principal = round2(open * fx(&f.data));
                let mut data = FacilityData {
                    name: format!("Trust receipt · {}", f.data.reference.as_deref().unwrap_or(&f.data.name)),
                    bank: f.data.bank.clone(),
                    reference: f.data.reference.clone(),
                    account_id: f.data.account_id,
                    line_id: f.data.line_id,
                    currency: "AED".into(),
                    amount: principal,
                    start: date.to_string(),
                    expiry: req.expiry.clone(),
                    loan: Some(LoanTerms { method: "bullet".into(), ..terms }),
                    ..Default::default()
                };
                validate(&st, &ctx, "loan", &mut data, None).await?;
                crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&data, None).into_iter().map(|x| x.0))
                    .await?;
                new_loan = Stored {
                    id: Uuid::now_v7(),
                    kind: "loan".into(),
                    data,
                    updated_at: time::OffsetDateTime::now_utc(),
                };
                save(&mut tx, &ctx, &new_loan, true).await?;
                event.amount = Some(open);
                event.loan_id = Some(new_loan.id);
                (&new_loan, Moved::default())
            } else {
                (&f, moved(&st, &ctx).await?.remove(&id).unwrap_or_default())
            };
            let payment = crate::expenses::BillPayment {
                id: Uuid::now_v7(),
                date: date.to_string(),
                amount: event.amount.unwrap_or_default(),
                method: "loan".into(),
                account: Some(ledger::role_code_for(&ledger::settings(&st, &ctx).await?.accounts, acct::BORROWINGS)?),
                by: Some(loan.id),
                rate: (f.data.currency != "AED" && f.kind == "lc").then(|| fx(&f.data)),
                ..Default::default()
            };
            event.payment_id = Some(payment.id);
            pay_bill(&st, &ctx, &mut tx, bill, loan, &movements, payment).await?;
        }
        _ => {}
    }
    let paid = event.expense_id.zip(event.payment_id);
    f.data.events.push(event);
    if req.kind == "invoked" {
        check_invocation_dates(&st, &ctx, &f, date).await?;
        let m = moved(&st, &ctx).await?.remove(&id).unwrap_or_default();
        margin_limits(&f, &m).map_err(|code| AppError::field("amount", code))?;
    }
    save(&mut tx, &ctx, &f, false).await?;
    if let Some((bill, pid)) = paid {
        let details = json!({ "expense_id": bill, "payment_id": pid });
        ctx.audit_tx(&mut tx, "expense.payment_recorded", details).await?;
    }
    ctx.audit_tx(&mut tx, "facility.event", json!({ "facility_id": id, "kind": req.kind })).await?;
    tx.commit().await?;
    one(State(st), ctx, Path((Uuid::nil(), id))).await
}

/// Pays bill `bill` from loan `loan` (`expenses::BillPayment` method `loan`, from the borrowings account): the bank paid
/// the supplier and the company owes the bank instead.
async fn pay_bill(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    bill: Uuid,
    loan: &Stored,
    movements: &Moved,
    mut payment: crate::expenses::BillPayment,
) -> AppResult<()> {
    crate::expenses::change_payments(st, tx, ctx, bill, false, |b, list| {
        crate::expenses::ensure_payable_on(b, day(&payment.date).expect("validated event date"))?;
        if b.data.credit_note || payment.amount > b.open_balance() || payment.amount <= Decimal::ZERO {
            return Err(AppError::field("amount", "amount_exceeds_due"));
        }
        // Fix the foreign payment's rate even at the bill rate so settlement rounding
        // clears payables without changing the AED drawdown (ledger::settlement_values).
        payment.rate = (b.data.currency != "AED").then(|| payment.rate.unwrap_or_else(|| b.data.fx()));
        let aed = round2(payment.amount * payment.rate.unwrap_or(Decimal::ONE));
        check_draw(loan, movements, aed, "amount")?;
        list.push(payment);
        Ok(())
    })
    .await?;
    Ok(())
}

/// Takes back the last event: its bill payment and the trust receipt's loan go with it (while nothing is matched to
/// the loan).
async fn undo_event(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((cid, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let lease = hold(&st, id).await?;
    let done = undo_event_held(State(st.clone()), ctx, Path((cid, id))).await;
    lease.release().await;
    done
}

async fn undo_event_held(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut f = load(&st, &ctx, id).await?;
    let last = f.data.events.pop().ok_or_else(|| AppError::conflict("no_events", "Nothing to take back"))?;
    if let Some(d) = day(&last.date).filter(|_| last.kind == "invoked") {
        crate::filings::ensure_unlocked(&st.db, ctx.id, d).await?;
        check_invocation_dates(&st, &ctx, &f, d).await?;
        let m = moved(&st, &ctx).await?.remove(&id).unwrap_or_default();
        margin_limits(&f, &m).map_err(|_| AppError::conflict("facility_used", "Undo the invocation debits first"))?;
    }
    // What the credit's margin paid of a bill stands on the bill's documents.
    if let Some(bill) = last.expense_id.filter(|_| last.kind == "documents") {
        let presented = |on: Date| {
            let kept = f.data.events.iter().filter(|e| e.kind == "documents" && e.expense_id == Some(bill));
            kept.filter_map(|e| day(&e.date)).any(|d| d <= on)
        };
        let paid = crate::bank::margin_payments(&st, &ctx, id, bill).await?;
        if paid.into_iter().any(|on| !presented(on)) {
            return Err(AppError::conflict(
                "facility_used",
                "Undo the bank line that paid the bill from the margin first",
            ));
        }
    }
    // Taking back a loan's cancellation brings back the interest it accrued.
    if f.kind == "loan" && last.kind == "cancelled" {
        crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&f.data, None).into_iter().map(|x| x.0)).await?;
    }
    // Hold the child as well so a bank match cannot slip between checking its lines
    // and removing it. The parent, loan and supplier payment change together.
    let child = match last.loan_id {
        Some(loan) => Some(hold(&st, loan).await?),
        None => None,
    };
    let done: AppResult<()> = async {
        if let Some(loan) = last.loan_id {
            let tr = load(&st, &ctx, loan).await?;
            let m = moved(&st, &ctx).await?.remove(&loan).unwrap_or_default();
            if !m.lines.is_empty() || !tr.data.events.is_empty() {
                return Err(AppError::conflict("facility_used", "Undo the trust receipt's lines and events first"));
            }
            crate::filings::ensure_unlocked_all(&st.db, ctx.id, accruals(&tr.data, None).into_iter().map(|x| x.0))
                .await?;
        } else if last.kind == "bill_paid" {
            check_draw_undo(&moved(&st, &ctx).await?.remove(&id).unwrap_or_default())?;
        }
        let mut tx = ctx.begin(&st.db).await?;
        if let (Some(bill), Some(pid)) = (last.expense_id, last.payment_id) {
            ctx.need(Area::Purchases, true)?;
            crate::expenses::change_payments(&st, &mut tx, &ctx, bill, true, |_, list| {
                list.retain(|p| p.id != pid);
                Ok(())
            })
            .await?;
        }
        if let Some(loan) = last.loan_id {
            crate::revisions::track(&mut tx, &ctx, "bank_facilities", loan, &Value::Null).await?;
            sqlx::query("DELETE FROM bank_facilities WHERE id = $1 AND company_id = $2")
                .bind(loan)
                .bind(ctx.id)
                .execute(&mut *tx)
                .await?;
        }
        save(&mut tx, &ctx, &f, false).await?;
        let details = json!({ "facility_id": id, "kind": last.kind });
        ctx.audit_tx(&mut tx, "facility.event_undone", details).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    if let Some(lease) = child {
        lease.release().await;
    }
    done?;
    one(State(st), ctx, Path((Uuid::nil(), id))).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    date: Option<String>,
    format: Option<String>,
}

/// Commitments and contingencies on a day (IAS 37.86, 37.89; IFRS 7.7): guarantees issued and still open (contingent
/// liabilities), letters of credit not drawn (commitments), guarantees received (contingent assets), and loans with
/// their current and non-current principal (IAS 1.69) and the credit lines' use.
async fn report(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ReportQuery>) -> AppResult<Response> {
    let on = match q.date.as_deref() {
        Some(x) => day(x).ok_or_else(|| AppError::field("date", "invalid_date"))?,
        None => crate::filings::today(),
    };
    let mut all = load_all(&st, &ctx).await?;
    all.retain(|f| day(&f.data.start).is_some_and(|s| s <= on));
    for f in &mut all {
        f.data.events.retain(|e| day(&e.date).is_some_and(|d| d <= on));
    }
    let moved = moved_through(&st, &ctx, Some(on)).await?;
    let mut rows = Vec::new();
    for f in &all {
        let d = &f.data;
        let m = moved.get(&f.id).cloned().unwrap_or_default();
        let (what, amount) = match f.kind.as_str() {
            "guarantee" if closed(f) => continue,
            "guarantee" if d.direction.as_deref() == Some("received") => {
                ("Guarantee received (contingent asset)", open_amount(f))
            }
            "guarantee" => ("Guarantee issued (contingent liability)", open_amount(f)),
            "lc" if closed(f) => continue,
            "lc" => ("Letter of credit undrawn (commitment)", open_amount(f)),
            "loan" => {
                let (outstanding, current, _) = loan_figures(d, &m, on);
                if outstanding.is_zero() {
                    continue;
                }
                rows.push(vec![
                    "Loan: current portion".into(),
                    d.name.clone(),
                    d.bank.clone(),
                    "AED".into(),
                    current.to_string(),
                    current.to_string(),
                    expiry(d).map(|x| x.to_string()).unwrap_or_default(),
                ]);
                ("Loan: non-current portion", outstanding - current)
            }
            _ => continue,
        };
        rows.push(vec![
            what.into(),
            d.name.clone(),
            d.counterparty.clone().unwrap_or_else(|| d.bank.clone()),
            d.currency.clone(),
            amount.to_string(),
            round2(amount * fx(d)).to_string(),
            expiry(d).map(|x| x.to_string()).unwrap_or_default(),
        ]);
    }
    for f in all.iter().filter(|f| f.kind == "line") {
        let available = line_use(f, &all, &moved, on).1.to_string();
        rows.push(vec![
            "Credit line available".into(),
            f.data.name.clone(),
            f.data.bank.clone(),
            "AED".into(),
            available.clone(),
            available,
            expiry(&f.data).map(|x| x.to_string()).unwrap_or_default(),
        ]);
    }
    let header =
        ["Item", "Facility", "Bank or party", "Currency", "Amount", "AED", "Expiry"].map(String::from).to_vec();
    match q.format.as_deref() {
        Some(format) => {
            let notes = vec![format!("As at {on}"), "IAS 37.86 and 37.89; IAS 1.69".into()];
            crate::io::table(format, &format!("facilities-{on}"), "Commitments and contingencies", notes, header, rows)
                .await
        }
        None => Ok(Json(json!({ "date": on.to_string(), "header": header, "rows": rows })).into_response()),
    }
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/bank/facilities";
    Router::new()
        .route(p, get(list).post(create))
        .route(&format!("{p}/report"), get(report))
        .route(&format!("{p}/{{id}}"), get(one).put(update).delete(remove))
        .route(&format!("{p}/{{id}}/events"), post(add_event))
        .route(&format!("{p}/{{id}}/events/last"), axum::routing::delete(undo_event))
}

// ---------------------------------------------------------------------------
// Reminders
// ---------------------------------------------------------------------------

/// Bell notices: facilities expiring or maturing within 30 days (a week: danger), for members who reach the bank.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Viewer || !ctx.reaches(Area::Bank, false) {
        return Ok(Vec::new());
    }
    let today = crate::filings::today();
    let rows: Vec<(Uuid, Date)> = sqlx::query_as(
        "SELECT id, expires_on FROM bank_facilities WHERE company_id = $1 AND status = 'open' AND expires_on BETWEEN $2 AND $3",
    )
    .bind(ctx.id)
    .bind(today - Duration::days(REMIND_DAYS))
    .bind(today + Duration::days(REMIND_DAYS))
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, due)| {
            let tone = if due <= today + Duration::days(7) { "danger" } else { "warn" };
            json!({ "code": "facility_expiry", "date": due.to_string(), "tone": tone, "key": format!("facility:{id}:{due}:{tone}"),
                    "href": format!("/c/{}/bank/facilities?open={id}", ctx.id) })
        })
        .collect())
}

/// Emails owners and admins once a week while a facility's expiry or maturity is within 30 days (counts only).
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = crate::invoices::today();
    let soon = today + Duration::days(REMIND_DAYS);
    let rows = sqlx::query(
        "SELECT company_id, count(*) AS n FROM bank_facilities WHERE status = 'open' AND expires_on BETWEEN $1 AND $2 \
         AND (reminded_on IS NULL OR reminded_on <= $1 - 7) GROUP BY company_id",
    )
    .bind(today)
    .bind(soon)
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for r in rows {
        let (company, n): (Uuid, i64) = (r.get("company_id"), r.get("n"));
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.role IN ('owner', 'admin')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let body = format!(
            "{n} bank facility(ies) (loans, letters of credit, guarantees) expire or mature within 30 days. Open Fiscenvo → Bank → Facilities to review them.\n\n\
             {n} تنتهي صلاحية التسهيلات المصرفية (القروض، وخطابات الاعتماد، والضمانات) أو يحين موعد استحقاقها في غضون 30 يومًا. افتح Fiscenvo → «البنك» → «التسهيلات» لمراجعتها.{}",
            crate::mail::FOOTER
        );
        let subject = "Bank facilities to review / التسهيلات المصرفية التي يجب مراجعتها";
        // Without a mail server (or anyone to tell) nothing is spent: it goes out once mail is set up.
        if to.is_empty() || !crate::mail::send_later(st, to, subject.into(), body) {
            continue;
        }
        sent += 1;
        sqlx::query(
            "UPDATE bank_facilities SET reminded_on = $2 WHERE company_id = $1 AND status = 'open' AND expires_on BETWEEN $2 AND $3",
        )
        .bind(company)
        .bind(today)
        .bind(soon)
        .execute(&st.db)
        .await?;
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// The card says where each share is added back, by which return covers the settlement period and the share's: a
    /// company's own earlier period on its own return or a disclosure, or only by a disclosure (or an own return not due
    /// yet) while the settlement period is a Tax Group's; a group period's by the Parent, which leaves the group's
    /// figures equal to the return filed.
    #[test]
    fn the_card_says_where_each_share_is_added_back() {
        let card = |group: bool, shares: &[bool]| {
            let periods: Vec<Value> = shares
                .iter()
                .map(|g| json!({ "start": "2025-01-01", "amount": "100.00", "status": "filed", "group": g }))
                .collect();
            advice(&json!({ "amount": "100.00", "status": "open", "group": group, "periods": periods }))
        };
        let (own, in_group, group_share) = (
            "on this period's return or a later one",
            "(Art. 10(1)(b)(2)). To prepare it in the app",
            "the two cancel out",
        );
        let has = |text: &str| [own, in_group, group_share].map(|x| text.contains(x));
        assert_eq!(has(&card(false, &[false])), [true, false, false]);
        assert_eq!(has(&card(true, &[false])), [false, true, false]);
        assert_eq!(has(&card(true, &[false, true])), [false, true, true]);
        assert_eq!(has(&card(false, &[true])), [false, false, true]);
        assert!(!card(false, &[false]).contains("Tax Group"));
        let g = card(true, &[true]);
        assert!(g.contains("equal to (10,000) ten thousand Dirhams or less") && g.contains("whichever is earlier"));
        assert!(g.contains("Art. 10(1)(b)(1)") && g.contains("Art. 10(1)(a)") && !g.contains("may instead"));
        assert!(g.contains("all errors affecting") && g.contains("§9.5.1"));
    }

    #[test]
    fn a_settlement_matched_before_lines_kept_the_gap_reads_it_from_the_note() {
        let split = |account: &str, note: Option<&str>| Split {
            account: account.into(),
            amount: d("-100"),
            note: note.map(Into::into),
            ..Default::default()
        };
        let note = format!("{TRUED_NOTE}1500.00 of principal the bank no longer held, booked against interest");
        assert_eq!(noted_gap(&[split("2610", None), split("7150", Some(&note))], "7150"), Some(d("1500.00")));
        assert_eq!(noted_gap(&[split("7150", None)], "7150"), None);
        assert_eq!(noted_gap(&[split("2610", Some(&note))], "7150"), None, "only the interest split's note");
    }

    fn loan(
        amount: &str,
        start: &str,
        end: &str,
        rate: &str,
        method: &str,
        every: u32,
        day_count: &str,
    ) -> FacilityData {
        FacilityData {
            amount: d(amount),
            start: start.into(),
            expiry: Some(end.into()),
            currency: "AED".into(),
            loan: Some(LoanTerms {
                rate: d(rate),
                method: method.into(),
                every,
                day_count: day_count.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn short_final_period_uses_its_own_interest_and_discount() {
        let terms = |method| loan("120000", "2026-01-01", "2026-05-01", "12", method, 3, "30/360");
        let mut existing = terms("equal");
        existing.legacy_periods = true;
        let mut stored = serde_json::to_value(existing).unwrap();
        stored.as_object_mut().unwrap().remove("legacy_periods");
        let retained: FacilityData = serde_json::from_value(stored).unwrap();
        assert_eq!(schedule(&retained)[1].interest, d("1800"));
        let equal = schedule(&terms("equal"));
        assert_eq!((equal[0].interest, equal[1].interest), (d("3600"), d("600")));
        let annuity = schedule(&terms("annuity"));
        assert_eq!(annuity[0].principal + annuity[0].interest, d("62107.46"));
        assert_eq!(annuity[1].interest, d("614.93"));
        assert_eq!(annuity[1].principal + annuity[1].interest, d("62107.47"));
        let stub = schedule(&loan("120000", "2026-04-01", "2026-04-16", "12", "bullet", 0, "30/360"));
        assert_eq!(stub[0].interest, d("600"));
        let regular = schedule(&loan("120000", "2026-01-31", "2026-02-28", "12", "equal", 1, "30/360"));
        assert_eq!(regular[0].interest, d("1200"));
    }

    /// B082 (1): a 120,000 annuity at 6% over 12 months repays the principal in 12 equal instalments of 10,327.97, the
    /// last taking the rounding.
    #[test]
    fn annuity_schedule_repays_the_principal() {
        let f = loan("120000", "2027-01-01", "2028-01-01", "6", "annuity", 1, "30/360");
        let rows = schedule(&f);
        assert_eq!(rows.len(), 12);
        assert_eq!(rows.iter().map(|r| r.principal).sum::<Decimal>(), d("120000"));
        assert_eq!(rows[0].interest, d("600.00"));
        assert_eq!(rows[0].principal + rows[0].interest, d("10327.97"));
        assert_eq!(rows[11].date, "2028-01-01");
        let equal = schedule(&loan("120000", "2027-01-01", "2028-01-01", "6", "equal", 3, "30/360"));
        assert_eq!(equal.iter().map(|r| r.principal).collect::<Vec<_>>(), vec![d("30000.00"); 4]);
        assert_eq!(equal[1].interest, d("1350.00"), "90,000 at 1.5% a quarter");
    }

    /// B083 (3): a 90-day trust receipt of 367,250 at 8% actual/360 owes 7,345.00 at maturity; 30 days of January
    /// accrue 2,448.33, the rest by month, the last day taking the rounding.
    #[test]
    fn trust_receipt_interest_accrues_by_days() {
        let f = loan("367250", "2027-01-01", "2027-04-01", "8", "bullet", 0, "act/360");
        let rows = schedule(&f);
        assert_eq!((rows.len(), rows[0].principal, rows[0].interest), (1, d("367250"), d("7345.00")));
        let a = accruals(&f, None);
        assert_eq!(a[0], (v::parse_date("2027-01-31").unwrap(), d("2448.33")));
        assert_eq!(a.iter().map(|x| x.1).sum::<Decimal>(), d("7345.00"));
        assert_eq!(a.last().unwrap().0, v::parse_date("2027-04-01").unwrap());
        // Repaid on 15 February: nothing accrues after it.
        assert!(accruals(&f, v::parse_date("2027-02-15")).iter().all(|x| x.0 <= v::parse_date("2027-02-15").unwrap()));
    }

    /// A century of yearly instalments at 100% previously overflowed the annuity growth factor.
    #[test]
    fn long_loans_at_high_rates_make_a_schedule() {
        for method in ["equal", "annuity"] {
            let f = loan("100000", "2026-01-01", "2126-01-01", "100", method, 12, "30/360");
            let rows = schedule(&f);
            assert_eq!(rows.len(), 100, "{method}");
            assert_eq!(rows.iter().map(|r| r.principal).sum::<Decimal>(), d("100000"), "{method}");
        }
        let annuity = schedule(&loan("100000", "2026-01-01", "2126-01-01", "100", "annuity", 12, "30/360"));
        assert_eq!((annuity[0].interest, annuity[0].principal), (d("100000.00"), d("0.00")));
        assert_eq!(
            schedule(&loan("100000", "2026-01-01", "2126-01-01", "100", "equal", 12, "30/360"))[0].principal,
            d("1000.00")
        );
    }

    /// What 120,000 at 6% in 12 equal parts (600, 550, 500 … of interest) asks next once its first instalments were
    /// repaid with this much interest in all: rounding up to AED 1.00 either way is not carried over, a part payment is.
    #[test]
    fn interest_rounding_is_not_the_next_instalment() {
        let f = loan("120000", "2026-01-01", "2027-01-01", "6", "equal", 1, "30/360");
        let next = |repaid: &str, interest: &str| {
            let m = Moved { drawn: d("120000"), repaid: d(repaid), interest: d(interest), ..Default::default() };
            let (r, p, i) = remaining(&f, &m).find(|(_, p, i)| !(p + i).is_zero()).unwrap();
            (r.date, p, i)
        };
        let (feb, mar) = ("2026-02-01".to_string(), "2026-03-01".to_string());
        assert_eq!(next("0", "0"), (feb.clone(), d("10000"), d("600")));
        for interest in ["599.00", "599.99", "600.00", "600.01", "601.00"] {
            assert_eq!(next("10000", interest), (mar.clone(), d("10000"), d("550")), "{interest}");
        }
        assert_eq!(next("10000", "598.99"), (feb.clone(), d("0"), d("1.01")));
        assert_eq!(next("10000", "240"), (feb, d("0"), d("360")));
        assert_eq!(next("20000", "1149.98").0, "2026-04-01", "two instalments a fils short each");
    }

    /// The annuity of 120,000 at 6% (9,727.97 + 600.00, then 9,776.61 + 551.36): a fils more or less interest is a fils
    /// less or more principal, and the next instalment stays 10,327.97. A real shortfall or prepayment does not.
    #[test]
    fn principal_rounding_is_not_the_next_instalment() {
        let f = loan("120000", "2026-01-01", "2027-01-01", "6", "annuity", 1, "30/360");
        let after = |repaid: &str, interest: &str| Moved {
            drawn: d("120000"),
            repaid: d(repaid),
            interest: d(interest),
            ..Default::default()
        };
        let next = |m: &Moved| {
            let (r, p, i) = remaining(&f, m).find(|(_, p, i)| !(p + i).is_zero()).unwrap();
            (r.date, p, i)
        };
        let (feb, mar) = ("2026-02-01".to_string(), "2026-03-01".to_string());
        for (repaid, interest) in
            [("9726.97", "601.00"), ("9727.96", "600.01"), ("9727.98", "599.99"), ("9728.97", "599.00")]
        {
            assert_eq!(next(&after(repaid, interest)), (mar.clone(), d("9776.61"), d("551.36")), "{repaid}");
        }
        assert_eq!(next(&after("9726.96", "600")), (feb.clone(), d("1.01"), d("0")));
        assert_eq!(next(&after("9687.97", "600")), (feb, d("40"), d("0")));
        assert_eq!(next(&after("9729.98", "600")), (mar, d("9774.60"), d("551.36")), "2.01 repaid ahead");
        // Everything after it as scheduled: the last instalment asks what is left of the principal (10,276.61 in the
        // schedule), so the loan ends at nil.
        for (first, interest, last) in [("9727.96", "600.01", "10276.62"), ("9727.98", "599.99", "10276.60")] {
            let mut m = after(first, interest);
            for _ in 2..12 {
                let (_, p, i) = next(&m);
                assert_eq!(p + i, d("10327.97"));
                (m.repaid, m.interest) = (m.repaid + p, m.interest + i);
            }
            assert_eq!(next(&m), ("2027-01-01".to_string(), d(last), d("51.38")));
            assert_eq!(m.repaid + d(last), d("120000"));
        }
    }

    /// The current portion is what the schedule repays in the next 12 months (IAS 1.69): a 24-month loan at its start.
    #[test]
    fn current_portion_is_the_next_twelve_months() {
        let f = loan("240000", "2027-01-01", "2029-01-01", "0", "equal", 1, "30/360");
        let m = Moved { drawn: d("240000"), ..Default::default() };
        let (outstanding, current, _) = loan_figures(&f, &m, v::parse_date("2027-01-01").unwrap());
        assert_eq!((outstanding, current), (d("240000"), d("120000.00")));
        // Two instalments repaid: the next 12 months still hold 12 of them.
        let m = Moved { drawn: d("240000"), repaid: d("20000"), ..Default::default() };
        let (outstanding, current, _) = loan_figures(&f, &m, v::parse_date("2027-03-01").unwrap());
        assert_eq!((outstanding, current), (d("220000"), d("120000.00")));
    }
}
