//! Tax filings: VAT 201 prefill and the Corporate Tax filing pack, with a review workflow
//! (checklist confirmed by accountants → approval snapshot → filed), exports and the period lock.
//!
//! There is no public EmaraTax filing API (see docs/TAX-FILING.md): filing is manual on EmaraTax with
//! our figures, or through an FTA-approved integrator behind the `http` bridge.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use time::{Date, Duration, Month, OffsetDateTime, Weekday};
use uuid::Uuid;

use crate::ai::{self, Part};
use crate::calc::round2;
use crate::company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::invoices::{self, Stored};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, asp, corporate_tax, excise, ledger, mail, qfzp, recovery, rfc3339, transfer_pricing};

// ---------------------------------------------------------------------------
// Calendar
// ---------------------------------------------------------------------------

fn month_index(d: Date) -> i32 {
    d.year() * 12 + d.month() as i32 - 1
}

pub(crate) fn first_of(index: i32) -> Date {
    let month = Month::try_from((index.rem_euclid(12) + 1) as u8).expect("1..=12");
    Date::from_calendar_date(index.div_euclid(12), month, 1).expect("valid date")
}

pub(crate) fn last_of(index: i32) -> Date {
    first_of(index + 1) - Duration::days(1)
}

/// The official holidays of the Federal Government a company's statutory deadlines skip: the server's list
/// (`public_holidays`, kept by the operator) with the company's own corrections (`company_holidays`). Company
/// attendance holidays are not in it: they are the company's working calendar, not the law's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Holidays(std::sync::Arc<std::collections::BTreeSet<Date>>);

impl Holidays {
    pub fn of(days: impl IntoIterator<Item = Date>) -> Self {
        Self(std::sync::Arc::new(days.into_iter().collect()))
    }

    /// "Any day of the week, except weekends and official holidays of the Federal Government" (Business Day: VAT
    /// Executive Regulation Art. 1; Ministerial Decision 243/2025 Art. 1). The UAE weekend is Saturday and Sunday.
    pub fn is_business_day(&self, d: Date) -> bool {
        !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday) && !self.0.contains(&d)
    }
}

/// `d`, or the next Business Day when it is not one: a return or payment due on a weekend or an official holiday is
/// due on "the first business day thereafter" (FTA VAT Returns User Guide 2.1; Tax Procedures Law Art. 49).
pub fn business_day(h: &Holidays, mut d: Date) -> Date {
    while !h.is_business_day(d) {
        d = d.next_day().expect("valid date");
    }
    d
}

/// The last day of a period of `n` Business Days counted from the day after `d` (the 20 Business Days of a voluntary
/// disclosure from the day the error was found: Executive Regulation of the Tax Procedures Law Art. 10(1)).
pub fn business_days_after(h: &Holidays, mut d: Date, n: u32) -> Date {
    for _ in 0..n {
        d = business_day(h, d.next_day().expect("valid date"));
    }
    d
}

/// The holidays company `company`'s deadlines skip ([`Holidays`]).
pub async fn holidays(db: &PgPool, company: Uuid) -> AppResult<Holidays> {
    let days: Vec<Date> = sqlx::query_scalar(
        "SELECT day FROM public_holidays p WHERE NOT EXISTS \
           (SELECT 1 FROM company_holidays c WHERE c.company_id = $1 AND c.day = p.day AND NOT c.holiday) \
         UNION SELECT day FROM company_holidays WHERE company_id = $1 AND holiday",
    )
    .bind(company)
    .fetch_all(db)
    .await?;
    Ok(Holidays::of(days))
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub vat_months: i32,
    pub vat_anchor: Date,
    pub ct_year_end_month: i32,
    pub reminders: bool,
    /// First Corporate Tax period when it is not a regular 12-month year (6 to 18 months).
    pub ct_first: Option<(Date, Date)>,
    /// Retailers in the Tax Refunds for Tourists Scheme report the refunds in box 2 (Cabinet Decision 41/2018).
    pub tourist_refunds: bool,
    /// `rc_policy`.
    pub rc_declarations: String,
    /// What due dates skip.
    pub holidays: Holidays,
}

pub async fn settings(db: &PgPool, company: Uuid) -> AppResult<Option<Settings>> {
    let r = sqlx::query(
        "SELECT vat_period_months, vat_first_period_start, ct_year_end_month, reminders, ct_first_period_start, \
         ct_first_period_end, tourist_refund_scheme, rc_declarations FROM companies WHERE id = $1",
    )
    .bind(company)
    .fetch_one(db)
    .await?;
    let (m, a, c): (Option<i32>, Option<Date>, Option<i32>) =
        (r.get("vat_period_months"), r.get("vat_first_period_start"), r.get("ct_year_end_month"));
    Ok(match (m, a, c) {
        (Some(vat_months), Some(vat_anchor), Some(ct_year_end_month)) => {
            let first: (Option<Date>, Option<Date>) = (r.get("ct_first_period_start"), r.get("ct_first_period_end"));
            Some(Settings {
                vat_months,
                vat_anchor,
                ct_year_end_month,
                reminders: r.get("reminders"),
                ct_first: first.0.zip(first.1),
                tourist_refunds: r.get("tourist_refund_scheme"),
                rc_declarations: r.get("rc_declarations"),
                holidays: holidays(db, company).await?,
            })
        }
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Period {
    pub start: Date,
    pub end: Date,
    pub due: Date,
}

/// VAT period containing `d`. Returns are due 28 days after the period ends.
pub fn vat_period(s: &Settings, d: Date) -> Period {
    let a = month_index(s.vat_anchor);
    let k = (month_index(d) - a).div_euclid(s.vat_months);
    let start = first_of(a + k * s.vat_months);
    let end = last_of(a + (k + 1) * s.vat_months - 1);
    Period { start, end, due: business_day(&s.holidays, end + Duration::days(28)) }
}

/// Financial year containing `d` (or the company's first Tax Period, 6 to 18 months). Corporate Tax
/// returns and payment are due 9 months after the period ends (CT Law Art. 48).
pub fn ct_period(s: &Settings, d: Date) -> Period {
    if let Some((start, end)) = s.ct_first.filter(|(a, b)| *a <= d && d <= *b) {
        return Period { start, end, due: business_day(&s.holidays, last_of(month_index(end) + 9)) };
    }
    let x = month_index(d);
    let end_index = x + (s.ct_year_end_month - 1 - x).rem_euclid(12);
    let mut start = first_of(end_index - 11);
    // A regular year never overlaps a long first period.
    if let Some((_, first_end)) = s.ct_first.filter(|(_, b)| start <= *b && *b < d) {
        start = first_end.next_day().expect("valid date");
    }
    Period { start, end: last_of(end_index), due: business_day(&s.holidays, last_of(end_index + 9)) }
}

pub fn period_of(kind: &str, s: &Settings, d: Date) -> Period {
    if kind == "vat" { vat_period(s, d) } else { ct_period(s, d) }
}

pub fn today() -> Date {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4)).date()
}

// ---------------------------------------------------------------------------
// Period lock (filed VAT periods and closed books are read-only)
// ---------------------------------------------------------------------------

/// Date ranges closed to changes: each filed VAT period and, as one range, every date up to the
/// "close the books" date (docs/LEDGER.md "Closing the books"). Every module's lock check goes through here.
pub async fn filed_vat_periods(db: &PgPool, company: Uuid) -> AppResult<Vec<(Date, Date)>> {
    let rows = sqlx::query(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'vat' AND status = 'filed'",
    )
    .bind(company)
    .fetch_all(db)
    .await?;
    let mut out: Vec<(Date, Date)> = rows.iter().map(|r| (r.get("period_start"), r.get("period_end"))).collect();
    out.extend(books_closed_until(db, company).await?.map(|d| (Date::MIN, d)));
    Ok(out)
}

/// What issuing a domestic reverse-charge supply without its conditions does (`invoices::rc_unmet`): `refuse` (the
/// default), or `warn`, issued and flagged in the VAT return (`domestic_reverse_charge_conditions`).
pub async fn rc_policy(db: &PgPool, company: Uuid) -> AppResult<String> {
    Ok(sqlx::query_scalar("SELECT rc_declarations FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .unwrap_or_else(|| "refuse".into()))
}

/// The "close the books up to" date an owner or admin set, if any.
pub async fn books_closed_until(db: &PgPool, company: Uuid) -> AppResult<Option<Date>> {
    Ok(sqlx::query_scalar("SELECT books_closed_until FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .flatten())
}

/// "Corrections by adjusting entries only" is on (docs/LEDGER.md "Corrections by adjusting entries").
pub async fn adjusting_only(db: &PgPool, company: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT adjusting_entries_only FROM companies WHERE id = $1")
        .bind(company)
        .fetch_optional(db)
        .await?
        .unwrap_or(false))
}

/// `409 adjusting_entries_only`: a posted `what` is corrected by reversing it, not by an edit or a deletion.
pub fn adjusting_entries_only(what: &str) -> AppError {
    AppError::conflict(
        "adjusting_entries_only",
        format!("Corrections by adjusting entries only is on: reverse this {what} and enter it again"),
    )
}

/// The first day from `d` on outside the closed `ranges` ([`filed_vat_periods`]): where money that moved on a
/// closed day but is only learnt of now (a provider's charge or refund) is booked.
pub fn first_open_day(ranges: &[(Date, Date)], mut d: Date) -> Date {
    while let Some((_, end)) = ranges.iter().find(|(s, e)| *s <= d && d <= *e) {
        let Some(next) = end.next_day() else { break };
        d = next;
    }
    d
}

pub async fn locked_until(db: &PgPool, company: Uuid) -> AppResult<Option<Date>> {
    Ok(filed_vat_periods(db, company).await?.into_iter().map(|(_, e)| e).max())
}

pub async fn is_locked(db: &PgPool, company: Uuid, date: Option<Date>) -> AppResult<bool> {
    let Some(date) = date else { return Ok(false) };
    Ok(filed_vat_periods(db, company).await?.iter().any(|(s, e)| *s <= date && date <= *e))
}

pub async fn ensure_unlocked(db: &PgPool, company: Uuid, date: Date) -> AppResult<()> {
    ensure_unlocked_all(db, company, [date]).await
}

/// `409 period_locked` when any of `dates` is in a filed VAT period or in closed books.
pub async fn ensure_unlocked_all(db: &PgPool, company: Uuid, dates: impl IntoIterator<Item = Date>) -> AppResult<()> {
    let locked = filed_vat_periods(db, company).await?;
    if dates.into_iter().any(|d| locked.iter().any(|(s, e)| *s <= d && d <= *e)) {
        return Err(AppError::conflict(
            "period_locked",
            "This date is in a closed period: its VAT return is filed or the books are closed",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Figures
// ---------------------------------------------------------------------------

const EMIRATE_BOXES: [(&str, &str); 7] =
    [("1a", "AUH"), ("1b", "DXB"), ("1c", "SHJ"), ("1d", "AJM"), ("1e", "UAQ"), ("1f", "RAK"), ("1g", "FUJ")];
/// The VAT 201 box of standard-rated supplies made in `emirate` (1b when unknown).
pub(crate) fn emirate_box(emirate: Option<&str>) -> &'static str {
    EMIRATE_BOXES.iter().find(|(_, e)| Some(*e) == emirate).map_or("1b", |(b, _)| *b)
}
/// Adjustment columns a VAT return takes; `7` is box 7's VAT as returns stored it before `box7` (`ImportAdjustment`).
const VAT_ADJUSTABLE: [&str; 10] = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "7", "9", "10"];
/// Boxes a correction of an earlier return can go in: output figures (`OA`) and input figures (9, 10: `IA`).
const CORRECTION_BOXES: [&str; 13] = ["1a", "1b", "1c", "1d", "1e", "1f", "1g", "3", "4", "5", "6", "9", "10"];
/// Above this net difference in payable tax for one earlier period a return cannot correct it: a voluntary disclosure
/// is needed (Executive Regulation of the Tax Procedures Law, Cabinet Decision 74/2023 as amended by 17/2026, Art. 10).
const CORRECTION_LIMIT: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);

/// An error of an earlier VAT return corrected in this one: its net amount and VAT go in the Amount and VAT columns of
/// its box (FTA "VAT User Guide | Returns" (2021), boxes 1 and 9; the RD's tax codes `OA` and `IA`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Correction {
    /// First day of the return being corrected.
    pub period: String,
    #[serde(rename = "box")]
    pub box_id: String,
    /// Net amount of the correction in AED, signed.
    pub amount: Decimal,
    /// Its VAT in AED, signed.
    pub vat: Decimal,
    pub note: String,
    /// The day the error was found: the return it belongs in follows from it (`correction_later_than_required`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_on: Option<String>,
}

/// A box EmaraTax fills in itself, as the portal shows it: box 2 from the Tax Refunds for Tourists Scheme's operator,
/// box 6 from customs (FTA VAT Returns User Guide, boxes 2 and 6).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Prefilled {
    pub amount: Decimal,
    pub vat: Decimal,
}

/// Box 7, adjustments to goods imported: what completes or corrects box 6 as customs prefilled it ("adjust the net
/// amount field and/or the VAT amount field": FTA VAT Returns User Guide, box 7), with the customs declaration.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ImportAdjustment {
    pub amount: Decimal,
    pub vat: Decimal,
    pub reference: Option<String>,
    pub note: String,
}

impl Correction {
    /// The RD's tax code: `IA` for input tax (boxes 9 and 10), `OA` for output figures.
    pub fn code(&self) -> &'static str {
        if self.input() { "IA" } else { "OA" }
    }
    fn input(&self) -> bool {
        self.box_id == "9" || self.box_id == "10"
    }
    /// What it changes the payable tax by.
    fn payable(&self) -> Decimal {
        if self.input() { -self.vat } else { self.vat }
    }
}
pub const VAT_CHECKLIST: [&str; 5] =
    ["sales_complete", "purchases_complete", "imports_reverse_charge", "adjustments_reviewed", "figures_reconciled"];
pub const CT_CHECKLIST: [&str; 5] =
    ["revenue_complete", "expenses_complete", "adjustments_reviewed", "sbr_decision", "financials_ready"];

/// EmaraTax VAT 201 box labels (used in exports).
pub(crate) const VAT_LABELS: [(&str, &str); 20] = [
    ("1a", "Standard rated supplies in Abu Dhabi"),
    ("1b", "Standard rated supplies in Dubai"),
    ("1c", "Standard rated supplies in Sharjah"),
    ("1d", "Standard rated supplies in Ajman"),
    ("1e", "Standard rated supplies in Umm Al Quwain"),
    ("1f", "Standard rated supplies in Ras Al Khaimah"),
    ("1g", "Standard rated supplies in Fujairah"),
    ("2", "Tax refunds provided to tourists under the tax refunds for tourists scheme"),
    ("3", "Supplies subject to the reverse charge provisions"),
    ("4", "Zero rated supplies"),
    ("5", "Exempt supplies"),
    ("6", "Goods imported into the UAE"),
    ("7", "Adjustments to goods imported into the UAE"),
    ("8", "Totals"),
    ("9", "Standard rated expenses"),
    ("10", "Supplies subject to the reverse charge provisions"),
    ("11", "Totals"),
    ("12", "Total value of due tax for the period"),
    ("13", "Total value of recoverable tax for the period"),
    ("14", "Payable tax for the period"),
];

fn zero() -> Decimal {
    round2(Decimal::ZERO)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct VatBox {
    pub box_id: String,
    pub amount: Option<Decimal>,
    pub vat: Option<Decimal>,
    pub adjustment: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub code: String,
    pub severity: String,
    pub count: usize,
    pub refs: Vec<String>,
}

fn check(out: &mut Vec<Check>, code: &str, severity: &str, refs: Vec<String>) {
    if !refs.is_empty() {
        out.push(Check { code: code.into(), severity: severity.into(), count: refs.len(), refs });
    }
}

/// Tax point used for the return: the date of supply when given, else the issue date.
pub(crate) fn tax_date(s: &Stored) -> Option<Date> {
    v::parse_date(s.doc.input.supply_date.as_deref().unwrap_or(&s.doc.input.issue_date))
}

/// Whether a document belongs in this company's VAT returns (the return and the VAT summary select alike): not
/// one brought over at a cut-over, reported in the previous app's returns (docs/MIGRATION.md), nor one billed as
/// a disclosed agent, the principal's supply in the principal's return (Decree-Law Art. 9(1)).
pub(crate) fn in_returns(s: &Stored) -> bool {
    s.imported.is_none() && !s.doc.input.agent()
}

fn sign(s: &Stored) -> Decimal {
    if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE }
}

/// A bad debt written off or recovered in a return's period, with what the return and the FAF show of its invoice.
#[derive(Clone)]
pub(crate) struct BadDebtRow {
    pub emirate: Option<String>,
    pub invoice: Uuid,
    pub number: String,
    pub customer: String,
    pub trn: Option<String>,
    pub event: invoices::BadDebt,
}

struct Inputs {
    invoices: Vec<Stored>,
    drafts: Vec<Stored>,
    expenses: Vec<StoredExpense>,
    /// Expenses dated in the period that still wait for approval (not counted).
    pending: Vec<Uuid>,
    /// Issued invoices of other periods (the wash-up of a tax year reads them).
    others: Vec<Stored>,
    /// Input tax apportionment (VAT returns of a company with exempt supplies; `vat_inputs`). Boxed: these inputs
    /// live in futures the assistant and MCP nest deeply.
    recovery: Option<Box<recovery::Figures>>,
    /// Income booked straight from bank lines dated in the period (`vat_inputs`).
    income: Vec<crate::bank::Income>,
    /// Corrections of earlier returns reported in this one.
    corrections: Vec<Correction>,
    /// Purchases of the period claiming input tax more than one period after the one they could first be claimed in
    /// (`vat_inputs`).
    late: Vec<Uuid>,
    /// Purchases whose input tax the supplier charged and FTA Decision 13/2026 wants verified, not verified yet, with
    /// that input tax (`verification::at_risk`).
    unverified: Vec<(Uuid, Decimal)>,
    /// Boxes 2 and 6 as EmaraTax prefills them, and box 7 (VAT returns).
    prefilled: BTreeMap<String, Prefilled>,
    box7: Option<ImportAdjustment>,
    /// Manual journals dated in the period that credit an income account (`income_outside_documents`).
    income_journals: Vec<Uuid>,
    /// The return's period and the VAT calendar, for the return a correction belongs in.
    period: Period,
    calendar: Option<Settings>,
    /// VAT returns: the self-billed documents issued in the period (purchases, but e-invoices we issue) and the day
    /// e-invoicing applies to the company (`einvoicing_golive`).
    self_billed: Vec<Stored>,
    live_from: Date,
    /// VAT returns: every purchase in the books up to the period's end (not brought over at a cut-over), for the
    /// changes of input tax dated in the period and the cash limits over 12 months (`vat_inputs`).
    history: Vec<StoredExpense>,
    /// VAT returns: what says a purchase came as an e-invoice (`einvoice_sources`).
    einvoicing: Option<Box<EinvoiceSources>>,
    /// Older purchases `history` could not read.
    unreadable: Vec<Uuid>,
    /// Bad debts written off, and recovered, in the period (whatever the invoice's own period), with the emirate of
    /// the supply: the relief and the VAT due again (`InvoiceDoc::bad_debts`).
    bad_debts: Vec<BadDebtRow>,
    /// Issued invoices with standard-rated VAT still unpaid more than six months after their supply by the period's
    /// end: their VAT can be relieved once written off and the customer told (`bad_debt_candidates`).
    bad_debt_candidates: Vec<Uuid>,
}

/// What the check `expense_without_einvoice` reads (Decree-Law Art. 55(1)(c), 65(5)).
struct EinvoiceSources {
    /// The company's go-live on the e-invoicing system (`einvoicing_golive`).
    golive: Date,
    /// Purchases a received e-invoice was converted into (`inbound_invoices.expense_id`) or a self-billed invoice
    /// booked.
    linked: std::collections::HashSet<Uuid>,
    /// By supplier TRN, the day it is on the system: its profile's `einvoicing_since` (`true`), else the date of the
    /// first purchase converted from one of its e-invoices (`false`: known from then on, not before).
    since: std::collections::HashMap<String, (Date, bool)>,
}

async fn inputs(st: &AppState, ctx: &CompanyCtx, p: &Period) -> AppResult<Inputs> {
    let all = invoices::load_all(st, ctx).await?;
    let in_period = |s: &Stored| tax_date(s).is_some_and(|d| d >= p.start && d <= p.end);
    let (mut invoices, mut drafts, mut others) = (Vec::new(), Vec::new(), Vec::new());
    let (mut bad_debts, mut bad_debt_candidates) = (Vec::new(), Vec::new());
    for s in all {
        // A document brought over at a cut-over is written off here too: its relief is this company's.
        if s.issued() && !s.doc.input.agent() {
            let events = s.doc.bad_debts().events.into_iter().filter(|e| p.start <= e.date && e.date <= p.end);
            let buyer = s.doc.customer.as_ref().map(|c| &c.data);
            bad_debts.extend(events.map(|event| BadDebtRow {
                emirate: s.doc.input.emirate.clone(),
                invoice: s.id,
                number: s.number.clone().unwrap_or_default(),
                customer: buyer.map(|c| c.legal_name().to_string()).unwrap_or_default(),
                trn: buyer.and_then(|c| c.trn.clone()),
                event,
            }));
            let t = s.doc.totals();
            let taxed = !(t.tax_total_aed + t.margin_vat_aed).is_zero();
            let due = taxed && !t.due.is_zero() && crate::vat_records::relief_from(&s).is_some_and(|d| d < p.end);
            if due && crate::vat_records::writable(&s).is_ok() {
                bad_debt_candidates.push(s.id);
            }
        }
        if !in_returns(&s) {
            continue;
        }
        if s.status == "issued" && in_period(&s) {
            invoices.push(s);
        } else if s.status == "issued" {
            others.push(s);
        } else if s.status == "draft"
            && v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d >= p.start && d <= p.end)
        {
            drafts.push(s);
        }
    }
    let mut expenses = expenses::load_range(st, ctx, Some(p.start), Some(p.end)).await?;
    expenses.retain(|e| e.imported.is_none()); // reported in the previous app's returns
    let pending = expenses::pending_ids(st, ctx, p.start, p.end).await?;
    Ok(Inputs {
        invoices,
        drafts,
        expenses,
        pending,
        others,
        recovery: None,
        income: Vec::new(),
        corrections: Vec::new(),
        late: Vec::new(),
        unverified: Vec::new(),
        prefilled: BTreeMap::new(),
        box7: None,
        income_journals: Vec::new(),
        period: *p,
        calendar: None,
        self_billed: Vec::new(),
        live_from: Date::MAX,
        history: Vec::new(),
        einvoicing: None,
        unreadable: Vec::new(),
        bad_debts,
        bad_debt_candidates,
    })
}

/// The e-invoicing facts of `history`'s purchases (`EinvoiceSources`).
async fn einvoice_sources(
    st: &AppState,
    ctx: &CompanyCtx,
    history: &[StoredExpense],
    golive: Date,
) -> AppResult<EinvoiceSources> {
    let mut linked: std::collections::HashSet<Uuid> =
        sqlx::query_scalar("SELECT expense_id FROM inbound_invoices WHERE company_id = $1 AND expense_id IS NOT NULL")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .collect();
    linked.extend(invoices::self_billed_expenses(st, ctx).await?);
    let mut since: std::collections::HashMap<String, (Date, bool)> = std::collections::HashMap::new();
    for e in history.iter().filter(|e| linked.contains(&e.id)) {
        if let (Some(trn), Some(d)) = (e.data.supplier_trn.clone(), v::parse_date(&e.data.date)) {
            let first = since.entry(trn).or_insert((d, false));
            first.0 = first.0.min(d);
        }
    }
    for s in crate::suppliers::load_all(st, ctx).await? {
        if let (Some(trn), Some(d)) = (s.data.trn, s.data.einvoicing_since.as_deref().and_then(v::parse_date)) {
            since.insert(trn, (d, true));
        }
    }
    Ok(EinvoiceSources { golive, linked, since })
}

/// `inputs` and the period's input tax apportionment, which reads the tax year before it too (the wash-up).
async fn vat_inputs(st: &AppState, ctx: &CompanyCtx, p: &Period) -> AppResult<Inputs> {
    let mut inp = inputs(st, ctx, p).await?;
    let in_period = |s: &Stored| tax_date(s).is_some_and(|d| d >= p.start && d <= p.end);
    inp.self_billed = invoices::load_self_billed(st, ctx)
        .await?
        .into_iter()
        .filter(|s| s.issued() && s.imported.is_none() && in_period(s))
        .collect();
    inp.live_from = einvoicing_golive(st, ctx).await?;
    let income = crate::bank::income(st, ctx).await?;
    inp.income = income.iter().filter(|i| p.start <= i.date && i.date <= p.end).cloned().collect();
    inp.income_journals = ledger::income_journals(st, ctx, p.start, p.end).await?;
    inp.unverified = crate::verification::at_risk(st, ctx, &inp.expenses).await?;
    // Input tax changes of bills of any age dated in the period, 12 months of cash payments. An older purchase that
    // cannot be read leaves them out and is listed (`expense_unreadable`); the period's own stop the return (`inputs`).
    // shortcut: reads every purchase up to the period's end; keep a plaintext "settled on" day to read only the bills
    // still open and the last 13 months when companies keep years of purchases.
    let (history, unreadable) = expenses::load_readable(st, ctx, p.end).await?;
    (inp.history, inp.unreadable) = (history.into_iter().filter(|e| e.imported.is_none()).collect(), unreadable);
    inp.einvoicing = Some(Box::new(einvoice_sources(st, ctx, &inp.history, inp.live_from).await?));
    let Some(cal) = settings(&st.db, ctx.id).await? else { return Ok(inp) };
    inp.late = claimed_late(&cal, &inp.expenses, p);
    inp.calendar = Some(cal.clone());
    let s = recovery::load(st, ctx).await?;
    // The purchases of the tax year before the period (its wash-up) up to the period's end; the scheme's assets bring
    // their own purchase.
    let from = p.start.previous_day().map_or(p.start, |d| recovery::tax_year(&s, &cal, d).0);
    let (expenses, disposals, capital) = ledger::recovery_sources(st, ctx, from, p.end).await?;
    let invoices = inp.invoices.iter().chain(&inp.others).collect();
    let docs =
        recovery::Docs { invoices, expenses: &expenses, disposals: &disposals, capital: &capital, income: &income };
    inp.recovery = recovery::for_return(&s, &cal, &docs, p.start, p.end).map(Box::new);
    Ok(inp)
}

/// Purchases a return for `p` claims later than VATP017 allows: input tax is recovered in the first period in which
/// the tax invoice is received (and payment intended, Decree-Law Art. 55(1); Executive Regulation Art. 54(2)), or in
/// the next one; a later claim needs a voluntary disclosure for one of those two returns instead.
fn claimed_late(cal: &Settings, expenses: &[StoredExpense], p: &Period) -> Vec<Uuid> {
    expenses
        .iter()
        .filter(|e| !e.data.credit_note && !e.data.claimable_vat_aed().is_zero())
        .filter(|e| {
            let Some(date) = v::parse_date(&e.data.date) else { return false };
            let received = e.data.received_on.as_deref().and_then(v::parse_date).map_or(date, |r| r.max(date));
            let first = vat_period(cal, received);
            first.end.next_day().is_some_and(|d| vat_period(cal, d).end < p.start)
        })
        .map(|e| e.id)
        .collect()
}

/// The documents and VAT figures a return for `[start, end]` uses, so other exports (the FTA Audit
/// File) select exactly the same documents and can reconcile with it.
pub(crate) struct VatSnapshot {
    pub invoices: Vec<Stored>,
    pub expenses: Vec<StoredExpense>,
    pub income: Vec<crate::bank::Income>,
    /// Corrections reported in the returns of the dates, with the last day of the return reporting each.
    pub corrections: Vec<(Date, Correction)>,
    /// A return of the dates has a box 7 figure (it adjusts imports without a document).
    pub box7: bool,
    /// Bad debts written off and recovered in the dates (the VAT due again on a recovery is a supply row of the FAF).
    pub bad_debts: Vec<BadDebtRow>,
    pub drafts: usize,
    pub pending: usize,
    pub figures: Value,
}

pub(crate) async fn vat_snapshot(st: &AppState, ctx: &CompanyCtx, start: Date, end: Date) -> AppResult<VatSnapshot> {
    let mut inp = Box::pin(vat_inputs(st, ctx, &Period { start, end, due: end })).await?;
    let stored = stored_returns(st, ctx, start, end).await?;
    let corrections: Vec<(Date, Correction)> =
        stored.iter().flat_map(|(to, data)| data.corrections.iter().map(|c| (*to, c.clone()))).collect();
    let box7 = stored.iter().any(|(_, d)| {
        d.box7.as_ref().is_some_and(|x| !x.amount.is_zero() || !x.vat.is_zero())
            || d.adjustments.get("7").is_some_and(|x| !x.is_zero())
    });
    inp.corrections = corrections.iter().map(|(_, c)| c.clone()).collect();
    let (figures, _) = vat_figures(&ctx.profile(&st.db).await?, &inp, &BTreeMap::new(), false);
    Ok(VatSnapshot {
        drafts: inp.drafts.len(),
        pending: inp.pending.len(),
        figures,
        invoices: inp.invoices,
        expenses: inp.expenses,
        income: inp.income,
        corrections,
        box7,
        bad_debts: inp.bad_debts,
    })
}

/// The VAT returns whose periods lie in `[start, end]`, with the last day of each.
async fn stored_returns(st: &AppState, ctx: &CompanyCtx, start: Date, end: Date) -> AppResult<Vec<(Date, FilingData)>> {
    let rows = sqlx::query(
        "SELECT period_start, period_end, data FROM filings WHERE company_id = $1 AND kind = 'vat' \
         AND period_start >= $2 AND period_end <= $3 ORDER BY period_start",
    )
    .bind(ctx.id)
    .bind(start)
    .bind(end)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let (from, to): (Date, Date) = (r.get("period_start"), r.get("period_end"));
        let aad = filing_aad(ctx.id, "vat", from);
        let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &r.get::<Vec<u8>, _>("data"))
            .map_err(|_| AppError::internal(format!("cannot decrypt {aad}")))?;
        let data: FilingData =
            serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
        out.push((to, data));
    }
    Ok(out)
}

fn vat_figures(
    profile: &CompanyProfile,
    inp: &Inputs,
    adj: &BTreeMap<String, Decimal>,
    refund: bool,
) -> (Value, Vec<Check>) {
    let mut rows: BTreeMap<&str, (Decimal, Decimal)> = BTreeMap::new();
    let mut add = |b: &'static str, amount: Decimal, vat: Decimal| {
        let e = rows.entry(b).or_insert((zero(), zero()));
        e.0 += amount;
        e.1 += vat;
    };
    let mut rc_sales = zero();
    let mut margin_scheme = false;
    for s in &inp.invoices {
        // Box 1a-1g of the emirate of the establishment that made the supply (Executive Regulation Art. 72(2));
        // documents issued before it was recorded, the company's.
        let box1 = emirate_box(s.doc.input.emirate.as_deref().or(profile.address.emirate.as_deref()));
        let fx = s.doc.fx();
        let t = s.doc.totals();
        for b in t.breakdown {
            let (amount, vat) = (sign(s) * round2(b.taxable * fx), sign(s) * round2(b.tax * fx));
            match b.category.as_str() {
                "S" => add(box1, amount, vat),
                // Profit margin scheme: the selling price less the VAT on the margins, and that VAT, in box 1
                // of the emirate (FTA guide VATGPM1, January 2026, section 6.2).
                "N" => {
                    margin_scheme = true;
                    let margin_vat = sign(s) * t.margin_vat_aed;
                    add(box1, amount - margin_vat, margin_vat);
                }
                "Z" => add("4", amount, zero()),
                "E" => add("5", amount, zero()),
                "AE" => rc_sales += amount,
                _ => {} // out of scope: not reported
            }
        }
    }
    // Line by line: one bill can mix standard, exempt and reverse-charge supplies, each in its own box.
    for d in inp.expenses.iter().flat_map(|e| e.data.parts()) {
        let (d, t) = (&d, d.totals());
        // The input tax this document recovers itself; residual input tax is added below at the period's percentage.
        let direct =
            if d.attribution == "taxable" { d.recoverable_percent / Decimal::ONE_HUNDRED } else { Decimal::ZERO };
        match (d.treatment.as_str(), d.customs.as_str()) {
            // Import VAT paid at customs is recovered like VAT on a tax invoice: no FTA text names its box; box 9 follows
            // VATP012, where the statement of VAT paid at import is "recovered via Box 9".
            ("standard", _) | ("import_goods", "paid_at_customs") if !t.recoverable_vat_aed.is_zero() => {
                add("9", round2(t.net_aed * direct), t.recoverable_vat_aed)
            }
            ("reverse_charge", _) => {
                add("3", t.net_aed, t.vat_aed);
                add("10", round2(t.net_aed * direct), t.recoverable_vat_aed);
            }
            // A registered importer's reverse charge (Decree-Law Art. 48(1); Executive Regulation Art. 48(1)).
            ("import_goods", "reverse_charge") => {
                add("6", t.net_aed, t.vat_aed);
                add("10", round2(t.net_aed * direct), t.recoverable_vat_aed);
            }
            // Goods bought to resell under the profit margin scheme: their price in box 9, without VAT, in the
            // period they are bought (VATGPM1 section 6.3).
            ("margin_goods", _) => {
                margin_scheme = true;
                add("9", t.net_aed, zero());
            }
            // Goods under a customs suspension or in a designated zone are not imported yet (Executive Regulation
            // Art. 47(1)): no VAT until their release is recorded as an import.
            _ => {}
        }
    }
    if let Some(r) = &inp.recovery {
        let (net9, vat9, net10, vat10) = r.period.boxes();
        add("9", net9, vat9);
        add("10", net10, vat10);
    }
    // Input tax of bills that changed after their tax point, on a day of this period (`input_vat_changes`): box 9's and
    // box 10's adjustment columns (FTA VAT Returns User Guide, box 9: unpaid six months after the due date, recovered
    // again when paid).
    let in_period = |d: Date| inp.period.start <= d && d <= inp.period.end;
    let mut changes: Vec<(&StoredExpense, expenses::InputVatChange)> = inp
        .history
        .iter()
        .flat_map(|e| e.input_vat_changes().into_iter().filter(|c| in_period(c.date)).map(move |c| (e, c)))
        .collect();
    changes.sort_by_key(|(e, c)| (c.date, e.id));
    let (auto9, auto10) = changes.iter().fold((zero(), zero()), |(a, b), (_, c)| (a + c.box9, b + c.box10));
    // Income booked straight from a bank line, by its treatment (docs/TAX-FILING.md "Income outside invoices").
    for i in &inp.income {
        match i.treatment.as_str() {
            "zero" => add("4", i.aed, zero()),
            "exempt" => add("5", i.aed, zero()),
            _ => {}
        }
    }
    for c in &inp.corrections {
        if let Some(b) = CORRECTION_BOXES.iter().find(|b| **b == c.box_id) {
            add(b, round2(c.amount), round2(c.vat));
        }
    }
    // Bad debts in the emirate box of the supply (Decree-Law Art. 64; FTA VATP024): the relief in the adjustment column,
    // VAT only and negative as that column takes it; on a payment after the write-off the VAT is due again, in the VAT
    // column (the adjustment column takes no positive amount: FTA VAT Returns User Guide, boxes 1a-1g).
    let mut relief: BTreeMap<&str, Decimal> = BTreeMap::new();
    for r in &inp.bad_debts {
        let b = emirate_box(r.emirate.as_deref().or(profile.address.emirate.as_deref()));
        match r.event.written_off {
            true => *relief.entry(b).or_insert_with(zero) -= r.event.vat,
            false => add(b, zero(), r.event.vat),
        }
    }

    let a = |b: &str| adj.get(b).copied().unwrap_or_else(zero);
    let get = |b: &str| rows.get(b).copied().unwrap_or((zero(), zero()));
    let mut boxes: Vec<VatBox> = Vec::new();
    let mut push = |b: &str, amount: Option<Decimal>, vat: Option<Decimal>, adjustment: Option<Decimal>| {
        boxes.push(VatBox { box_id: b.into(), amount, vat, adjustment })
    };
    let (mut out_amount, mut out_vat, mut out_adj) = (zero(), zero(), zero());
    for (b, _) in EMIRATE_BOXES {
        let (amount, vat) = get(b);
        let adjustment = a(b) + relief.get(b).copied().unwrap_or_else(zero);
        push(b, Some(amount), Some(vat), Some(adjustment));
        (out_amount, out_vat, out_adj) = (out_amount + amount, out_vat + vat, out_adj + adjustment);
    }
    // Boxes 2 and 6 as EmaraTax prefills them, when entered: the tourist refunds the scheme's operator reported (zero or
    // negative, lowering the output tax) and the imports customs reported; box 6 is otherwise the imports recorded here.
    let prefilled = |b: &str| inp.prefilled.get(b).map(|p| (round2(p.amount), round2(p.vat)));
    let (amount2, vat2) = prefilled("2").unwrap_or((zero(), zero()));
    push("2", Some(amount2), Some(vat2), None);
    (out_amount, out_vat) = (out_amount + amount2, out_vat + vat2);
    for b in ["3", "4", "5", "6"] {
        let (amount, vat) = if b == "6" { prefilled(b).unwrap_or(get(b)) } else { get(b) };
        let vat_col = if b == "4" || b == "5" { None } else { Some(vat) };
        push(b, Some(amount), vat_col, None);
        (out_amount, out_vat) = (out_amount + amount, out_vat + vat);
    }
    // Box 7 has no adjustment column: a net amount and its VAT, both signed, in box 8's totals. Returns stored before it
    // had an amount keep their VAT-only figure (`adjustments["7"]`).
    let (amount7, vat7) = inp.box7.as_ref().map_or((zero(), a("7")), |x| (round2(x.amount), round2(x.vat)));
    push("7", Some(amount7), Some(vat7), None);
    (out_amount, out_vat) = (out_amount + amount7, out_vat + vat7);
    push("8", Some(out_amount), Some(out_vat), Some(out_adj));
    let (in9, in10) = (get("9"), get("10"));
    // The partial exemption wash-up and actual-use adjustments and the capital assets scheme go in box 9's adjustment
    // column (Executive Regulation Art. 55(9)-(11), 58(15)-(16); VATGIT1; FTA "VAT User Guide | Returns" (2021), box 9).
    let wash_up = inp.recovery.as_ref().map_or_else(zero, |r| r.adjustment);
    push("9", Some(in9.0), Some(in9.1), Some(a("9") + wash_up + auto9));
    push("10", Some(in10.0), Some(in10.1), Some(a("10") + auto10));
    let (in_amount, in_vat, in_adj) = (in9.0 + in10.0, in9.1 + in10.1, a("9") + wash_up + auto9 + a("10") + auto10);
    push("11", Some(in_amount), Some(in_vat), Some(in_adj));
    let due = out_vat + out_adj;
    let recoverable = in_vat + in_adj;
    push("12", None, Some(due), None);
    push("13", None, Some(recoverable), None);
    push("14", None, Some(due - recoverable), None);

    let mut checks = Vec::new();
    check(&mut checks, "drafts_in_period", "warning", inp.drafts.iter().map(|s| s.id.to_string()).collect());
    let reported = inp.income.iter().filter(|i| i.treatment != "out_of_scope");
    check(&mut checks, "bank_income", "info", reported.map(|i| i.id.to_string()).collect());
    correction_checks(&mut checks, &inp.corrections, &inp.period, inp.calendar.as_ref());
    check(&mut checks, "expense_pending_approval", "warning", inp.pending.iter().map(Uuid::to_string).collect());
    // Purchases one of whose lines matches.
    let lines = |f: &dyn Fn(&expenses::ExpenseData) -> bool| -> Vec<String> {
        inp.expenses.iter().filter(|e| e.data.parts().iter().any(f)).map(|e| e.id.to_string()).collect()
    };
    let std_line = |d: &expenses::ExpenseData| d.treatment == "standard";
    // Income a manual journal credits reaches no box: VAT reads documents (RD 3.2.2; docs/TAX-FILING.md).
    check(
        &mut checks,
        "income_outside_documents",
        "warning",
        inp.income_journals.iter().map(Uuid::to_string).collect(),
    );
    if let Some((amount6, vat6)) = prefilled("6").filter(|p| *p != get("6")) {
        let (recorded, box7) = (get("6"), (amount7, vat7));
        let explained = box7 == (recorded.0 - amount6, recorded.1 - vat6);
        let imports = lines(&|d| d.treatment == "import_goods" && d.customs == "reverse_charge");
        check(&mut checks, "box6_differs_from_customs", if explained { "info" } else { "warning" }, imports);
    }
    check(
        &mut checks,
        "expense_missing_trn",
        "error",
        lines(&|d| {
            std_line(d) && d.supplier_trn.is_none() && !d.claimable_vat_aed().is_zero() && d.attribution != "exempt"
        }),
    );
    check(
        &mut checks,
        "expense_vat_mismatch",
        "warning",
        lines(&|d| std_line(d) && (d.vat_amount - round2(d.net_amount * Decimal::new(5, 2))).abs() > Decimal::ONE),
    );
    // Received reverse-charge invoices converted before the recipient's VAT was computed show the supplier's 0.
    check(
        &mut checks,
        "expense_reverse_charge_no_vat",
        "warning",
        lines(&|d| d.treatment == "reverse_charge" && d.vat_amount.is_zero() && !d.net_amount.is_zero()),
    );
    check(
        &mut checks,
        "blocked_input_claimed",
        "warning",
        lines(&|d| {
            ["entertainment", "vehicles"].contains(&d.category.as_str())
                && !d.claimable_vat_aed().is_zero()
                && d.attribution != "exempt"
        }),
    );
    // Employee benefits from Cabinet Decision 149/2026 on: input tax only under an exception of Art. 53(1)(c), and
    // health insurance only for the employee, one spouse and three children under 18.
    check(
        &mut checks,
        "employee_benefit_input_claimed",
        "warning",
        lines(&|d| {
            let (Some(on), b) = (d.tax_point(), d.employee_benefit.clone().unwrap_or_default()) else { return false };
            let days = d.service_period().map(|(s, e)| (e - s).whole_days() + 1);
            d.category == "employee_benefits"
                && on >= expenses::benefits_rule_from()
                && !d.claimable_vat_aed().is_zero()
                && d.attribution != "exempt"
                && b.assess(on, days) != Ok(None)
        }),
    );
    check(&mut checks, "input_tax_recovered_late", "warning", inp.late.iter().map(Uuid::to_string).collect());
    // A warning, never a figure: Decree-Law Art. 54 (bis) lets the FTA deny input tax the buyer did not verify as FTA
    // Decision 13/2026 says; deferring it is the company's choice (docs/SUPPLIERS.md "Verification").
    let unverified = inp.unverified.iter().map(|(id, _)| id.to_string()).collect();
    check(&mut checks, "input_tax_supplier_unverified", "warning", unverified);
    check(&mut checks, "expense_unreadable", "error", inp.unreadable.iter().map(Uuid::to_string).collect());
    let adjusted: std::collections::BTreeSet<Uuid> = changes.iter().map(|(e, _)| e.id).collect();
    check(&mut checks, "input_tax_adjusted", "info", adjusted.iter().map(Uuid::to_string).collect());
    // Cash payments (Executive Regulation Art. 54(3); MD 256/2026 Art. 3-4; docs/TAX-FILING.md "Cash payments").
    let of = |f: &dyn Fn(&StoredExpense) -> bool| -> Vec<String> {
        inp.expenses.iter().filter(|e| f(e)).map(|e| e.id.to_string()).collect()
    };
    check(&mut checks, "input_tax_cash_over_limit", "error", of(&|e| !e.data.cash_blocked_vat().is_zero()));
    let named = |ids: Vec<Uuid>| ids.iter().map(Uuid::to_string).collect();
    check(
        &mut checks,
        "input_tax_cash_over_aggregate",
        "error",
        named(expenses::cash_over_year(&inp.history, &inp.expenses)),
    );
    check(&mut checks, "cash_part_paid", "warning", of(&|e| e.data.cash_part_paid()));
    check(&mut checks, "cash_split_suspected", "warning", named(expenses::cash_split(&inp.history, &inp.expenses)));
    // Evidence of input tax (Decree-Law Art. 55(1)): a tax invoice on file, in e-invoice form once the supplier and the
    // company are on the e-invoicing system (Art. 55(1)(c), 65(5)), and for the reverse charge and imports the documents
    // that replaced the self-invoice from 1 January 2026 (Art. 48(1) as replaced by Decree-Law 16/2025).
    let linked = |e: &StoredExpense| inp.einvoicing.as_ref().is_some_and(|s| s.linked.contains(&e.id));
    let claimed = |d: &expenses::ExpenseData| !d.claimable_vat_aed().is_zero() && d.attribution != "exempt";
    let standard = |e: &StoredExpense| !e.data.credit_note && e.data.parts().iter().any(|d| std_line(d) && claimed(d));
    check(
        &mut checks,
        "expense_without_tax_invoice",
        "warning",
        of(&|e| standard(e) && e.attachment_type.is_none() && !linked(e)),
    );
    let rc_from = Date::from_calendar_date(2026, Month::January, 1).expect("valid");
    check(
        &mut checks,
        "expense_reverse_charge_undocumented",
        "warning",
        of(&|e| {
            !e.data.credit_note
                && v::parse_date(&e.data.date).is_some_and(|d| d >= rc_from)
                && e.data.parts().iter().any(|d| {
                    let import = d.treatment == "import_goods";
                    (import || d.treatment == "reverse_charge")
                        && claimed(d)
                        && (e.attachment_type.is_none() || (import && d.permit_no.is_none()))
                })
        }),
    );
    if let Some(s) = &inp.einvoicing {
        let (warning, info) = einvoice_missing(s, &inp.expenses, &|e| standard(e) && !linked(e));
        let severity = if warning.is_empty() { "info" } else { "warning" };
        check(&mut checks, "expense_without_einvoice", severity, warning.into_iter().chain(info).collect());
    }
    check(
        &mut checks,
        "customer_missing_trn",
        "info",
        inp.invoices
            .iter()
            .filter(|s| {
                s.doc.customer.as_ref().is_some_and(|c| {
                    c.data.kind == "business" && c.data.trn.is_none() && c.data.address.country == "AE"
                }) && s.doc.input.lines.iter().any(|l| l.tax_category == "S")
            })
            .map(|s| s.id.to_string())
            .collect(),
    );
    // Tax invoices and tax credit notes issued after the VAT law's 14 days (or a simplified one after its date of
    // supply): AED 2,500 a case (Decree-Law Art. 67(1), 62(2); Cabinet Decision 40/2017 Table 3 items 4-5).
    let late = |credit: bool| -> Vec<String> {
        let late = inp.invoices.iter().filter(|s| s.doc.issued_late_days.is_some() && s.doc.input.credit() == credit);
        late.map(|s| s.id.to_string()).collect()
    };
    check(&mut checks, "invoice_issued_late", "warning", late(false));
    check(&mut checks, "credit_note_issued_late", "warning", late(true));
    // From the company's go-live (`einvoicing_golive`), its sales and self-billed documents but a consumer's
    // simplified invoices (pint_ae::consumer) and the transactions MD 197/2026 excludes.
    let einvoices = || crate::mandate::einvoices(inp.invoices.iter().chain(&inp.self_billed), inp.live_from);
    check(
        &mut checks,
        "einvoice_not_sent",
        "info",
        // Sent through a provider's live service: a sandbox or test transmission reaches neither the buyer nor the
        // FTA (EInvoiceState::sent, MD 243/2025 Art. 6(5), (7)).
        einvoices().filter(|s| !s.doc.einvoice.sent()).map(|s| s.id.to_string()).collect(),
    );
    // Sent, but the provider has not confirmed that the FTA has its tax data: the person must make sure it does (MoF
    // E-invoicing Guidelines App. 3 §15.3, MD 243/2025 Art. 6(6)). A provider that never says is listed too.
    let unreported = |s: &&Stored| {
        let r = s.doc.einvoice.reporting.as_ref().map(|r| r.status.as_str());
        s.doc.einvoice.sent() && !matches!(r, Some("reported" | "not_required"))
    };
    check(
        &mut checks,
        "einvoice_not_reported",
        "info",
        einvoices().filter(unreported).map(|s| s.id.to_string()).collect(),
    );
    if !rc_sales.is_zero() {
        check(&mut checks, "domestic_reverse_charge_sales", "info", vec![rc_sales.to_string()]);
    }
    // Issued without the buyer's declarations or a verified registration (warned only, or before the check existed):
    // the supply is standard rated, its VAT due in box 1 (VATP047).
    check(
        &mut checks,
        "domestic_reverse_charge_conditions",
        "error",
        inp.invoices
            .iter()
            .filter(|s| !invoices::rc_unmet(&s.doc, tax_date(s)).is_empty())
            .map(|s| s.id.to_string())
            .collect(),
    );
    check(&mut checks, "bad_debt_candidates", "info", inp.bad_debt_candidates.iter().map(Uuid::to_string).collect());
    // Exports whose goods were not shown to have left by their deadline: taxed at 5% as a supply in the State
    // (Executive Regulation Art. 30(9)), unless a debit note charges it already.
    let on = inp.period.end.min(today());
    let charged = crate::vat_records::charged_exports(inp.invoices.iter().chain(&inp.others));
    let overdue =
        inp.invoices.iter().chain(&inp.others).filter(|s| invoices::export_overdue(s, on, charged.contains(&s.id)));
    check(&mut checks, "export_evidence_missing", "warning", overdue.map(|s| s.id.to_string()).collect());
    // Goods between two designated zones are outside the scope while they stay under customs control (Decree-Law Art.
    // 51(1)): 5% on them may be tax that was not due (docs/TAX-FILING.md "Designated zones").
    let zoned = |s: &&Stored| {
        s.doc.seller.as_ref().is_some_and(|p| p.designated_zone.is_some())
            && s.doc.customer.as_ref().is_some_and(|c| c.data.designated_zone.is_some())
            && s.doc.input.lines.iter().any(|l| l.tax_category == "S" && l.item_type == "G")
    };
    check(
        &mut checks,
        "dz_goods_standard_rated",
        "warning",
        inp.invoices.iter().filter(zoned).map(|s| s.id.to_string()).collect(),
    );
    let mut recovered: Vec<String> =
        inp.bad_debts.iter().filter(|r| !r.event.written_off).map(|r| r.invoice.to_string()).collect();
    recovered.dedup();
    check(&mut checks, "bad_debt_recovered", "info", recovered);
    let ids =
        |f: &dyn Fn(&StoredExpense) -> bool| inp.expenses.iter().filter(|e| f(e)).map(|e| e.id.to_string()).collect();
    if inp.recovery.as_ref().is_some_and(|r| !r.period.computed) {
        let residual = ids(&|e| !e.data.totals().residual_vat_aed.is_zero());
        check(&mut checks, "expense_recovery_percent_unknown", "warning", residual);
    }
    let suspended = ids(&|e| e.data.parts().iter().any(|d| d.treatment == "import_goods" && d.customs == "suspended"));
    check(&mut checks, "expense_import_suspended", "info", suspended);

    let mut figures = json!({
        "emirate": profile.address.emirate.as_deref().unwrap_or("DXB"), // the company's; supplies may be elsewhere
        "boxes": boxes.iter().map(|b| json!({ "box": b.box_id, "amount": b.amount, "vat": b.vat, "adjustment": b.adjustment })).collect::<Vec<_>>(),
        "payable": due - recoverable,
        "refund_requested": refund && due - recoverable < Decimal::ZERO,
        "documents": {
            "invoices": inp.invoices.iter().filter(|s| s.kind == "invoice").count(),
            "credit_notes": inp.invoices.iter().filter(|s| s.kind == "credit_note").count(),
            "expenses": inp.expenses.len(),
        },
        "reverse_charge_sales": rc_sales,
        // The return asks whether the profit margin scheme was used in the period: answer Yes when true. That is
        // how the FTA is told the scheme is applied (Decree-Law Art. 43(1); VATGPM1 section 6.1).
        "profit_margin_scheme": margin_scheme,
    });
    if let Some(r) = &inp.recovery {
        figures["recovery"] = json!(r);
    }
    // Only when there is something: figures approved before would otherwise read as changed since approval. No names:
    // the AI review gets the figures.
    let cash_blocked: Decimal = inp.expenses.iter().map(|e| e.data.cash_blocked_vat()).sum();
    if !changes.is_empty() || !cash_blocked.is_zero() {
        let rows: Vec<Value> = changes
            .iter()
            .map(|(e, c)| json!({ "expense_id": e.id, "date": c.date.to_string(), "reason": c.reason, "box9": c.box9, "box10": c.box10 }))
            .collect();
        figures["input_vat"] =
            json!({ "box9": auto9, "box10": auto10, "changes": rows, "cash_blocked_vat": cash_blocked });
    }
    // Box 6 shows customs' figure: the imports recorded here, and box 7 as the difference, for the user to accept.
    if let Some((amount6, vat6)) = prefilled("6") {
        let recorded = get("6");
        figures["recorded_6"] = json!({ "amount": recorded.0, "vat": recorded.1 });
        figures["box7_proposed"] = json!({ "amount": recorded.0 - amount6, "vat": recorded.1 - vat6 });
    }
    if let Some(x) = inp.box7.as_ref().filter(|x| !x.amount.is_zero() || !x.vat.is_zero()) {
        figures["import_adjustment"] = json!({ "reference": x.reference, "note": x.note });
    }
    // Only when there is some: returns approved before keep their figures as they were.
    if !relief.is_empty() {
        figures["bad_debt_relief"] = json!(relief);
    }
    (figures, checks)
}

/// Purchases typed in although their supplier's tax invoice was due as an e-invoice (`expense_without_einvoice`, as
/// `(warning, information)` refs): domestic, from a supplier with a TRN, dated from the company's go-live. A warning
/// from the supplier's day on the system (its profile's `einvoicing_since`, before which none is listed, or the first
/// of its e-invoices converted here) and from 1 July 2027, when every business is on it (MD 244/2025 as amended by MD
/// 66/2026); information from 1 January 2027 while the supplier's phase is unknown. The exclusions of MD 243/2025 Art.
/// 4 (as replaced by MD 197/2026) carry no UAE VAT (exempt, zero-rated or outside the scope), so `typed` never takes
/// them; a profile date later than everyone's silences a supplier the Minister excludes.
fn einvoice_missing(
    s: &EinvoiceSources,
    expenses: &[StoredExpense],
    typed: &dyn Fn(&StoredExpense) -> bool,
) -> (Vec<String>, Vec<String>) {
    let first = |m| Date::from_calendar_date(2027, m, 1).expect("valid");
    let (everyone, earliest) = (first(Month::July), first(Month::January));
    let (mut warning, mut info) = (Vec::new(), Vec::new());
    for e in expenses.iter().filter(|e| e.data.supplier_country == "AE" && typed(e)) {
        let (Some(trn), Some(date)) = (e.data.supplier_trn.as_ref(), v::parse_date(&e.data.date)) else { continue };
        if date < s.golive {
            continue;
        }
        let warn = match s.since.get(trn) {
            Some((since, true)) if date < *since => continue,
            Some((since, from_profile)) if *from_profile || date >= *since => true,
            _ if date >= everyone => true,
            _ if date >= earliest => false,
            _ => continue,
        };
        if warn { &mut warning } else { &mut info }.push(e.id.to_string());
    }
    (warning, info)
}

/// Where the law sends the corrections of each earlier return (Executive Regulation of the Tax Procedures Law, Cabinet
/// Decision 74/2023 as amended by 17/2026, Art. 10(1); FTA Decision 8/2024 Art. 1-2):
/// - payable tax raised by more than AED 10,000: a voluntary disclosure, not this return (blocks approval);
/// - no difference in tax, but supplies moved between emirates or zero-rated or exempt supplies misreported: a voluntary
///   disclosure (blocks approval);
/// - payable tax lowered: a voluntary disclosure is optional (Tax Procedures Law Art. 10(3)), the regulation gives no
///   in-return route (information);
/// - found on a day when an earlier return was not due yet: that return, or the one of the period it was found in,
///   whichever is earlier, takes it (Art. 10(1)(b)(1)).
fn correction_checks(out: &mut Vec<Check>, corrections: &[Correction], p: &Period, cal: Option<&Settings>) {
    let mut by_period: BTreeMap<&str, Vec<&Correction>> = BTreeMap::new();
    for c in corrections {
        by_period.entry(&c.period).or_default().push(c);
    }
    let (mut disclose, mut no_difference, mut favour, mut late) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (period, rows) in &by_period {
        let net: Decimal = rows.iter().map(|c| c.payable()).sum();
        let emirates: Vec<&&Correction> =
            rows.iter().filter(|c| EMIRATE_BOXES.iter().any(|(b, _)| *b == c.box_id)).collect();
        let moved = emirates.iter().any(|c| c.amount > Decimal::ZERO)
            && emirates.iter().any(|c| c.amount < Decimal::ZERO)
            && emirates.iter().map(|c| c.vat).sum::<Decimal>().is_zero();
        let zero_or_exempt = rows.iter().any(|c| c.box_id == "4" || c.box_id == "5");
        if net > CORRECTION_LIMIT {
            disclose.push(period.to_string());
        } else if moved || (zero_or_exempt && net.is_zero()) {
            no_difference.push(period.to_string());
        } else if net < Decimal::ZERO {
            favour.push(period.to_string());
        }
        let Some(cal) = cal else { continue };
        // The return that should hold an error found on `found`: the one of an earlier period not due yet, else the one
        // of the period it was found in.
        let belongs = |found: Date| {
            let here = vat_period(cal, found);
            let before = here.start.previous_day().map(|d| vat_period(cal, d));
            before.filter(|b| found < b.due && b.start.to_string() != **period).map_or(here.start, |b| b.start)
        };
        if rows.iter().filter_map(|c| c.found_on.as_deref().and_then(v::parse_date)).any(|f| belongs(f) < p.start) {
            late.push(period.to_string());
        }
    }
    check(out, "correction_needs_voluntary_disclosure", "error", disclose);
    check(out, "correction_no_tax_difference", "error", no_difference);
    check(out, "correction_in_taxpayers_favour", "info", favour);
    check(out, "correction_later_than_required", "warning", late);
}

/// Checks of a VAT return that stop its approval: what they flag goes to the FTA as a voluntary disclosure instead.
const DISCLOSURE_CHECKS: [&str; 2] = ["correction_needs_voluntary_disclosure", "correction_no_tax_difference"];

/// A VAT figure: `vat` of box `b` of `figures` (`column`: `vat` or `adjustment`).
fn box_value(figures: &Value, b: &str, column: &str) -> Decimal {
    let row = figures["boxes"].as_array().into_iter().flatten().find(|x| x["box"] == b);
    row.and_then(|x| x[column].as_str()).and_then(|x| x.parse().ok()).unwrap_or_default()
}

/// What a return's figures add to boxes 12 and 13 that books nothing on `basis`: adjustment columns (not the partial
/// exemption adjustments, which post, nor on the accrual basis the input tax changes of bills, `ledger::
/// input_vat_postings`), boxes 2 and 7, box 6 as customs prefilled it, and corrections of earlier returns.
pub(crate) fn entered(figures: &Value, corrections: &[Correction], basis: ledger::Basis) -> (Decimal, Decimal) {
    let num = |v: &Value| v.as_str().and_then(|x| x.parse::<Decimal>().ok()).unwrap_or_default();
    let bills = &figures["input_vat"];
    let booked =
        if basis == ledger::Basis::Accrual { num(&bills["box9"]) + num(&bills["box10"]) } else { Decimal::ZERO };
    let customs =
        figures["recorded_6"].is_object().then(|| box_value(figures, "6", "vat") - num(&figures["recorded_6"]["vat"]));
    let (oa, ia) = corrections.iter().fold((Decimal::ZERO, Decimal::ZERO), |(o, i), c| {
        if c.input() { (o, i + round2(c.vat)) } else { (o + round2(c.vat), i) }
    });
    // Bad-debt relief books (`ledger::write_off_postings`): it is no entered figure.
    let relief: Decimal = figures["bad_debt_relief"].as_object().into_iter().flat_map(|m| m.values()).map(num).sum();
    let output = box_value(figures, "8", "adjustment") - relief
        + box_value(figures, "2", "vat")
        + box_value(figures, "7", "vat")
        + customs.unwrap_or_default()
        + oa;
    let input = box_value(figures, "11", "adjustment") - num(&figures["recovery"]["adjustment"]) - booked + ia;
    (output, input)
}

/// The VAT accounts of the books against boxes 12 and 13 (RD 3.2.3: the returns reconcile with the accounting records).
/// The books' side (`books`, on the company's basis): what entries dated in `[start, end]` credit to 2100 and debit to
/// 1300, VAT paid to or refunded by the FTA (bank lines on 2100) left out; residual input tax moved to 7260 at the
/// period's end stays in, so 1300 holds what is recovered. The difference is split by cause: `entered` (figures of the
/// return that book nothing) and `timing`: the VAT of the return's documents (`in_return`, as the accrual entries carry
/// it) not in the books of the period (a date of supply in another period; on the cash basis, not paid yet), less
/// other returns' documents in them. `unexplained` is what is left.
pub(crate) fn vat_accounts(
    (accrual, books): (&[ledger::Posting], &[ledger::Posting]),
    (start, end): (Date, Date),
    in_return: &std::collections::HashSet<Uuid>,
    figures: &Value,
    entered: (Decimal, Decimal),
) -> Value {
    let vat = |p: &ledger::Posting| -> (Decimal, Decimal) {
        let sum =
            |code: &str| -> Decimal { p.lines.iter().filter(|l| l.account == code).map(|l| l.debit - l.credit).sum() };
        (-sum(ledger::acct::VAT_OUTPUT), sum(ledger::acct::VAT_INPUT))
    };
    let (mut held, mut timing) = ((Decimal::ZERO, Decimal::ZERO), (Decimal::ZERO, Decimal::ZERO));
    // A bill's input VAT changes belong to the return of their own day, as the period's own entries do.
    let document = |p: &ledger::Posting| p.source_id.is_some() && p.source != ledger::INPUT_VAT;
    for p in books.iter().filter(|p| p.source != "bank" && start <= p.date && p.date <= end) {
        let (output, input) = vat(p);
        held = (held.0 + output, held.1 + input);
        // A document's entries here are replaced below by all its VAT; entries of no document are the period's own.
        if document(p) {
            timing = (timing.0 - output, timing.1 - input);
        }
    }
    // A bad debt's entries belong to the return of their own date, whichever return holds the invoice.
    let ours = |p: &&ledger::Posting| match p.source {
        "bad_debt" | "bad_debt_recovered" => start <= p.date && p.date <= end,
        _ => document(p) && p.source_id.is_some_and(|id| in_return.contains(&id)),
    };
    for p in accrual.iter().filter(|p| p.source != "bank").filter(ours) {
        let (output, input) = vat(p);
        timing = (timing.0 + output, timing.1 + input);
    }
    // Sums that cancel out can be a negative zero: shown as 0.00.
    let aed = |d: Decimal| if d.is_zero() { zero() } else { round2(d) };
    let side = |ret: Decimal, books: Decimal, entered: Decimal, timing: Decimal| {
        let left = aed(ret - books - entered - timing);
        let row = json!({ "books": aed(books), "return": aed(ret), "entered": aed(entered), "timing": aed(timing),
                          "unexplained": left });
        (row, left.is_zero())
    };
    let (output, out_ok) = side(box_value(figures, "12", "vat"), held.0, entered.0, timing.0);
    let (input, in_ok) = side(box_value(figures, "13", "vat"), held.1, entered.1, timing.1);
    json!({ "output": output, "input": input, "ok": out_ok && in_ok })
}

/// [`vat_accounts`] of a VAT return: its figures as shown against the books on the company's basis.
async fn vat_accounts_of(st: &AppState, ctx: &CompanyCtx, f: &Ctx, shown: &Value, inp: &Inputs) -> AppResult<Value> {
    let basis = ledger::settings(st, ctx).await?.basis;
    let books = Box::pin(ledger::Books::load(st, ctx)).await?;
    let (accrual, held) = (books.postings(ledger::Basis::Accrual), books.postings(basis));
    let ids = inp.invoices.iter().map(|s| s.id).chain(inp.expenses.iter().map(|e| e.id)).collect();
    let period = (f.period.start, f.period.end);
    let mut out = vat_accounts((&accrual, &held), period, &ids, shown, entered(shown, &f.data.corrections, basis));
    out["basis"] = json!(basis);
    Ok(out)
}

/// Corporate Tax for the period from the ledger (both bases), the company CT profile and this
/// return's choices, after replaying earlier Tax Periods for the loss pool and the relief test.
/// Filed or approved earlier periods use their approved snapshot, so later corrections to the books
/// do not change what was already filed.
/// CT Law Art. 39(1)(a) from the shareholder register, for a period whose return has no answer of its own: the same
/// persons must have held at least 50% from the start of the Tax Period in which the oldest loss carried in was
/// incurred to the end of this one. `None` (the return's default, losses continue) without losses to carry, without
/// a register on that first day, or when the user answered: the same or a similar business carried on after the
/// change (Art. 39(1)(b)) is the user's judgement, not the register's.
async fn register_continuity(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &Settings,
    answer: &corporate_tax::PeriodInputs,
    input: &corporate_tax::Input,
) -> AppResult<Option<bool>> {
    let oldest = input.losses.iter().filter(|l| l.amount > Decimal::ZERO).map(|l| l.origin_end).min();
    let (None, Some(oldest)) = (answer.loss_continuity, oldest) else { return Ok(None) };
    crate::registers::continuity_keep(st, ctx, ct_period(s, oldest).start, input.end).await
}

async fn ct_figures(st: &AppState, ctx: &CompanyCtx, f: &Ctx, inp: &Inputs) -> AppResult<(Value, Vec<Check>)> {
    let s = settings(&st.db, ctx.id)
        .await?
        .ok_or_else(|| AppError::conflict("not_configured", "Set up the tax calendar first"))?;
    let profile = corporate_tax::load_profile(st, ctx).await?;
    let books = ledger::Books::load(st, ctx).await?;
    let ct_start = corporate_tax::sbr_window().0;

    // Earlier Tax Periods, oldest first (at most 8; none before CT started or before the first period).
    let mut earlier = Vec::new();
    let mut cursor = f.period.start;
    while earlier.len() < 8 {
        let Some(prev_day) = cursor.previous_day() else { break };
        let q = ct_period(&s, prev_day);
        // Nothing before the first Tax Period is one: the regular year holding the day before a short first period
        // overlaps it.
        if q.start < ct_start || s.ct_first.is_some_and(|(first, _)| q.start < first) {
            break;
        }
        cursor = q.start;
        earlier.push(q);
    }
    earlier.reverse();

    let mut losses = profile.opening_losses.clone();
    let mut prior = profile.history.clone();
    // A Qualifying Free Zone Person's revenue is classified in every period replayed: postings derived once per basis.
    let derived: [Vec<ledger::Posting>; 2] = if profile.qualifying_free_zone {
        [books.postings(ledger::Basis::Accrual), books.postings(ledger::Basis::Cash)]
    } else {
        Default::default()
    };
    let postings = |b: corporate_tax::Basis| &derived[usize::from(b == corporate_tax::Basis::Cash)];
    // A Qualifying Free Zone Person: why each Tax Period failed a condition, if it did, oldest first (`qfzp::lost`).
    // shortcut: only the 8 periods replayed here are read; a chain of failures older than that is not seen (CT
    // started in June 2023, so not before about 2035). Store the status per period when such histories appear.
    let mut failed: Vec<Option<&'static str>> = Vec::new();
    for q in &earlier {
        let q = *q;
        let past = load(st, ctx, "ct", q).await?;
        let approved = past.data.approved.as_ref().map(|a| &a.figures);
        let snapshot = approved.map(|a| &a["ct_result"]).filter(|r| r.is_object());
        let result: corporate_tax::Result = match snapshot.and_then(|r| serde_json::from_value(r.clone()).ok()) {
            Some(r) => r,
            None => {
                let first = s.ct_first.is_some_and(|(a, _)| a == q.start);
                let (mut input, _) = corporate_tax::period_input(
                    &books,
                    &profile,
                    q.start,
                    q.end,
                    first,
                    &past.data.ct,
                    &past.data.adjustments,
                    past.data.sbr_elected,
                    losses.clone(),
                    prior.clone(),
                );
                if let Some(keep) = register_continuity(st, ctx, &s, &past.data.ct, &input).await? {
                    input.loss_continuity = keep;
                }
                corporate_tax::compute(&input)
            }
        };
        if profile.qualifying_free_zone {
            // Filed periods keep what their approved figures say; the others are worked out again.
            failed.push(match approved {
                Some(a) if a["qfzp"].is_object() => {
                    let conditions = serde_json::from_value(a["inputs"]["qfzp_conditions"].clone()).unwrap_or_default();
                    qfzp_failure(a["qfzp"]["de_minimis_met"].as_bool().unwrap_or(true), &conditions)
                }
                None if result.taxable_person => {
                    let lines = qfzp_lines(&books, postings(result.basis), &q, &profile, &past.data.qfzp_overrides);
                    qfzp_failure(
                        qfzp::compute(&lines, Decimal::ZERO, None).de_minimis_met,
                        &past.data.ct.qfzp_conditions,
                    )
                }
                _ => None,
            });
        }
        if result.taxable_person {
            losses = result.losses_after.clone();
            if !prior.iter().any(|p| p.start == q.start) {
                prior.push(corporate_tax::PriorPeriod { start: q.start, end: q.end, revenue: result.revenue });
            }
        }
    }

    let first = s.ct_first.is_some_and(|(a, _)| a == f.period.start);
    let (mut input, pl) = corporate_tax::period_input(
        &books,
        &profile,
        f.period.start,
        f.period.end,
        first,
        &f.data.ct,
        &f.data.adjustments,
        f.data.sbr_elected,
        losses,
        prior,
    );
    // A filed or approved return is not rewritten (it keeps its snapshot).
    let mut from_register = false;
    // A return that says the losses continue while the register shows more than 50% changed hands: the answer
    // stands (the same business may have carried on, Art. 39(1)(b)), and a data check points at the register.
    let mut register_disagrees = false;
    if f.status != "filed" && f.status != "approved" {
        if let Some(keep) = register_continuity(st, ctx, &s, &f.data.ct, &input).await? {
            input.loss_continuity = keep;
            from_register = true;
        } else if f.data.ct.loss_continuity == Some(true) {
            let unanswered = corporate_tax::PeriodInputs::default();
            register_disagrees = register_continuity(st, ctx, &s, &unanswered, &input).await? == Some(false);
        }
    }
    let mut r = corporate_tax::compute(&input);

    // Transfer pricing disclosure from the tagged counterparties (docs/CORPORATE-TAX.md).
    let parties = &profile.related_parties;
    let txns =
        transfer_pricing::collect(parties, &inp.invoices, &inp.expenses, &f.data.tp_overrides, &f.data.tp_manual);
    let tp = transfer_pricing::schedule(parties, &txns);
    let (untagged, unflagged) = transfer_pricing::flag_mismatches(parties, &inp.expenses);

    // A Qualifying Free Zone Person: 0% on Qualifying Income, 9% on the excluded revenue's share, unless this or
    // one of the four Tax Periods before failed a condition (CT Law Art. 18(2); MD 229/2025 Art. 5(2)).
    let q = (profile.qualifying_free_zone && r.taxable_person).then(|| {
        let lines = qfzp_lines(&books, postings(r.basis), &f.period, &profile, &f.data.qfzp_overrides);
        let manual = f.data.adjustments.get("qfzp_non_qualifying_income").copied();
        let mut q = qfzp::compute(&lines, r.taxable_income, manual);
        failed.push(qfzp_failure(q.de_minimis_met, &f.data.ct.qfzp_conditions));
        if let Some((i, why)) = qfzp::lost(&failed) {
            let from = earlier.get(i).map_or(f.period.start, |p| p.start);
            let mut until = ct_period(&s, from);
            for _ in 0..4 {
                until = ct_period(&s, until.end.next_day().unwrap_or(until.end));
            }
            q.lose(from, why, until.end);
        }
        (q, lines)
    });
    if let Some(tax) = q.as_ref().and_then(|(q, _)| q.tax) {
        r.tax = tax;
        r.zero_rate_band = zero();
        // Limited by this tax (Art. 47(2)), not by the tax at the normal rates it replaces.
        r.foreign_tax_credit = round2(input.foreign_tax_credit.max(Decimal::ZERO).min(tax));
        r.payable = r.tax - r.foreign_tax_credit;
    }
    let figures_on = if r.basis == corporate_tax::Basis::Cash {
        input.cash.as_ref().unwrap_or(&input.accrual)
    } else {
        &input.accrual
    };
    let ab = &figures_on.add_backs;

    let mut checks = Vec::new();
    check(&mut checks, "drafts_in_period", "warning", inp.drafts.iter().map(|s| s.id.to_string()).collect());
    let reported = inp.income.iter().filter(|i| i.treatment != "out_of_scope");
    check(&mut checks, "bank_income", "info", reported.map(|i| i.id.to_string()).collect());
    check(&mut checks, "expense_pending_approval", "warning", inp.pending.iter().map(Uuid::to_string).collect());
    if register_disagrees {
        check(&mut checks, "ct_register_ownership_changed", "warning", vec!["registers".into()]);
    }
    for w in &r.warnings {
        let severity = if ["sbr_available", "period_before_ct", "natural_person_below_threshold", "exemption_pending"]
            .contains(&w.as_str())
        {
            "info"
        } else {
            "warning"
        };
        check(&mut checks, &format!("ct_{w}"), severity, vec![w.clone()]);
    }
    let connected_paid: Decimal = tp.connected.iter().map(|c| c.value).sum();
    let connected_paid = pl.tax.connected_persons.max(connected_paid);
    if connected_paid > Decimal::ZERO && !f.data.adjustments.contains_key("connected_excess") {
        check(&mut checks, "ct_connected_persons_review", "warning", vec![connected_paid.to_string()]);
    }
    check(&mut checks, "ct_connected_untagged", "warning", untagged.iter().map(Uuid::to_string).collect());
    check(&mut checks, "ct_connected_unflagged", "warning", unflagged.iter().map(Uuid::to_string).collect());
    if tp.related_required {
        check(&mut checks, "ct_tp_disclosure_required", "info", vec![tp.related_total.to_string()]);
    }
    if tp.connected_required {
        check(&mut checks, "ct_connected_disclosure_required", "info", vec!["connected".into()]);
    }
    if let Some((q, lines)) = &q {
        let unclassified: Vec<String> = lines
            .iter()
            .filter(|l| l.class.is_none())
            .map(|l| l.id.map(|i| i.to_string()).unwrap_or_default())
            .collect();
        check(&mut checks, "ct_qfzp_unclassified", "warning", unclassified);
        if !q.de_minimis_met {
            check(&mut checks, "ct_qfzp_de_minimis_breached", "error", vec![q.de_minimis_revenue.to_string()]);
        }
        // Taxed at the normal rates: names the Tax Period that failed (this one or an earlier one).
        check(&mut checks, "ct_qfzp_status_lost", "warning", q.status_lost_from.iter().cloned().collect());
        // Asked only while the status holds: a period it is lost for is taxed at the normal rates whatever the answers.
        let unanswered = qfzp::CONDITIONS
            .iter()
            .filter(|c| q.status_lost_from.is_none() && !f.data.ct.qfzp_conditions.contains_key(**c));
        check(&mut checks, "ct_qfzp_conditions_unanswered", "warning", unanswered.map(|c| c.to_string()).collect());
    }
    if pl.tax.by_deductibility.get("pension").is_some_and(|v| *v > Decimal::ZERO) {
        check(&mut checks, "ct_pension_review", "info", vec!["pension".into()]);
    }

    let figures = json!({
        "taxable_person": r.taxable_person,
        "entity": profile.entity,
        "first_period": first,
        "basis": r.basis,
        "basis_requested": input.basis,
        "revenue": r.revenue,
        "revenue_accrual": round2(input.accrual.revenue),
        "revenue_cash": round2(input.cash.as_ref().map(|c| c.revenue).unwrap_or_default()),
        "pnl": {
            "revenue": pl.revenue, "cost_of_sales": pl.cost_of_sales, "gross_profit": pl.gross_profit,
            "operating_expenses": pl.operating_expenses, "other_income": pl.other_income,
            "profit_before_tax": pl.profit_before_tax,
        },
        "accounting_profit": r.accounting_income,
        "add_backs": {
            "client_entertainment": round2(ab.client_entertainment),
            "client_entertainment_addback": round2(ab.client_entertainment / Decimal::TWO),
            "staff_entertainment": round2(pl.tax.by_deductibility.get("staff_entertainment").copied().unwrap_or_default()),
            "fines": round2(ab.fines), "donations_non_qualifying": round2(ab.donations_non_qualifying),
            "bribes": round2(ab.bribes), "distributions": round2(ab.distributions),
            "corporate_tax": round2(ab.corporate_tax), "foreign_tax": round2(ab.foreign_tax),
            "owner_drawings": round2(ab.owner_drawings), "private_use": round2(ab.private_use),
            "connected_excess": round2(ab.connected_excess), "pension_excess": round2(ab.pension_excess),
            "interest_specific": round2(ab.interest_specific), "other": round2(ab.other), "total": r.add_backs,
        },
        // Return section 9.2: interest expenditure and income (9.2.1), net of the Art. 31 add-back (Art. 30(5)).
        "interest": {
            "expense": round2(figures_on.interest_expense), "income": round2(figures_on.interest_income),
            "net": round2(figures_on.net_interest), "excluded": input.interest_excluded,
        },
        "connected_persons_paid": round2(connected_paid),
        "transfer_pricing": tp,
        "qfzp": q.as_ref().map(|(q, _)| q),
        "exempt_income": r.exempt_income,
        "other_deductions": r.other_deductions,
        "income_before_losses": r.income_before_losses,
        "sbr_eligible": r.sbr_eligible,
        "sbr_elected": r.sbr_applied,
        "sbr_blockers": r.sbr_blockers,
        "tax_without_sbr": r.tax_without_sbr,
        "losses": {
            "available": r.losses_available, "used": r.losses_used, "created": r.loss_created,
            "forfeited": r.losses_forfeited,
            "carried_forward": round2(r.losses_after.iter().map(|l| l.amount).sum()),
        },
        "taxable_income": r.taxable_income,
        "zero_rate_band": r.zero_rate_band,
        "tax_due": r.tax,
        "foreign_tax_credit": r.foreign_tax_credit,
        "payable": r.payable,
        "warnings": r.warnings,
        "inputs": f.data.ct,
        // What Art. 39 continuity was taken as, and whether the shareholder register said so (no answer stored).
        "loss_continuity": { "holds": input.loss_continuity, "register": from_register },
        // The full result, so later periods can carry losses forward from what was filed.
        "ct_result": r,
    });
    Ok((figures, checks))
}

// ---------------------------------------------------------------------------
// Stored workflow state
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Confirmation {
    item: String,
    user_id: Uuid,
    name: String,
    at: String,
    note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Approved {
    by: String,
    at: String,
    figures: Value,
    /// The integrator's idempotency key for this approval; absent on approvals stored before it existed,
    /// which keep the former `<company>:<kind>:<start>` key so a retry is still recognised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submission: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct FilingRecord {
    reference: Option<String>,
    filed_at: Option<String>,
    paid_at: Option<String>,
    via: String,
    message: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct FilingData {
    adjustments: BTreeMap<String, Decimal>,
    notes: Option<String>,
    sbr_elected: bool,
    ct: corporate_tax::PeriodInputs,
    refund_requested: bool,
    checklist: Vec<Confirmation>,
    ai_review: Option<Value>,
    approved: Option<Approved>,
    filing: Option<FilingRecord>,
    /// CT: a Qualifying Free Zone Person's class for a whole document (`qfzp::CLASSES`).
    qfzp_overrides: BTreeMap<Uuid, String>,
    /// CT: the transfer pricing type of a whole document (`transfer_pricing::TYPES`).
    tp_overrides: BTreeMap<Uuid, String>,
    /// CT: related-party transactions that have no document (loans, interest, benefits).
    tp_manual: Vec<transfer_pricing::Manual>,
    /// VAT: errors of earlier returns corrected in this one.
    corrections: Vec<Correction>,
    /// VAT: boxes 2 and 6 as EmaraTax prefills them (`Prefilled`).
    prefilled: BTreeMap<String, Prefilled>,
    /// VAT: box 7 (`ImportAdjustment`); returns stored before it keep their VAT in `adjustments["7"]`.
    box7: Option<ImportAdjustment>,
}

struct Ctx {
    kind: String,
    period: Period,
    status: String,
    data: FilingData,
    /// `updated_at` of the row as loaded (`None`: no row yet); `save` writes only over that version.
    read_at: Option<OffsetDateTime>,
}

fn filing_aad(company: Uuid, kind: &str, start: Date) -> String {
    format!("filings:{company}:{kind}:{start}")
}

pub fn aad_for(company: Uuid, kind: &str, start: Date) -> String {
    filing_aad(company, kind, start)
}

/// `(start, end, paid on)` of the filed returns of `kind` with a payment date (the Excise FAF's TaxPaymentDate).
pub(crate) async fn paid_periods(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<(Date, Date, Date)>> {
    let rows = sqlx::query(
        "SELECT period_start, period_end, data FROM filings WHERE company_id = $1 AND kind = $2 AND status = 'filed'",
    )
    .bind(ctx.id)
    .bind(kind)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let start: Date = r.get("period_start");
        let aad = filing_aad(ctx.id, kind, start);
        let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &r.get::<Vec<u8>, _>("data"))
            .map_err(|_| AppError::internal(format!("cannot decrypt {aad} (wrong key or tampered data)")))?;
        let data: FilingData =
            serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?;
        if let Some(paid) = data.filing.and_then(|f| f.paid_at).as_deref().and_then(v::parse_date) {
            out.push((start, r.get("period_end"), paid));
        }
    }
    Ok(out)
}

async fn require_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    settings(&st.db, ctx.id)
        .await?
        .ok_or_else(|| AppError::conflict("tax_settings_missing", "Set up the tax calendar first"))
}

/// Resolves `kind` and `start` from the URL into a real period of this company. Excise periods are
/// calendar months of an excise-registered company and need no tax calendar.
async fn resolve(st: &AppState, ctx: &CompanyCtx, kind: &str, start: &str) -> AppResult<Period> {
    let date = v::parse_date(start).ok_or_else(AppError::not_found)?;
    let p = match kind {
        "vat" | "ct" => period_of(kind, &require_settings(st, ctx).await?, date),
        "excise" if excise::load_profile(st, ctx).await?.registered => {
            excise::period(date, &holidays(&st.db, ctx.id).await?)
        }
        "excise" => return Err(AppError::conflict("excise_not_registered", "Set up the excise registration first")),
        _ => return Err(AppError::not_found()),
    };
    if p.start != date {
        return Err(AppError::not_found());
    }
    Ok(p)
}

async fn load(st: &AppState, ctx: &CompanyCtx, kind: &str, p: Period) -> AppResult<Ctx> {
    let row = sqlx::query(
        "SELECT status, data, updated_at, due_date FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(p.start)
    .fetch_optional(&st.db)
    .await?;
    let mut p = p;
    let (status, data, read_at) = match row {
        Some(r) => {
            p.due = filed_due(Some((r.get::<String, _>("status").as_str(), r.get("due_date"))), p.due);
            let enc: Vec<u8> = r.get("data");
            let aad = filing_aad(ctx.id, kind, p.start);
            let plain = crate::crypto::decrypt(&ctx.dek, aad.as_bytes(), &enc)
                .map_err(|_| AppError::internal(format!("cannot decrypt {aad} (wrong key or tampered data)")))?;
            (
                r.get("status"),
                serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("filing data: {e}")))?,
                Some(r.get("updated_at")),
            )
        }
        None => ("open".to_string(), FilingData::default(), None),
    };
    Ok(Ctx { kind: kind.into(), period: p, status, data, read_at })
}

/// Writes `f` only over the version `load` read: a request that raced another change (marking the
/// return filed during a reopen or an AI review) gets `409 filing_changed` instead of undoing it.
async fn save(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<()> {
    let mut tx = begin_for(st, ctx, f).await?;
    save_in(&mut tx, ctx, f).await?;
    tx.commit().await?;
    Ok(())
}

/// `save` with its audit entry in the same transaction (approving, submitting, filing: `crate::audit_tx`).
async fn save_audited(st: &AppState, ctx: &CompanyCtx, f: &Ctx, action: &str, details: Value) -> AppResult<()> {
    let mut tx = begin_for(st, ctx, f).await?;
    save_in(&mut tx, ctx, f).await?;
    ctx.audit_tx(&mut tx, action, details).await?;
    tx.commit().await?;
    Ok(())
}

/// The transaction that saves `f`. A filed VAT or Excise return closes its period (`filed_vat_periods`,
/// `excise::filed_periods`): filing it holds the company row `FOR UPDATE` and counts the filing, so a write that
/// checked the period lock before waits for it and is then refused (`CompanyCtx::begin`, `409 period_locked`).
async fn begin_for(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<sqlx::Transaction<'static, sqlx::Postgres>> {
    if f.status != "filed" || f.kind == "ct" {
        return ctx.begin(&st.db).await;
    }
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1 WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
    Ok(tx)
}

async fn save_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, f: &Ctx) -> AppResult<()> {
    let json = zeroize::Zeroizing::new(serde_json::to_vec(&f.data).expect("filing serialises"));
    let enc = crate::crypto::encrypt(&ctx.dek, filing_aad(ctx.id, &f.kind, f.period.start).as_bytes(), &json);
    let sql = if f.read_at.is_some() {
        "UPDATE filings SET period_end = $4, due_date = $5, status = $6, data = $7, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE company_id = $1 AND kind = $2 AND period_start = $3 AND updated_at = $8"
    } else {
        "INSERT INTO filings (company_id, kind, period_start, period_end, due_date, status, data) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (company_id, kind, period_start) DO NOTHING"
    };
    let mut q = sqlx::query(sql)
        .bind(ctx.id)
        .bind(&f.kind)
        .bind(f.period.start)
        .bind(f.period.end)
        .bind(f.period.due)
        .bind(&f.status)
        .bind(enc);
    if let Some(read_at) = f.read_at {
        q = q.bind(read_at);
    }
    if q.execute(tx).await?.rows_affected() == 0 {
        return Err(AppError::conflict("filing_changed", "This return was changed meanwhile; reload it"));
    }
    Ok(())
}

async fn figures(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<(Value, Vec<Check>, Inputs)> {
    // Boxed: the assistant and MCP reach this deep inside their own futures.
    let inp = if f.kind == "vat" {
        let mut inp = Box::pin(vat_inputs(st, ctx, &f.period)).await?;
        inp.corrections = f.data.corrections.clone();
        inp.prefilled = f.data.prefilled.clone();
        inp.box7 = f.data.box7.clone();
        inp
    } else {
        inputs(st, ctx, &f.period).await?
    };
    let (fig, checks) = match f.kind.as_str() {
        "vat" => vat_figures(&ctx.profile(&st.db).await?, &inp, &f.data.adjustments, f.data.refund_requested),
        "excise" => excise::figures(st, ctx, &f.period, &f.data.adjustments).await?,
        _ => ct_figures(st, ctx, f, &inp).await?,
    };
    Ok((fig, checks, inp))
}

fn ledger_basis(b: corporate_tax::Basis) -> ledger::Basis {
    if b == corporate_tax::Basis::Cash { ledger::Basis::Cash } else { ledger::Basis::Accrual }
}

/// The period's revenue, classified for a Qualifying Free Zone Person, from the postings of the basis the return uses.
fn qfzp_lines(
    books: &ledger::Books,
    postings: &[ledger::Posting],
    p: &Period,
    profile: &corporate_tax::Profile,
    overrides: &BTreeMap<Uuid, String>,
) -> Vec<qfzp::Line> {
    let income = |code: &str| books.account(code).kind == ledger::AccountType::Income;
    qfzp::classify(postings, books.invoices(), income, p.start, p.end, &profile.qfzp_rules, overrides)
}

/// Why a Qualifying Free Zone Person's Tax Period failed (CT Law Art. 18(1); MD 229/2025 Art. 5(1)), if it did: the
/// de minimis, or a condition its return answered "not met" (an unanswered one counts as met).
fn qfzp_failure(de_minimis_met: bool, conditions: &BTreeMap<String, bool>) -> Option<&'static str> {
    if !de_minimis_met {
        return Some("de_minimis");
    }
    qfzp::CONDITIONS.into_iter().find(|c| conditions.get(*c) == Some(&false))
}

/// A Corporate Tax return's own choices (manual adjustments and period inputs) for the period that
/// contains `day`, for a Tax Group computing its members.
pub(crate) async fn ct_choices(
    st: &AppState,
    ctx: &CompanyCtx,
    day: Date,
) -> AppResult<(BTreeMap<String, Decimal>, corporate_tax::PeriodInputs)> {
    let s = require_settings(st, ctx).await?;
    let f = load(st, ctx, "ct", ct_period(&s, day)).await?;
    Ok((f.data.adjustments, f.data.ct))
}

fn checklist_items(kind: &str) -> &'static [&'static str] {
    match kind {
        "vat" => &VAT_CHECKLIST,
        "excise" => &excise::CHECKLIST,
        _ => &CT_CHECKLIST,
    }
}

/// VAT checks that block approval until the adviser's decision is confirmed with a reason (the checklist item beside
/// each): the cash supplies of 12 months above AED 1,000,000, where the decision says neither how the months are counted
/// nor which supplies lose recovery (MD 256/2026 Art. 3(2); docs/TAX-FILING.md "Cash payments").
const REVIEWED_CHECKS: [(&str, &str); 1] = [("input_tax_cash_over_aggregate", "cash_aggregate_reviewed")];

/// The checklist items `checks` add to a return of `kind` (`REVIEWED_CHECKS`).
fn review_items(kind: &str, checks: &[Check]) -> Vec<&'static str> {
    let raised = |code: &str| kind == "vat" && checks.iter().any(|c| c.code == code);
    REVIEWED_CHECKS.iter().filter(|(code, _)| raised(code)).map(|(_, item)| *item).collect()
}

/// Approved figures as this version writes them, to compare with live ones: CT snapshots approved before
/// 2026-12 hold loss dates as `[year, day of year]`. The stored snapshot itself is never rewritten.
fn current_form(figures: &Value) -> Value {
    let mut out = figures.clone();
    if let Some(r) = figures.get("ct_result").and_then(|r| corporate_tax::Result::deserialize(r).ok()) {
        out["ct_result"] = json!(r);
    }
    out
}

async fn render(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let (live, checks, inp) = figures(st, ctx, f).await?;
    let frozen = ["approved", "submitted", "filed"].contains(&f.status.as_str());
    let shown = match (&f.data.approved, frozen) {
        (Some(a), true) => a.figures.clone(),
        _ => live.clone(),
    };
    let vat_accounts = match f.kind.as_str() {
        // Read from the whole books: a record that cannot be read leaves the return itself shown, without it.
        "vat" => vat_accounts_of(st, ctx, f, &shown, &inp).await.unwrap_or_else(|e| {
            tracing::warn!("VAT accounts of {} not reconciled: {e:?}", f.period.start);
            Value::Null
        }),
        _ => Value::Null,
    };
    // Live and outside the figures: recording a check after approval is no change to the approved return.
    let unverified: Decimal = inp.unverified.iter().map(|(_, vat)| *vat).sum();
    let reviews = review_items(&f.kind, &checks);
    let checklist: Vec<Value> = checklist_items(&f.kind)
        .iter()
        .chain(&reviews)
        .map(|item| {
            let mut out = match f.data.checklist.iter().find(|c| c.item == *item) {
                Some(c) => json!({ "item": item, "confirmed_by": c.name, "confirmed_at": c.at, "note": c.note }),
                None => json!({ "item": item }),
            };
            if reviews.contains(item) {
                out["reason"] = json!(true); // confirmed with the reason as its note
            }
            out
        })
        .collect();
    Ok(json!({
        "kind": f.kind, "period_start": f.period.start.to_string(), "period_end": f.period.end.to_string(),
        "due_date": f.period.due.to_string(), "status": f.status,
        "checklist": checklist, "checks": checks,
        "adjustments": f.data.adjustments, "corrections": f.data.corrections, "notes": f.data.notes,
        "prefilled": f.data.prefilled, "box7": f.data.box7,
        "ai_review": f.data.ai_review,
        "approved": f.data.approved.as_ref().map(|a| json!({ "by": a.by, "at": a.at })),
        "changed_since_approval": frozen && f.data.approved.as_ref().is_some_and(|a| current_form(&a.figures) != live),
        "unverified_input_tax": (!inp.unverified.is_empty()).then_some(unverified),
        "filing": f.data.filing,
        "vat_accounts": vat_accounts,
        (f.kind.as_str()): shown,
    }))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/tax-settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/tax-settings/holidays", get(list_holidays))
        .route(
            "/api/companies/{cid}/tax-settings/holidays/{day}",
            axum::routing::put(put_holiday).delete(delete_holiday),
        )
        .route("/api/companies/{cid}/filing-provider", get(get_provider).put(put_provider))
        .route("/api/companies/{cid}/ai", get(ai::get_settings).put(ai::put_settings))
        .route("/api/companies/{cid}/filings", get(overview))
        .route("/api/companies/{cid}/filings/{kind}/{start}", get(read).put(update))
        .route("/api/companies/{cid}/filings/{kind}/{start}/request-review", post(request_review))
        .route("/api/companies/{cid}/filings/{kind}/{start}/confirm", post(confirm))
        .route("/api/companies/{cid}/filings/{kind}/{start}/ai-review", post(ai_review))
        .route("/api/companies/{cid}/filings/{kind}/{start}/approve", post(approve))
        .route("/api/companies/{cid}/filings/{kind}/{start}/reopen", post(reopen))
        .route("/api/companies/{cid}/filings/{kind}/{start}/submit", post(submit))
        .route("/api/companies/{cid}/filings/{kind}/{start}/mark-filed", post(mark_filed))
        .route("/api/companies/{cid}/filings/{kind}/{start}/export", get(export))
        .route(
            "/api/companies/{cid}/filings/ct/{start}/classification",
            get(get_classification).put(put_classification),
        )
        .route("/api/companies/{cid}/filings/ct/{start}/transfer-pricing", get(export_tp))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(settings_json(settings(&st.db, ctx.id).await?)))
}

fn settings_json(s: Option<Settings>) -> Value {
    match s {
        Some(s) => json!({
            "configured": true, "vat_period_months": s.vat_months, "vat_first_period_start": s.vat_anchor.to_string(),
            "ct_year_end_month": s.ct_year_end_month, "reminders": s.reminders,
            "ct_first_period_start": s.ct_first.map(|f| f.0.to_string()),
            "ct_first_period_end": s.ct_first.map(|f| f.1.to_string()),
            "tourist_refund_scheme": s.tourist_refunds, "rc_declarations": s.rc_declarations,
        }),
        None => {
            json!({ "configured": false, "vat_period_months": 3, "vat_first_period_start": null, "ct_year_end_month": 12, "reminders": true,
                    "tourist_refund_scheme": false, "rc_declarations": "refuse" })
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    vat_period_months: i32,
    vat_first_period_start: String,
    ct_year_end_month: i32,
    reminders: Option<bool>,
    ct_first_period_start: Option<String>,
    ct_first_period_end: Option<String>,
    /// Left out: unchanged.
    tourist_refund_scheme: Option<bool>,
    /// `refuse` or `warn` (`rc_policy`); left out: unchanged.
    rc_declarations: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if ![1, 3].contains(&req.vat_period_months) {
        e.add("vat_period_months", "invalid");
    }
    let anchor = v::parse_date(&req.vat_first_period_start);
    match anchor {
        None => e.add("vat_first_period_start", "invalid_date"),
        Some(d) if d.day() != 1 => e.add("vat_first_period_start", "invalid"), // periods start on the 1st
        _ => {}
    }
    if !(1..=12).contains(&req.ct_year_end_month) {
        e.add("ct_year_end_month", "out_of_range");
    }
    if req.rc_declarations.as_deref().is_some_and(|p| p != "refuse" && p != "warn") {
        e.add("rc_declarations", "invalid");
    }
    // First Tax Period: 6 to 18 months, ending on the last day of the financial year-end month (CTP003).
    let date_of = |field: &str, raw: &Option<String>, e: &mut Errors| match raw
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
    {
        None => None,
        Some(x) => {
            let d = v::parse_date(x);
            if d.is_none() {
                e.add(field, "invalid_date");
            }
            d
        }
    };
    let first_start = date_of("ct_first_period_start", &req.ct_first_period_start, &mut e);
    let first_end = date_of("ct_first_period_end", &req.ct_first_period_end, &mut e);
    let first = match (first_start, first_end) {
        (Some(a), Some(b)) => {
            let months = (b.year() - a.year()) * 12 + (b.month() as i32 - a.month() as i32) + 1;
            if b.month() as i32 != req.ct_year_end_month || b.next_day().is_none_or(|n| n.day() != 1) {
                e.add("ct_first_period_end", "not_year_end");
            } else if !(6..=18).contains(&months) {
                e.add("ct_first_period_end", "first_period_length");
            }
            Some((a, b))
        }
        (None, None) => None,
        (None, Some(_)) => {
            e.add("ct_first_period_start", "required");
            None
        }
        (Some(_), None) => {
            e.add("ct_first_period_end", "required");
            None
        }
    };
    e.finish()?;
    let old = settings(&st.db, ctx.id).await?;
    let tourist_refunds = req.tourist_refund_scheme.unwrap_or_else(|| old.as_ref().is_some_and(|s| s.tourist_refunds));
    let rc_declarations = match (req.rc_declarations, &old) {
        (Some(p), _) => p,
        (None, Some(o)) => o.rc_declarations.clone(),
        (None, None) => rc_policy(&st.db, ctx.id).await?,
    };
    let new = Settings {
        vat_months: req.vat_period_months,
        vat_anchor: anchor.expect("validated"),
        ct_year_end_month: req.ct_year_end_month,
        reminders: req.reminders.unwrap_or(true),
        ct_first: first,
        tourist_refunds,
        rc_declarations: rc_declarations.clone(),
        holidays: Holidays::default(),
    };
    let before = old.map(|s| settings_json(Some(s)));
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::record(&mut tx, &ctx, "tax_settings", ctx.id, before.as_ref(), &settings_json(Some(new))).await?;
    sqlx::query(
        "UPDATE companies SET vat_period_months = $2, vat_first_period_start = $3, ct_year_end_month = $4, reminders = $5, \
         ct_first_period_start = $6, ct_first_period_end = $7, tourist_refund_scheme = $8, rc_declarations = $9 \
         WHERE id = $1",
    )
    .bind(ctx.id)
    .bind(req.vat_period_months)
    .bind(anchor)
    .bind(req.ct_year_end_month)
    .bind(req.reminders.unwrap_or(true))
    .bind(first.map(|f| f.0))
    .bind(first.map(|f| f.1))
    .bind(tourist_refunds)
    .bind(&rc_declarations)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "tax.settings_updated", json!({})).await;
    get_settings(State(st), ctx).await
}

#[derive(Deserialize)]
struct YearQuery {
    year: Option<i32>,
}

/// The official holidays of a year as this company's deadlines see them: the server's list with the company's own
/// corrections (`own`); a holiday the company says is not one stays listed with `holiday: false`.
async fn list_holidays(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<YearQuery>,
) -> AppResult<Json<Value>> {
    let year = q.year.unwrap_or_else(|| today().year());
    if !(2000..=2100).contains(&year) {
        return Err(AppError::field("year", "out_of_range"));
    }
    let rows = sqlx::query(
        "SELECT coalesce(c.day, p.day) AS day, coalesce(c.name, p.name) AS name, coalesce(c.holiday, true) AS holiday, \
                c.day IS NOT NULL AS own, coalesce(p.confirmed, true) OR c.day IS NOT NULL AS confirmed, \
                coalesce(p.source, 'company') AS source \
         FROM public_holidays p FULL JOIN (SELECT * FROM company_holidays WHERE company_id = $1) c ON c.day = p.day \
         WHERE extract(year FROM coalesce(c.day, p.day)) = $2 ORDER BY 1",
    )
    .bind(ctx.id)
    .bind(year as f64)
    .fetch_all(&st.db)
    .await?;
    let holidays: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({ "day": r.get::<Date, _>("day").to_string(), "name": r.get::<String, _>("name"),
                    "holiday": r.get::<bool, _>("holiday"), "own": r.get::<bool, _>("own"),
                    "confirmed": r.get::<bool, _>("confirmed"), "source": r.get::<String, _>("source") })
        })
        .collect();
    Ok(Json(json!({ "year": year, "holidays": holidays })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HolidayIn {
    name: String,
    /// `false`: the server lists the day, but it is not an official holiday (an expected date that moved).
    holiday: Option<bool>,
}

fn holiday_day(day: &str) -> AppResult<Date> {
    v::parse_date(day)
        .filter(|d| (2000..=2100).contains(&d.year()))
        .ok_or_else(|| AppError::field("day", "invalid_date"))
}

/// An owner's or admin's correction of the holiday list, for this company's deadlines only: the server's list is
/// shared by every company on it and kept by the operator. Filed returns keep their due dates.
async fn put_holiday(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, day)): Path<(Uuid, String)>,
    Input(req): Input<HolidayIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = holiday_day(&day)?;
    let holiday = req.holiday.unwrap_or(true);
    let mut e = Errors::default();
    e.text("name", req.name.trim(), if holiday { 1 } else { 0 }, 100);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // A bound on what every due date of the company reads, not an exact quota.
    let others: i64 = sqlx::query_scalar("SELECT count(*) FROM company_holidays WHERE company_id = $1 AND day <> $2")
        .bind(ctx.id)
        .bind(day)
        .fetch_one(&mut *tx)
        .await?;
    if others >= 200 {
        return Err(AppError::field("day", "too_many"));
    }
    sqlx::query(
        "INSERT INTO company_holidays (company_id, day, name, holiday) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id, day) DO UPDATE SET name = EXCLUDED.name, holiday = EXCLUDED.holiday",
    )
    .bind(ctx.id)
    .bind(day)
    .bind(req.name.trim())
    .bind(holiday)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "tax.holiday_updated", json!({ "day": day.to_string(), "holiday": holiday })).await;
    list_holidays(State(st), ctx, Query(YearQuery { year: Some(day.year()) })).await
}

/// Takes the company's correction of `day` back: the server's list applies again.
async fn delete_holiday(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, day)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = holiday_day(&day)?;
    let mut tx = ctx.begin(&st.db).await?;
    let gone = sqlx::query("DELETE FROM company_holidays WHERE company_id = $1 AND day = $2")
        .bind(ctx.id)
        .bind(day)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    if gone == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "tax.holiday_removed", json!({ "day": day.to_string() })).await;
    list_holidays(State(st), ctx, Query(YearQuery { year: Some(day.year()) })).await
}

async fn load_provider(st: &AppState, ctx: &CompanyCtx) -> AppResult<crate::company::AspSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT filing_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    Ok(enc
        .map(|d| open_doc(&ctx.dek, "companies-filing", ctx.id, &d))
        .transpose()?
        .unwrap_or(crate::company::AspSettings { provider: "manual".into(), ..Default::default() }))
}

fn provider_out(s: &crate::company::AspSettings) -> Value {
    json!({ "provider": s.provider, "endpoint_url": s.endpoint_url, "has_api_key": s.api_key.is_some() })
}

async fn get_provider(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(provider_out(&load_provider(&st, &ctx).await?)))
}

async fn put_provider(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<crate::company::AspSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut current = load_provider(&st, &ctx).await?;
    let mut e = Errors::default();
    // A filing plugin (docs/PLUGINS.md) is named by its install id.
    let plugin = req.provider.strip_prefix("plugin:");
    if let Some(install) = plugin {
        if crate::plugins::filing_provider(&st, &ctx, install).await.is_err() {
            e.add("provider", "invalid");
        }
    } else if !["manual", "http"].contains(&req.provider.as_str()) {
        e.add("provider", "invalid");
    }
    if req.provider == "http" {
        match &req.endpoint_url {
            None => e.add("endpoint_url", "required"),
            Some(u) if !(v::is_https_url(u) || (st.cfg.allow_insecure_asp && u.starts_with("http://"))) => {
                e.add("endpoint_url", "invalid_url")
            }
            Some(u) if !st.cfg.url_allowed(u) => e.add("endpoint_url", "residency_blocked"),
            _ => {}
        }
    }
    e.opt_text("api_key", &req.api_key, 4096);
    e.finish()?;
    current.provider = req.provider;
    current.endpoint_url = req.endpoint_url;
    if req.api_key.is_some() {
        current.api_key = req.api_key;
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET filing_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-filing", ctx.id, &current))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "tax.filing_provider_updated", json!({ "provider": current.provider })).await;
    Ok(Json(provider_out(&current)))
}

/// A filed return keeps the due date it had when it was filed; holidays added since move only open deadlines.
fn filed_due(stored: Option<(&str, Date)>, due: Date) -> Date {
    stored.filter(|(status, _)| *status == "filed").map_or(due, |(_, stored)| stored)
}

fn summary(kind: &str, p: &Period, status: &str, today: Date) -> Value {
    let state = if status == "filed" {
        "done"
    } else if today < p.start {
        "upcoming"
    } else if today <= p.end {
        "current"
    } else if today <= p.due {
        "due"
    } else {
        "overdue"
    };
    json!({
        "kind": kind, "period_start": p.start.to_string(), "period_end": p.end.to_string(), "due_date": p.due.to_string(),
        "status": status, "days_left": (p.due - today).whole_days(), "state": state,
    })
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(overview_data(&st, &ctx).await?))
}

/// The day e-invoicing applies to this company (docs/E-INVOICING.md "Your phase and go-live"): its e-invoicing
/// profile's voluntary start, else the day its phase becomes mandatory (MD 244/2025 Art. 5 as amended by MD 66/2026:
/// Revenue of AED 50M or more in the most recent Accounting Period 1 Jan 2027, less 1 Jul 2027, a Government Entity
/// 1 Oct 2027). `Date::MAX` for a company not subject to it (only consumers as customers, Art. 5(2)).
pub async fn einvoicing_golive(st: &AppState, ctx: &CompanyCtx) -> AppResult<Date> {
    Ok(crate::mandate::scope(st, ctx).await?.1.live_from.unwrap_or(Date::MAX))
}

/// VAT/CT periods with deadlines and notices (used by the API and the AI agent).
pub async fn overview_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let today = today();
    let mut notices = Vec::new();
    let date = |y, m, d| Date::from_calendar_date(y, m, d).expect("valid");
    // Federal Decree-Law 16/2025: refunds of credits older than 5 years must be requested by this date.
    if today <= date(2026, Month::December, 31) {
        notices.push(json!({ "code": "vat_credit_refund_deadline", "date": "2026-12-31" }));
    }
    // E-invoicing: the provider and go-live dates of the company's phase, and changes of registered data to report.
    notices.extend(crate::mandate::notices(st, ctx, today).await?);
    // Exports at day 60 and day 80 of their 90 without complete evidence (Executive Regulation Art. 30(1)); a member who
    // does not reach sales records is not told about them.
    if ctx.reaches(crate::access::Area::Sales, false) {
        let all = invoices::load_all(st, ctx).await?;
        if let Some((n, by, late)) = crate::vat_records::exports_due(&all, today) {
            notices.push(json!({ "code": "export_evidence_due", "date": by.to_string(), "n": n,
                                 "tone": if late { "danger" } else { "warn" }, "key": format!("export_evidence:{n}:{late}"),
                                 "href": format!("/c/{}/reports/vat-registers?kind=exports", ctx.id) }));
        }
    }

    let excise_list = excise_periods(st, ctx, today).await?;
    let Some(s) = settings(&st.db, ctx.id).await? else {
        return Ok(json!({ "configured": false, "vat": [], "ct": [], "excise": excise_list, "notices": notices }));
    };
    let statuses: BTreeMap<(String, Date), (String, Date)> =
        sqlx::query("SELECT kind, period_start, status, due_date FROM filings WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .iter()
            .map(|r| ((r.get("kind"), r.get("period_start")), (r.get("status"), r.get("due_date"))))
            .collect();
    // Periods that were already due before the company started using the app were filed elsewhere:
    // hide them unless someone started working on them here.
    let started: OffsetDateTime =
        sqlx::query_scalar("SELECT created_at FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let list = |kind: &str, count: usize| {
        let mut out = Vec::new();
        let mut cursor = today;
        for _ in 0..count {
            let mut p = period_of(kind, &s, cursor);
            cursor = p.start - Duration::days(1);
            let stored = statuses.get(&(kind.to_string(), p.start));
            if stored.is_none() && p.due < started.date() {
                continue;
            }
            p.due = filed_due(stored.map(|(status, due)| (status.as_str(), *due)), p.due);
            out.push(summary(kind, &p, stored.map_or("open", |(status, _)| status.as_str()), today));
        }
        out
    };
    Ok(
        json!({ "configured": true, "vat": list("vat", 5), "ct": list("ct", 2), "excise": excise_list, "notices": notices }),
    )
}

/// The last excise months (the current one first) of a registered company, from its registration on.
async fn excise_periods(st: &AppState, ctx: &CompanyCtx, today: Date) -> AppResult<Vec<Value>> {
    let profile = excise::load_profile(st, ctx).await?;
    let Some(from) = profile.registered_from.as_deref().and_then(v::parse_date).filter(|_| profile.registered) else {
        return Ok(Vec::new());
    };
    let statuses: BTreeMap<Date, (String, Date)> =
        sqlx::query("SELECT period_start, status, due_date FROM filings WHERE company_id = $1 AND kind = 'excise'")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .iter()
            .map(|r| (r.get("period_start"), (r.get("status"), r.get("due_date"))))
            .collect();
    let (mut out, h) = (Vec::new(), holidays(&st.db, ctx.id).await?);
    let mut cursor = today;
    for _ in 0..4 {
        let mut p = excise::period(cursor, &h);
        if p.end < from {
            break;
        }
        let stored = statuses.get(&p.start);
        p.due = filed_due(stored.map(|(status, due)| (status.as_str(), *due)), p.due);
        out.push(summary("excise", &p, stored.map_or("open", |(status, _)| status.as_str()), today));
        cursor = p.start - Duration::days(1);
    }
    Ok(out)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    plugin_status(&st, &ctx, &mut f).await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

/// A return submitted through a filing plugin: asks it (`filing_status`) whether the FTA has decided.
/// Best effort: the return stays submitted when the plugin cannot say.
async fn plugin_status(st: &AppState, ctx: &CompanyCtx, f: &mut Ctx) {
    let Some(rec) = f.data.filing.clone().filter(|_| f.status == "submitted") else { return };
    let (Some(install), Some(id)) = (rec.via.strip_prefix("plugin:"), rec.reference.as_deref()) else { return };
    let v = match crate::plugins::filing_status(st, ctx, install, id).await {
        Ok(v) => v,
        Err(e) => return tracing::warn!("filing status from plugin {install} failed: {e:?}"),
    };
    let message = v["message"].as_str().map(str::to_string).or(rec.message.clone());
    match v["status"].as_str() {
        Some("filed") => {
            f.status = "filed".into();
            f.data.filing = Some(FilingRecord {
                reference: v["reference"].as_str().map(str::to_string).or(rec.reference.clone()),
                filed_at: Some(today().to_string()),
                message,
                ..rec
            });
        }
        Some("rejected") => {
            f.status = "approved".into();
            f.data.filing = Some(FilingRecord { message, ..rec });
        }
        _ => return,
    }
    let details = json!({ "kind": f.kind, "period_start": f.period.start, "outcome": f.status });
    if let Err(e) = save_audited(st, ctx, f, "filing.submitted", details).await {
        tracing::warn!("filing status not saved: {e:?}");
    }
}

/// One filing as the API renders it; `start = None` means the last VAT period that has ended.
pub async fn filing_data(st: &AppState, ctx: &CompanyCtx, kind: &str, start: Option<&str>) -> AppResult<Value> {
    let start = match start {
        Some(s) => s.to_string(),
        None => {
            let s = require_settings(st, ctx).await?;
            period_of(kind, &s, period_of(kind, &s, today()).start - Duration::days(1)).start.to_string()
        }
    };
    let p = resolve(st, ctx, kind, &start).await?;
    let f = load(st, ctx, kind, p).await?;
    render(st, ctx, &f).await
}

fn not_filed(f: &Ctx) -> AppResult<()> {
    if f.status == "filed" { Err(AppError::conflict("conflict", "The return is already filed")) } else { Ok(()) }
}

fn editable(f: &Ctx) -> AppResult<()> {
    if f.status == "open" || f.status == "in_review" {
        Ok(())
    } else {
        Err(AppError::conflict("conflict", "Reopen the filing to change it"))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateIn {
    adjustments: BTreeMap<String, Decimal>,
    /// VAT: the corrections of earlier returns (left out: unchanged).
    corrections: Option<Vec<Correction>>,
    /// VAT: boxes 2 and 6 as EmaraTax prefills them, all of them (left out: unchanged).
    prefilled: Option<BTreeMap<String, Prefilled>>,
    /// VAT: box 7 (left out: unchanged).
    box7: Option<ImportAdjustment>,
    notes: Option<String>,
    sbr_elected: Option<bool>,
    refund_requested: Option<bool>,
    ct: Option<corporate_tax::PeriodInputs>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<UpdateIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    let mut e = Errors::default();
    let max = Decimal::from(1_000_000_000_000i64);
    for (k, val) in &req.adjustments {
        let field = format!("adjustments.{k}");
        if kind == "excise" {
            if !excise::ADJUSTABLE.contains(&k.as_str()) {
                e.add(field, "invalid");
            } else {
                // Box 7 can also be corrected down (a deduction above the tax paid); its total is checked below.
                e.decimal(&field, *val, if k == "7" { -max } else { Decimal::ZERO }, max, 2);
            }
        } else if kind == "vat" {
            if !VAT_ADJUSTABLE.contains(&k.as_str()) {
                e.add(field, "invalid");
            } else if EMIRATE_BOXES.iter().any(|(b, _)| b == k) && *val > Decimal::ZERO {
                e.add(field, "out_of_range"); // output adjustments only reduce tax (bad debt relief etc.)
            } else {
                e.decimal(&field, *val, -max, max, 2);
            }
        } else if !corporate_tax::ADJUSTMENTS.contains(&k.as_str()) {
            e.add(field, "invalid");
        } else {
            e.decimal(&field, *val, Decimal::ZERO, max, 2);
        }
    }
    let corrections = req.corrections.unwrap_or_else(|| f.data.corrections.clone());
    if kind != "vat" && !corrections.is_empty() {
        e.add("corrections", "invalid");
    }
    if corrections.len() > 50 {
        e.add("corrections", "too_long");
    }
    for (i, c) in corrections.iter().enumerate() {
        let field = |name: &str| format!("corrections.{i}.{name}");
        match v::parse_date(&c.period) {
            None => e.add(field("period"), "invalid_date"),
            Some(d) if d >= f.period.start => e.add(field("period"), "out_of_range"), // an earlier return only
            Some(_) => {}
        }
        if !CORRECTION_BOXES.contains(&c.box_id.as_str()) {
            e.add(field("box"), "invalid");
        }
        e.decimal(&field("amount"), c.amount, -max, max, 2);
        e.decimal(&field("vat"), c.vat, -max, max, 2);
        if (c.box_id == "4" || c.box_id == "5") && !c.vat.is_zero() {
            e.add(field("vat"), "out_of_range"); // zero-rated and exempt supplies carry no VAT
        }
        e.text(&field("note"), &c.note, 1, 300);
        match c.found_on.as_deref().map(v::parse_date) {
            Some(None) => e.add(field("found_on"), "invalid_date"),
            Some(Some(d)) if d > today() => e.add(field("found_on"), "out_of_range"),
            _ => {}
        }
    }
    let prefilled = req.prefilled.unwrap_or_else(|| f.data.prefilled.clone());
    let tourist_refunds = kind == "vat" && settings(&st.db, ctx.id).await?.is_some_and(|s| s.tourist_refunds);
    for (k, x) in &prefilled {
        let field = |name: &str| format!("prefilled.{k}.{name}");
        // Tourist refunds lower the output tax: zero or negative, and only for a retailer in the scheme.
        let (low, high) = match k.as_str() {
            "2" if tourist_refunds || f.data.prefilled.get(k) == Some(x) => (-max, Decimal::ZERO),
            "6" if kind == "vat" => (-max, max),
            _ => {
                e.add(format!("prefilled.{k}"), "invalid");
                continue;
            }
        };
        e.decimal(&field("amount"), x.amount, low, high, 2);
        e.decimal(&field("vat"), x.vat, low, high, 2);
    }
    if kind != "vat" && req.box7.is_some() {
        e.add("box7", "invalid");
    }
    let box7 = req.box7.or_else(|| f.data.box7.clone()).filter(|_| kind == "vat");
    if let Some(x) = &box7 {
        e.decimal("box7.amount", x.amount, -max, max, 2);
        e.decimal("box7.vat", x.vat, -max, max, 2);
        e.opt_text("box7.reference", &x.reference, 50);
        e.text("box7.note", x.note.trim(), if x.amount.is_zero() && x.vat.is_zero() { 0 } else { 1 }, 300);
    }
    e.opt_text("notes", &req.notes, 4000);
    if let Some(t) = req.ct.as_ref().and_then(|c| c.turnover) {
        e.decimal("ct.turnover", t, Decimal::ZERO, max, 2);
    }
    if req.ct.as_ref().is_some_and(|c| c.qfzp_conditions.keys().any(|k| !qfzp::CONDITIONS.contains(&k.as_str()))) {
        e.add("ct.qfzp_conditions", "invalid");
    }
    e.finish()?;
    f.data.adjustments = req.adjustments.into_iter().map(|(k, v)| (k, round2(v))).collect();
    f.data.corrections = corrections;
    // A box 6 of zero is customs' figure too (no import data yet: box 7 then carries them all); a box 2 of zero is none.
    f.data.prefilled =
        prefilled.into_iter().filter(|(k, x)| k == "6" || !(x.amount.is_zero() && x.vat.is_zero())).collect();
    if let Some(x) = box7 {
        f.data.adjustments.remove("7"); // box 7 as one entry: its net amount and VAT
        f.data.box7 = Some(x).filter(|x| !(x.amount.is_zero() && x.vat.is_zero()));
    }
    if kind == "excise" {
        excise::check_adjustments(&st, &ctx, &f.period, &f.data.adjustments).await?;
    }
    f.data.notes = req.notes;
    if let Some(sbr) = req.sbr_elected {
        f.data.sbr_elected = sbr;
    }
    if let Some(refund) = req.refund_requested {
        f.data.refund_requested = refund;
    }
    if let Some(ct) = req.ct {
        f.data.ct = ct;
    }
    save(&st, &ctx, &f).await?;
    ctx.audit(&st.db, "filing.updated", json!({ "kind": kind, "period_start": start })).await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

async fn recipients(db: &PgPool, company: Uuid) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND m.role IN ('owner', 'admin', 'accountant')",
    )
    .bind(company)
    .fetch_all(db)
    .await?)
}

pub async fn request_review(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    f.status = "in_review".into();
    save(&st, &ctx, &f).await?;
    let link = format!("{}/c/{}/tax/{kind}/{start}", st.cfg.public_url, ctx.id);
    let (subject, body) = mail::review_request(&kind, &p.start.to_string(), &p.end.to_string(), &ctx.auth.name, &link);
    let mailer = crate::smtp::mailer(&st, &ctx).await?;
    let emailed = mail::send_later_with(mailer, recipients(&st.db, ctx.id).await?, subject, body);
    ctx.audit(&st.db, "filing.review_requested", json!({ "kind": kind, "period_start": start, "emailed": emailed }))
        .await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConfirmIn {
    item: String,
    note: Option<String>,
    confirmed: Option<bool>,
}

async fn confirm(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<ConfirmIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    let review = kind == "vat" && REVIEWED_CHECKS.iter().any(|(_, item)| *item == req.item);
    if !checklist_items(&kind).contains(&req.item.as_str()) && !review {
        return Err(AppError::field("item", "invalid"));
    }
    let mut e = Errors::default();
    e.opt_text("note", &req.note, 500);
    if review && req.confirmed.unwrap_or(true) && req.note.as_deref().is_none_or(|n| n.trim().is_empty()) {
        e.add("note", "required"); // the adviser's decision, kept with the return
    }
    e.finish()?;
    f.data.checklist.retain(|c| c.item != req.item);
    if req.confirmed.unwrap_or(true) {
        f.data.checklist.push(Confirmation {
            item: req.item.clone(),
            user_id: ctx.auth.user_id,
            name: ctx.auth.name.clone(),
            at: rfc3339(OffsetDateTime::now_utc()),
            note: req.note,
        });
    }
    save(&st, &ctx, &f).await?;
    ctx.audit(
        &st.db,
        "filing.checklist",
        json!({ "kind": kind, "period_start": start, "item": req.item, "confirmed": req.confirmed.unwrap_or(true) }),
    )
    .await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

pub async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    editable(&f)?;
    let missing: Vec<&&str> =
        checklist_items(&kind).iter().filter(|i| !f.data.checklist.iter().any(|c| c.item == **i)).collect();
    if !missing.is_empty() {
        return Err(AppError::conflict("checklist_incomplete", format!("Not confirmed yet: {missing:?}")));
    }
    let (live, checks, _) = figures(&st, &ctx, &f).await?;
    let unreviewed: Vec<&str> =
        review_items(&kind, &checks).into_iter().filter(|i| !f.data.checklist.iter().any(|c| c.item == *i)).collect();
    if !unreviewed.is_empty() {
        return Err(AppError::conflict("checklist_incomplete", format!("Not confirmed yet: {unreviewed:?}")));
    }
    if let Some(c) = checks.iter().find(|c| DISCLOSURE_CHECKS.contains(&c.code.as_str())) {
        return Err(AppError::conflict(
            "voluntary_disclosure_required",
            format!(
                "The corrections of the returns from {} go to the FTA as a voluntary disclosure, not in this return: remove them first",
                c.refs.join(", ")
            ),
        ));
    }
    if kind == "excise" && excise::deductible_negative(&live) {
        return Err(AppError::conflict(
            "deductible_negative",
            "Box 7 (deductible tax) is below zero: reduce the negative correction before approving",
        ));
    }
    f.data.approved = Some(Approved {
        by: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        figures: live,
        submission: Some(Uuid::now_v7().to_string()),
    });
    f.status = "approved".into();
    save_audited(&st, &ctx, &f, "filing.approved", json!({ "kind": kind, "period_start": start })).await?;
    let data = json!({ "object": "filing", "kind": kind, "period_start": start, "status": "approved" });
    crate::webhooks::emit(&st, ctx.id, "filing.approved", data).await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

async fn reopen(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    if f.status == "filed" {
        return Err(AppError::conflict(
            "conflict",
            "A filed return cannot be reopened; correct it in a later period or by voluntary disclosure",
        ));
    }
    // A return still with an integrator may be reopened (an HTTP integrator reports no later rejection), but its
    // submission is kept in the audit trail: the FTA may still file it, and a new approval is a new submission.
    let submitted = f.data.filing.take().filter(|_| f.status == "submitted");
    f.status = "open".into();
    f.data.approved = None;
    save(&st, &ctx, &f).await?;
    let submission = submitted.map(|r| json!({ "via": r.via, "reference": r.reference }));
    ctx.audit(&st.db, "filing.reopened", json!({ "kind": kind, "period_start": start, "submission": submission }))
        .await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FiledIn {
    reference: String,
    filed_at: String,
    paid_at: Option<String>,
    /// The approved figures were filed although the books changed since approval; the difference is corrected in a
    /// later return.
    accept_changes: bool,
}

// ---------------------------------------------------------------------------
// Corporate Tax classification: QFZP revenue classes and transfer pricing types per document
// ---------------------------------------------------------------------------

/// Every document behind the QFZP revenue split and the transfer pricing schedule, with its class or
/// type and what decided it, so each can be checked and changed.
async fn classification(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let profile = corporate_tax::load_profile(st, ctx).await?;
    let inp = inputs(st, ctx, &f.period).await?;
    let related = transfer_pricing::collect(
        &profile.related_parties,
        &inp.invoices,
        &inp.expenses,
        &f.data.tp_overrides,
        &f.data.tp_manual,
    );
    let revenue = if profile.qualifying_free_zone {
        let books = ledger::Books::load(st, ctx).await?;
        let (input, _) = corporate_tax::period_input(
            &books,
            &profile,
            f.period.start,
            f.period.end,
            false,
            &f.data.ct,
            &f.data.adjustments,
            false,
            vec![],
            vec![],
        );
        let postings = books.postings(ledger_basis(corporate_tax::compute_basis(&input)));
        qfzp_lines(&books, &postings, &f.period, &profile, &f.data.qfzp_overrides)
    } else {
        vec![]
    };
    Ok(json!({
        "period_start": f.period.start.to_string(), "period_end": f.period.end.to_string(), "status": f.status,
        "qualifying_free_zone": profile.qualifying_free_zone, "revenue": revenue,
        "related": related, "tp_manual": f.data.tp_manual,
    }))
}

async fn get_classification(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let f = load(&st, &ctx, "ct", p).await?;
    Ok(Json(classification(&st, &ctx, &f).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ClassifyIn {
    /// Document id → class; `null` goes back to the rules.
    qfzp: BTreeMap<Uuid, Option<String>>,
    /// Document id → transfer pricing type; `null` goes back to the default.
    tp: BTreeMap<Uuid, Option<String>>,
    /// Replaces the manual transactions when given.
    tp_manual: Option<Vec<transfer_pricing::Manual>>,
}

async fn put_classification(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    // Plain JSON: `Input` drops the nulls that take a choice back.
    Json(req): Json<ClassifyIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let mut f = load(&st, &ctx, "ct", p).await?;
    editable(&f)?;
    let mut e = Errors::default();
    for (id, class) in &req.qfzp {
        if class.as_deref().is_some_and(|c| !qfzp::CLASSES.contains(&c)) {
            e.add(format!("qfzp.{id}"), "invalid");
        }
    }
    for (id, kind) in &req.tp {
        if kind.as_deref().is_some_and(|k| !transfer_pricing::TYPES.contains(&k)) {
            e.add(format!("tp.{id}"), "invalid");
        }
    }
    if let Some(lines) = &req.tp_manual {
        let profile = corporate_tax::load_profile(&st, &ctx).await?;
        transfer_pricing::validate_manual(lines, &profile.related_parties, &mut e);
    }
    let apply = |map: &mut BTreeMap<Uuid, String>, changes: BTreeMap<Uuid, Option<String>>| {
        for (id, value) in changes {
            match value {
                Some(v) => map.insert(id, v),
                None => map.remove(&id),
            };
        }
    };
    apply(&mut f.data.qfzp_overrides, req.qfzp);
    apply(&mut f.data.tp_overrides, req.tp);
    if f.data.qfzp_overrides.len() + f.data.tp_overrides.len() > 20_000 {
        e.add("qfzp", "too_many");
    }
    e.finish()?;
    if let Some(lines) = req.tp_manual {
        f.data.tp_manual = lines
            .into_iter()
            .map(|l| transfer_pricing::Manual {
                amount: round2(l.amount),
                description: l.description.trim().into(),
                ..l
            })
            .collect();
    }
    save(&st, &ctx, &f).await?;
    ctx.audit(&st.db, "filing.classified", json!({ "kind": "ct", "period_start": start })).await;
    Ok(Json(classification(&st, &ctx, &f).await?))
}

/// The transfer pricing disclosure schedule as CSV, XLSX or PDF, from the figures the return shows
/// (the approved snapshot once approved).
async fn export_tp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, start)): Path<(Uuid, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, "ct", &start).await?;
    let f = load(&st, &ctx, "ct", p).await?;
    let shown = render(&st, &ctx, &f).await?;
    let schedule: transfer_pricing::Schedule = serde_json::from_value(shown["ct"]["transfer_pricing"].clone())
        .map_err(|_| AppError::conflict("conflict", "Reopen and approve the return again to include the schedule"))?;
    let profile = corporate_tax::load_profile(&st, &ctx).await?;
    let company = ctx.profile(&st.db).await?;
    let (header, rows) = transfer_pricing::table(&profile.related_parties, &schedule, p.start, p.end);
    let title = format!("Transfer Pricing Disclosure - {}", company.display_name());
    let notes = vec![
        format!("Tax Period {} to {} · status {}", p.start, p.end, f.status),
        "Thresholds: FTA guide CTGTXR1 (Nov 2024) §9.3 and §16. TP method, arm's length and market values are for your adviser.".into(),
    ];
    let format = q.format.as_deref().unwrap_or("csv");
    let key = crate::return_file::key(&st.db).await?;
    let name = format!("TP-disclosure-{}-{}", p.start, p.end);
    let res = crate::return_file::table(&key, format, &name, &title, notes, header, rows).await?;
    ctx.audit(
        &st.db,
        "filing.exported",
        json!({ "kind": "ct", "period_start": start, "schedule": "transfer_pricing", "format": format }),
    )
    .await;
    Ok(res)
}

async fn mark_filed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Input(req): Input<FiledIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    if f.status != "approved" && f.status != "submitted" {
        return Err(AppError::conflict("conflict", "Approve the filing first"));
    }
    let mut e = Errors::default();
    e.text("reference", &req.reference, 1, 60);
    if v::parse_date(&req.filed_at).is_none() {
        e.add("filed_at", "invalid_date");
    }
    if req.paid_at.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
        e.add("paid_at", "invalid_date");
    }
    e.finish()?;
    let via = f.data.filing.as_ref().map(|r| r.via.clone()).unwrap_or_else(|| "manual".into());
    f.data.filing = Some(FilingRecord {
        reference: Some(req.reference.clone()),
        filed_at: Some(req.filed_at),
        paid_at: req.paid_at,
        via,
        message: None,
    });
    f.status = "filed".into();
    let mut tx = begin_for(&st, &ctx, &f).await?;
    // Under the company row lock no write commits: the period is filed with what the books hold now, or refused.
    // `figures` must only read here (a write would wait for this lock): rows its loaders create on first use (the main
    // stock location) were created when the return was approved.
    if kind != "ct" && !req.accept_changes {
        let (live, _, _) = figures(&st, &ctx, &f).await?;
        if f.data.approved.as_ref().is_some_and(|a| current_form(&a.figures) != live) {
            return Err(AppError::conflict(
                "changed_since_approval",
                "The books changed after the return was approved: reopen it and approve it again, or confirm that the approved figures were filed",
            ));
        }
    }
    save_in(&mut tx, &ctx, &f).await?;
    let accepted = req.accept_changes.then_some(true);
    let details = json!({ "kind": kind, "period_start": start, "accepted_changes": accepted });
    ctx.audit_tx(&mut tx, "filing.filed", details).await?;
    tx.commit().await?;
    let data = json!({ "object": "filing", "kind": kind, "period_start": start, "status": "filed" });
    crate::webhooks::emit(&st, ctx.id, "filing.filed", data).await;
    Ok(Json(render(&st, &ctx, &f).await?))
}

fn form_name(kind: &str) -> &'static str {
    match kind {
        "vat" => "VAT201",
        "excise" => "EX200",
        _ => "CT",
    }
}

fn vat_label(b: &str) -> &'static str {
    VAT_LABELS.iter().find(|(id, _)| *id == b).map(|(_, l)| *l).unwrap_or("")
}

/// Figures in an EmaraTax-ready structure, plus taxpayer and period metadata.
async fn export_json(st: &AppState, ctx: &CompanyCtx, f: &Ctx) -> AppResult<Value> {
    let rendered = render(st, ctx, f).await?;
    let profile = ctx.profile(&st.db).await?;
    let mut figures = rendered[f.kind.as_str()].clone();
    if let Some(boxes) = figures.get_mut("boxes").and_then(Value::as_array_mut) {
        for b in boxes {
            let id = b["box"].as_str().unwrap_or_default();
            let label = if f.kind == "excise" {
                excise::BOX_LABELS.iter().find(|(k, _)| *k == id).map_or("", |(_, l)| *l)
            } else {
                vat_label(id)
            };
            b["label"] = json!(label);
        }
    }
    let mut doc = json!({
        "form": form_name(&f.kind),
        "generator": crate::version::product(),
        "generated_at": rfc3339(OffsetDateTime::now_utc()),
        "taxpayer": { "legal_name": profile.legal_name, "trn": profile.trn, "ct_trn": profile.ct_trn, "tin": profile.tin,
                      "excise_trn": if f.kind == "excise" { excise::load_profile(st, ctx).await?.trn } else { None } },
        "period": { "start": rendered["period_start"], "end": rendered["period_end"], "due": rendered["due_date"] },
        "currency": "AED",
        "status": rendered["status"],
        "approved": rendered["approved"],
        "figures": figures,
    });
    if let Some(n) = &st.cfg.fta_vendor_name {
        doc["vendor_name"] = json!(n);
    }
    if let Some(r) = &st.cfg.fta_registration {
        doc["vendor_fta_registration"] = json!(r);
    }
    Ok(doc)
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

/// A text a spreadsheet would read as a formula (OWASP CSV injection: `=`, `+`, `-`, `@`, tab, CR first) gets a
/// leading `'`; numbers, negative ones included, stay numbers.
pub fn formula_safe(s: String) -> String {
    let number = s.parse::<f64>().is_ok_and(f64::is_finite);
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) && !number { format!("'{s}") } else { s }
}

pub fn csv_cell(v: &Value) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    // Quote every cell and neutralise spreadsheet formulas.
    format!("\"{}\"", formula_safe(s).replace('"', "\"\""))
}

async fn export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    let doc = export_json(&st, &ctx, &f).await?;
    let name = format!("{}-{}-{}", form_name(&kind), p.start, p.end);
    ctx.audit(&st.db, "filing.exported", json!({ "kind": kind, "period_start": start })).await;
    let file = |mime: &str, ext: &str, body: Vec<u8>| crate::io::download(mime, format!("{name}.{ext}"), body);
    // Every return file carries the server's seal (return_file.rs, RD section 5).
    let key = crate::return_file::key(&st.db).await?;
    use crate::return_file as rf;
    if kind == "excise" && q.format.as_deref().is_some_and(|x| x != "json") {
        let (notes, header, rows) = excise::return_table(&p, &doc["figures"]);
        let format = q.format.as_deref().unwrap_or_default();
        return rf::table(&key, format, &name, excise::RETURN_TITLE, notes, header, rows).await;
    }
    if kind == "vat" {
        return Ok(match q.format.as_deref() {
            Some("xlsx") => file(crate::io::XLSX_TYPE, "xlsx", rf::xlsx_file(&key, &doc)),
            Some("xml") => file(rf::XML_TYPE, "xml", rf::xml(&key, &doc).into_bytes()),
            Some("csv") => file("text/csv; charset=utf-8", "csv", rf::csv(&key, &doc).into_bytes()),
            _ => file("application/json", "json", rf::json(&key, doc).into_bytes()),
        });
    }
    if q.format.as_deref() == Some("csv") {
        let mut out = "item,value_aed\n".to_string();
        for (k, v) in doc["figures"].as_object().into_iter().flatten() {
            if let Some(obj) = v.as_object() {
                for (k2, v2) in obj {
                    out += &format!("{},{}\n", csv_cell(&json!(format!("{k}.{k2}"))), csv_cell(v2));
                }
            } else {
                out += &format!("{},{}\n", csv_cell(&json!(k)), csv_cell(v));
            }
        }
        return Ok(file("text/csv; charset=utf-8", "csv", rf::seal_csv(&key, out).into_bytes()));
    }
    Ok(file("application/json", "json", rf::json(&key, doc).into_bytes()))
}

/// Sends the approved figures to an FTA-approved tax integrator through the vendor-neutral bridge.
async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let mut f = load(&st, &ctx, &kind, p).await?;
    if f.status != "approved" {
        return Err(AppError::conflict("conflict", "Approve the filing first"));
    }
    let provider = load_provider(&st, &ctx).await?;
    let plugin = provider.provider.strip_prefix("plugin:");
    if provider.provider != "http" && plugin.is_none() {
        return Err(AppError::conflict(
            "manual_filing",
            "No integrator configured: export the figures and file on EmaraTax",
        ));
    }
    let body = export_json(&st, &ctx, &f).await?;
    let sent = f.data.approved.clone();
    // Per approval: a return reopened and approved again is a new submission, not a retry of the old one.
    let idempotency = match sent.as_ref().and_then(|a| a.submission.as_deref()) {
        Some(key) => format!("{}:{kind}:{start}:{key}", ctx.id),
        None => format!("{}:{kind}:{start}", ctx.id),
    };
    let (outcome, v, via) = match plugin {
        Some(install) => {
            let v = crate::plugins::filing_submit(&st, &ctx, install, &body).await?;
            (v["status"].as_str().unwrap_or("submitted").to_string(), v, provider.provider.clone())
        }
        None => {
            let (outcome, v) = submit_http(&st, &provider, &idempotency, &body).await?;
            (outcome, v, "integrator".to_string())
        }
    };
    let outcome = outcome.as_str();
    let message = v["message"].as_str().map(str::to_string);
    let record = |reference: Option<String>| FilingRecord {
        reference,
        filed_at: (outcome == "filed").then(|| today().to_string()),
        paid_at: None,
        via: via.clone(),
        message: message.clone(),
    };
    let (status, filing) = match outcome {
        "filed" => (Some("filed"), record(v["reference"].as_str().map(str::to_string))),
        "rejected" => (None, record(None)),
        _ => (Some("submitted"), record(v["id"].as_str().map(str::to_string))),
    };
    // The integrator already has the return: a write elsewhere meanwhile must not drop its answer, so
    // reload and record only the outcome again.
    for attempt in 0..4 {
        if let Some(status) = status {
            f.status = status.into();
        }
        f.data.filing = Some(filing.clone());
        let details = json!({ "kind": kind, "period_start": start, "outcome": outcome });
        match save_audited(&st, &ctx, &f, "filing.submitted", details).await {
            Err(AppError::Api { code: "filing_changed", .. }) if attempt < 3 => {
                f = load(&st, &ctx, &kind, p).await?;
                // Someone moved the return on meanwhile (marked it filed, reopened and approved it again):
                // this answer no longer belongs to it, so it is reported instead of overwriting the newer state.
                if f.status != "approved" || f.data.approved != sent {
                    return Err(AppError::conflict(
                        "filing_changed",
                        format!("The return changed while the integrator answered ({outcome}); reload it"),
                    ));
                }
            }
            done => {
                done?;
                break;
            }
        }
    }
    Ok(Json(render(&st, &ctx, &f).await?))
}

/// Sends the return to the HTTP integrator bridge: its outcome (`submitted`, `filed`, `rejected`) and reply.
async fn submit_http(
    st: &AppState,
    provider: &crate::company::AspSettings,
    idempotency: &str,
    body: &Value,
) -> AppResult<(String, Value)> {
    let mut req = st
        .asp_http
        .post(asp::checked_url(st, provider.endpoint_url.as_deref(), "/returns")?)
        .header("Idempotency-Key", idempotency)
        .json(body);
    if let Some(key) = &provider.api_key {
        req = req.bearer_auth(key);
    }
    let res = req.send().await.map_err(|e| {
        AppError::new(StatusCode::FAILED_DEPENDENCY, "integrator_error", format!("Integrator unreachable: {e}"))
    })?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if code.is_server_error() {
        let message = v["message"].as_str().map(str::to_string);
        return Err(AppError::new(
            StatusCode::FAILED_DEPENDENCY,
            "integrator_error",
            message.unwrap_or_else(|| format!("HTTP {code}")),
        ));
    }
    let outcome = if code.is_client_error() { "rejected" } else { v["status"].as_str().unwrap_or("submitted") };
    Ok((outcome.to_string(), v))
}

const REVIEW_SYSTEM: &str = "You review a UAE tax filing prepared by accounting software before an accountant approves it. \
You get the computed figures, the software's automatic checks and the documents of the period (counterparty names and \
addresses removed). Report concrete problems that would make the return wrong or attract FTA penalties: misclassified \
VAT treatments, input VAT claimed without a valid tax invoice or on blocked costs (entertainment, private-use vehicles), \
reverse charge missing on imported services, zero-rating that may lack export evidence, VAT that is not 5% of the net, \
duplicated or unusual documents, and figures that do not add up. For Corporate Tax also consider deductibility, the \
AED 375,000 band and Small Business Relief. Name the document number or date. Do not repeat the automatic checks unless \
you add something new. If nothing looks wrong, return one 'info' finding saying so. At most 12 findings, each detail \
under 400 characters.";

fn review_schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false, "required": ["findings"],
        "properties": { "findings": { "type": "array", "items": {
            "type": "object", "additionalProperties": false, "required": ["severity", "title", "detail"],
            "properties": {
                "severity": { "type": "string", "enum": ["info", "warning", "error"] },
                "title": { "type": "string" }, "detail": { "type": "string" },
            }
        }}}
    })
}

async fn ai_review(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, start)): Path<(Uuid, String, String)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = resolve(&st, &ctx, &kind, &start).await?;
    let f = load(&st, &ctx, &kind, p).await?;
    not_filed(&f)?;
    let settings = ai::load(&st, &ctx).await?;
    let (fig, checks, inp) = figures(&st, &ctx, &f).await?;
    // Data minimisation: amounts, dates, treatments and descriptions only; no names or addresses.
    let mut docs_inv: Vec<Value> = inp
        .invoices
        .iter()
        .map(|s| {
            let t = s.doc.totals();
            let c = s.doc.customer.as_ref().map(|c| &c.data);
            json!({
                "number": s.number, "tax_date": tax_date(s).map(|d| d.to_string()), "type_code": s.doc.type_code,
                "currency": s.doc.input.currency, "net_aed": round2(t.tax_exclusive * s.doc.fx()), "vat_aed": t.tax_total_aed,
                "categories": s.doc.input.lines.iter().map(|l| l.tax_category.clone()).collect::<Vec<_>>(),
                "transaction_flags": s.doc.input.transaction_flags,
                "customer": c.map(|c| json!({ "kind": c.kind, "country": c.address.country, "has_trn": c.trn.is_some() })),
                "einvoice": s.doc.einvoice.status,
            })
        })
        .collect();
    let mut docs_exp: Vec<Value> = inp
        .expenses
        .iter()
        .map(|e| {
            let t = e.data.totals();
            json!({
                "date": e.data.date, "document_number": e.data.document_number, "supplier_country": e.data.supplier_country,
                "supplier_has_trn": e.data.supplier_trn.is_some(), "category": e.data.category, "treatment": e.data.treatment,
                "description": e.data.description, "net_aed": t.net_aed, "vat_aed": t.vat_aed,
                "recoverable_percent": e.data.recoverable_percent, "has_receipt": e.attachment_type.is_some(),
            })
        })
        .collect();
    // shortcut: very large periods are truncated to the 300 biggest documents of each kind.
    for docs in [&mut docs_inv, &mut docs_exp] {
        docs.sort_by(|a, b| {
            let n = |v: &Value| v["net_aed"].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0).abs();
            n(b).total_cmp(&n(a))
        });
        docs.truncate(300);
    }
    let payload = json!({
        "filing": match kind.as_str() {
            "vat" => "UAE VAT return (VAT 201)",
            "excise" => "UAE Excise Tax return (EX200) with its declarations",
            _ => "UAE Corporate Tax computation",
        },
        "period": { "start": p.start.to_string(), "end": p.end.to_string() },
        "figures": fig, "automatic_checks": checks, "sales_documents": docs_inv, "purchase_documents": docs_exp,
    });
    let raw = ai::json_call(
        &st,
        &ctx,
        &settings,
        "filing_review",
        REVIEW_SYSTEM,
        vec![Part::Text(payload.to_string())],
        review_schema(),
    )
    .await?;
    let findings: Vec<Value> = raw["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .take(12)
        .map(|x| {
            json!({
                "severity": x["severity"].as_str().filter(|s| ["info", "warning", "error"].contains(s)).unwrap_or("info"),
                "title": x["title"].as_str().unwrap_or_default().chars().take(200).collect::<String>(),
                "detail": x["detail"].as_str().unwrap_or_default().chars().take(800).collect::<String>(),
            })
        })
        .collect();
    // The call takes seconds: add only the review to the return as it is now, never the stale state.
    let mut f = load(&st, &ctx, &kind, p).await?;
    not_filed(&f)?;
    f.data.ai_review = Some(json!({
        "provider": settings.provider, "model": settings.model.clone().unwrap_or_else(|| ai::default_model(&settings.provider).into()),
        "at": ai::now(), "findings": findings,
    }));
    save(&st, &ctx, &f).await?;
    Ok(Json(render(&st, &ctx, &f).await?))
}

// ---------------------------------------------------------------------------
// Email reminders (background job; works on plaintext calendar metadata only)
// ---------------------------------------------------------------------------

/// Reminder stage for a period that is not filed yet, if one is due today.
pub fn stage(kind: &str, p: &Period, today: Date) -> Option<String> {
    let days_left = (p.due - today).whole_days();
    if days_left < 0 {
        return Some("overdue".into());
    }
    let thresholds: &[i64] = if kind == "vat" { &[14, 7, 3, 1] } else { &[90, 30, 7] };
    if let Some(t) = thresholds.iter().rev().find(|t| days_left <= **t) {
        return Some(format!("due_{t}"));
    }
    (kind == "vat" && today > p.end && (today - p.end).whole_days() <= 3).then(|| "closed".into())
}

pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    if st.mailer.is_none() {
        return Ok(0);
    }
    let today = today();
    let companies: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM companies WHERE reminders AND vat_period_months IS NOT NULL")
            .fetch_all(&st.db)
            .await?;
    let mut sent = 0;
    for cid in companies {
        let Some(s) = settings(&st.db, cid).await? else { continue };
        let started: OffsetDateTime =
            sqlx::query_scalar("SELECT created_at FROM companies WHERE id = $1").bind(cid).fetch_one(&st.db).await?;
        for kind in ["vat", "ct"] {
            // The period that just ended (returns are prepared after the period) and the one before it.
            let mut cursor = period_of(kind, &s, today).start - Duration::days(1);
            for _ in 0..2 {
                let p = period_of(kind, &s, cursor);
                cursor = p.start - Duration::days(1);
                let status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM filings WHERE company_id = $1 AND kind = $2 AND period_start = $3",
                )
                .bind(cid)
                .bind(kind)
                .bind(p.start)
                .fetch_optional(&st.db)
                .await?;
                if status.as_deref() == Some("filed") {
                    continue;
                }
                if status.is_none() && p.due < started.date() {
                    continue; // due before the company joined: filed outside the app
                }
                let Some(stage) = stage(kind, &p, today) else { continue };
                if stage == "overdue" && (today - p.due).whole_days() > 60 {
                    continue; // stop nagging about long-overdue periods
                }
                let fresh = sqlx::query(
                    "INSERT INTO reminder_log (company_id, kind, period_start, stage) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
                )
                .bind(cid)
                .bind(kind)
                .bind(p.start)
                .bind(&stage)
                .execute(&st.db)
                .await?
                .rows_affected()
                    == 1;
                if !fresh {
                    continue;
                }
                let link = format!("{}/c/{cid}/tax/{kind}/{}", st.cfg.public_url, p.start);
                let (subject, body) =
                    mail::reminder(kind, &stage, &p.start.to_string(), &p.end.to_string(), &p.due.to_string(), &link);
                mail::send_later(st, recipients(&st.db, cid).await?, subject, body);
                crate::audit(
                    &st.db,
                    Some(cid),
                    None,
                    "tax.reminder_sent",
                    json!({ "kind": kind, "period_start": p.start.to_string(), "stage": stage }),
                    "",
                )
                .await;
                sent += 1;
            }
        }
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn settings(months: i32, anchor: Date, ct_end: i32) -> Settings {
        Settings {
            vat_months: months,
            vat_anchor: anchor,
            ct_year_end_month: ct_end,
            reminders: true,
            ct_first: None,
            tourist_refunds: false,
            rc_declarations: "refuse".into(),
            holidays: Holidays::default(),
        }
    }

    #[test]
    fn deadlines_skip_weekends_and_official_holidays() {
        // A return due on Sunday 28 Feb 2027 is due on Monday; that Monday an official holiday, on Tuesday.
        let mut s = settings(3, date!(2026 - 02 - 01), 12);
        assert_eq!(vat_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 03 - 01));
        s.holidays = Holidays::of([date!(2027 - 03 - 01)]);
        assert_eq!(vat_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 03 - 02));
        // Due on a holiday itself (Corporate Tax, Thursday 30 Sep 2027): the next day.
        s.holidays = Holidays::of([date!(2027 - 09 - 30)]);
        assert_eq!(ct_period(&s, date!(2026 - 12 - 09)).due, date!(2027 - 10 - 01));
        // Consecutive holidays across the new year (Thursday 31 Dec, Friday 1 Jan), then the weekend.
        let h = Holidays::of([date!(2026 - 12 - 31), date!(2027 - 01 - 01)]);
        assert_eq!(business_day(&h, date!(2026 - 12 - 31)), date!(2027 - 01 - 04));
        assert_eq!(business_days_after(&h, date!(2026 - 12 - 30), 1), date!(2027 - 01 - 04));
        assert_eq!(business_day(&h, date!(2027 - 01 - 04)), date!(2027 - 01 - 04), "a business day stays");
    }

    #[test]
    fn business_days_after_skip_holiday_blocks() {
        let none = Holidays::default();
        // Four weeks from Monday 1 Mar 2027.
        assert_eq!(business_days_after(&none, date!(2027 - 03 - 01), 20), date!(2027 - 03 - 29));
        // Eid Al Fitr expected Tuesday 9 to Thursday 11 March: three business days later.
        let eid = Holidays::of([date!(2027 - 03 - 09), date!(2027 - 03 - 10), date!(2027 - 03 - 11)]);
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 01), 20), date!(2027 - 04 - 01));
        // The count reaching the block's first day goes past it; counting from the day before it starts after it.
        assert_eq!(business_days_after(&none, date!(2027 - 03 - 01), 6), date!(2027 - 03 - 09));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 01), 6), date!(2027 - 03 - 12));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 08), 1), date!(2027 - 03 - 12));
        // Found on the block's last day: the next business day is day 1.
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 11), 1), date!(2027 - 03 - 12));
        assert_eq!(business_days_after(&eid, date!(2027 - 03 - 11), 0), date!(2027 - 03 - 11));
    }

    #[test]
    fn vat_periods_follow_the_stagger() {
        // Stagger 1: Feb–Apr, May–Jul, Aug–Oct, Nov–Jan.
        let s = settings(3, date!(2026 - 02 - 01), 12);
        let p = vat_period(&s, date!(2026 - 12 - 09));
        assert_eq!((p.start, p.end), (date!(2026 - 11 - 01), date!(2027 - 01 - 31)));
        assert_eq!(p.due, date!(2027 - 03 - 01), "28 Feb 2027 is a Sunday → Monday 1 Mar");
        let before = vat_period(&s, date!(2025 - 03 - 15));
        assert_eq!((before.start, before.end), (date!(2025 - 02 - 01), date!(2025 - 04 - 30)));
        let monthly = vat_period(&settings(1, date!(2026 - 01 - 01), 12), date!(2026 - 02 - 28));
        assert_eq!(
            (monthly.start, monthly.end, monthly.due),
            (date!(2026 - 02 - 01), date!(2026 - 02 - 28), date!(2026 - 03 - 30))
        );
    }

    #[test]
    fn ct_financial_years() {
        let s = settings(3, date!(2026 - 01 - 01), 12);
        let p = ct_period(&s, date!(2026 - 12 - 09));
        assert_eq!((p.start, p.end, p.due), (date!(2026 - 01 - 01), date!(2026 - 12 - 31), date!(2027 - 09 - 30)));
        let march = ct_period(&settings(3, date!(2026 - 01 - 01), 3), date!(2026 - 12 - 09));
        assert_eq!((march.start, march.end), (date!(2026 - 04 - 01), date!(2027 - 03 - 31)));
        assert_eq!(march.due, date!(2027 - 12 - 31));
        // A first Tax Period of 18 months, then regular calendar years.
        let mut first = settings(3, date!(2025 - 07 - 01), 12);
        first.ct_first = Some((date!(2025 - 07 - 01), date!(2026 - 12 - 31)));
        let p = ct_period(&first, date!(2026 - 03 - 15));
        assert_eq!((p.start, p.end, p.due), (date!(2025 - 07 - 01), date!(2026 - 12 - 31), date!(2027 - 09 - 30)));
        let next = ct_period(&first, date!(2027 - 05 - 01));
        assert_eq!((next.start, next.end), (date!(2027 - 01 - 01), date!(2027 - 12 - 31)));
    }

    #[test]
    fn reminder_stages() {
        let p = Period { start: date!(2026 - 08 - 01), end: date!(2026 - 10 - 31), due: date!(2026 - 11 - 28) };
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 01)).as_deref(), Some("closed"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 10)), None);
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 14)).as_deref(), Some("due_14"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 26)).as_deref(), Some("due_3"));
        assert_eq!(stage("vat", &p, date!(2026 - 11 - 29)).as_deref(), Some("overdue"));
    }

    #[test]
    fn legacy_loss_dates_are_not_a_change() {
        let r = corporate_tax::Result {
            losses_after: vec![corporate_tax::LossBlock { origin_end: date!(2025 - 12 - 31), amount: Decimal::ONE }],
            ..Default::default()
        };
        let live = json!({ "tax_due": "0.00", "ct_result": r });
        let mut legacy = live.clone();
        legacy["ct_result"]["losses_after"][0]["origin_end"] = json!([2025, 365]);
        assert_ne!(legacy, live);
        assert_eq!(current_form(&legacy), live);
        legacy["tax_due"] = json!("1.00");
        assert_ne!(current_form(&legacy), live, "a real change still shows");
    }

    /// B027: the VAT accounts against boxes 12 and 13. Settlement with the FTA is left out, a document of the return
    /// booked in another period is timing, and a return figure the books do not hold is unexplained.
    #[test]
    fn vat_accounts_reconcile_and_show_a_mismatch() {
        use ledger::PostLine as L;
        let post = |date: Date, source: &'static str, id: Uuid, lines: Vec<L>| ledger::Posting {
            date,
            source,
            source_id: Some(id),
            reference: String::new(),
            memo: String::new(),
            lines,
        };
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        let (sale, early, buy) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let books = vec![
            post(
                date!(2026 - 05 - 10),
                "invoice",
                sale,
                vec![L::debit("1100", d("1050")), L::credit("4000", d("1000")), L::credit("2100", d("50"))],
            ),
            // Supplied in this period, invoiced in the one before: in this return, in the books before it.
            post(
                date!(2026 - 03 - 30),
                "invoice",
                early,
                vec![L::debit("1100", d("210")), L::credit("4000", d("200")), L::credit("2100", d("10"))],
            ),
            post(
                date!(2026 - 05 - 11),
                "expense",
                buy,
                vec![L::debit("6000", d("100")), L::debit("1300", d("5")), L::credit("2000", d("105"))],
            ),
            // VAT paid to the FTA: settlement, left out.
            post(
                date!(2026 - 05 - 28),
                "bank",
                Uuid::now_v7(),
                vec![L::debit("2100", d("45")), L::credit("1000", d("45"))],
            ),
        ];
        let ids: std::collections::HashSet<Uuid> = [sale, early, buy].into();
        let (period, none) = ((date!(2026 - 04 - 01), date!(2026 - 06 - 30)), (Decimal::ZERO, Decimal::ZERO));
        let figures =
            |output: &str| json!({ "boxes": [{ "box": "12", "vat": output }, { "box": "13", "vat": "5.00" }] });
        let ok = vat_accounts((&books, &books), period, &ids, &figures("60.00"), none);
        assert_eq!(
            (&ok["ok"], &ok["output"]["books"], &ok["output"]["timing"], &ok["input"]["books"]),
            (&json!(true), &json!("50.00"), &json!("10.00"), &json!("5.00")),
            "{ok}"
        );
        // A return that says 0.01 more than its documents book.
        let off = vat_accounts((&books, &books), period, &ids, &figures("60.01"), none);
        assert_eq!((&off["ok"], &off["output"]["unexplained"]), (&json!(false), &json!("0.01")), "{off}");
        // The same figure entered in the return (a correction of an earlier one) explains it.
        let entered = vat_accounts((&books, &books), period, &ids, &figures("60.01"), (d("0.01"), Decimal::ZERO));
        assert_eq!(entered["ok"], true, "{entered}");
    }

    #[test]
    fn csv_cells_are_quoted_and_safe() {
        assert_eq!(csv_cell(&json!("=HYPERLINK(1)")), "\"'=HYPERLINK(1)\"");
        assert_eq!(csv_cell(&json!("-12.50")), "\"-12.50\"");
        assert_eq!(csv_cell(&json!("a\"b")), "\"a\"\"b\"");
    }
}
