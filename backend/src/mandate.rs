//! The e-invoicing mandate as it applies to this company (docs/E-INVOICING.md "Your phase and go-live"): its phase and
//! go-live (MD 244/2025 as amended by MD 66/2026), voluntary adoption, the onboarding readiness (MoF E-invoicing
//! Guidelines App. 2), the deadlines of its e-invoices (MD 243/2025 Art. 6(4)-(5) as amended by MD 197/2026) and the
//! penalties they risk (Cabinet Decision 173/2026), the transactions MD 269/2026 excludes, and the changes of
//! registered data to report to the FTA and to the provider (TPL Executive Regulation Art. 6(4), MD 243/2025 Art. 5(3)).
//!
//! The profile is sealed in `companies.einvoicing_enc`; without one a company is a Person phased by the Revenue in its
//! books.

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::macros::date;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc};
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::filings::{self, Holidays};
use crate::invoices::{self, Stored};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, pint_ae};

/// MD 244/2025 Art. 5(1)(a): a Person whose Revenue is AED 50,000,000 or more is in the first phase.
const THRESHOLD: i64 = 50_000_000;
/// The day Persons of the first phase had to appoint their provider (Art. 5(1)(a) as replaced by MD 66/2026; the
/// October guidelines show 31 October, the decision wins): the Accounting Period that had ended by then decides.
const DECIDED_ON: Date = date!(2026 - 10 - 30);
/// Voluntary adoption and the Pilot Programme start on 1 July 2026 (MD 244/2025 Arts. 3(4) and 4).
const VOLUNTARY_FROM: Date = date!(2026 - 07 - 01);
/// Transactions within a Tax Group are excluded for 24 months from 1 January 2027 (MD 243/2025 Art. 4(1)(f) as
/// replaced by MD 269/2026).
const TAX_GROUP_UNTIL: Date = date!(2028 - 12 - 31);
pub(crate) fn tax_group_window(on: Date) -> bool {
    (date!(2027 - 01 - 01)..=TAX_GROUP_UNTIL).contains(&on)
}
/// `auto`: a Person, phased by its Revenue; `government`: a Government Entity (Art. 5(1)(c)); `b2c_only`: only
/// consumers as customers, not subject (Art. 5(2)).
pub const PHASES: [&str; 3] = ["auto", "government", "b2c_only"];
/// Excluded Transactions (MD 243/2025 Art. 4(1)(a)-(j) as replaced by MD 269/2026): a Government Entity's sovereign
/// activity; an airline's international passenger transport with an e-ticket, its ancillary services with an EMD, and
/// (24 months from the go-live) its cargo with an airway bill; financial services exempt or zero-rated under Executive
/// Regulation Art. 42; members of the same Tax Group until 31 December 2028. The next three exclusions require
/// separate evidence (g-i); (j) reserves further determinations to the Minister.
pub const EXCLUSIONS: [&str; 6] =
    ["sovereign", "airline_ticket", "airline_ancillary", "airway_bill", "financial_services", "tax_group"];
pub const EVIDENCED: [&str; 3] = ["board_duties", "non_taxable_individual", "import_agent"];
const MD_269_ISSUED: Date = date!(2026 - 12 - 10);
/// CD 173/2026 items 2-3: AED 100 for each e-invoice or e-credit note not issued and transmitted, at most AED 5,000 a
/// calendar month for each; item 4: AED 250 a day for not telling the provider of a change, at most AED 5,000 a month.
const PER_DOCUMENT: i64 = 100;
const PER_DAY: i64 = 250;
const MONTHLY_CAP: i64 = 5_000;

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "companies.einvoicing_enc",
    aad: "companies-einvoicing",
    select: "SELECT id, einvoicing_enc AS data FROM companies WHERE id = $1 AND einvoicing_enc IS NOT NULL",
    update: "UPDATE companies SET einvoicing_enc = $2 WHERE id = $1",
}];

// ---------------------------------------------------------------------------
// The profile
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Profile {
    /// `PHASES`.
    pub phase: String,
    /// Art. 4(1)(h): the owner confirms the Gazette commencement and the period without a VAT obligation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_taxable_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vat_due_from: Option<String>,
    /// The Revenue of the most recent Accounting Period as its financial statements (or other documents the FTA
    /// accepts) give it, for a company whose books here do not hold that period: it decides the phase instead.
    pub revenue_aed: Option<Decimal>,
    /// The last day of that Accounting Period.
    pub revenue_year_end: Option<String>,
    /// Where the Revenue comes from (audited financial statements, …).
    pub evidence: Option<String>,
    /// E-invoicing adopted voluntarily (MD 244/2025 Art. 4), or in the Pilot Programme (Art. 3, `pilot`), from this
    /// day: e-invoices from then on, penalties only from the mandatory date (MD 243/2025 Art. 4(3); Guidelines §8.2).
    pub voluntary_from: Option<String>,
    pub pilot: bool,
    /// Onboarding (Guidelines §9 and App. 2): the provider appointed, the onboarding through EmaraTax done, the Peppol
    /// participant identifier confirmed by the provider.
    pub asp_appointed_on: Option<String>,
    pub emaratax_onboarded_on: Option<String>,
    pub participant_confirmed: bool,
    /// The PINT AE release its e-invoices follow, `current` or `legacy` (`pint_ae::VERSIONS`): the one its provider
    /// validates. Each document keeps the release it was issued under.
    pub pint_rules: String,
    /// Changes of data registered with the FTA, oldest first (set by the server: `on_profile_saved`).
    pub changes: Vec<DataChange>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            phase: "auto".into(),
            non_taxable_from: None,
            vat_due_from: None,
            revenue_aed: None,
            revenue_year_end: None,
            evidence: None,
            voluntary_from: None,
            pilot: false,
            asp_appointed_on: None,
            emaratax_onboarded_on: None,
            participant_confirmed: false,
            pint_rules: "current".into(),
            changes: Vec::new(),
        }
    }
}

/// A change of the company's data registered with the FTA: reported to the FTA within 20 Business Days (TPL Executive
/// Regulation Art. 6(4)), and to the provider within 5 Business Days of the FTA confirming it (MD 243/2025 Art. 5(3)).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct DataChange {
    pub id: Uuid,
    pub changed_on: String,
    /// What changed (`REGISTERED` names).
    pub fields: Vec<String>,
    pub fta_confirmed_on: Option<String>,
    pub asp_notified_on: Option<String>,
    /// How the provider was told (a reference, an email).
    pub evidence: Option<String>,
}

impl Profile {
    fn non_taxable(&self, on: Date) -> bool {
        self.phase == "auto"
            && day(&self.non_taxable_from).is_some_and(|from| on >= from)
            && day(&self.vat_due_from).is_none_or(|end| on < end)
    }

    fn normalize(&mut self) {
        self.phase = self.phase.trim().to_ascii_lowercase();
        self.pint_rules = self.pint_rules.trim().to_ascii_lowercase();
        if self.revenue_aed.is_none() {
            (self.revenue_year_end, self.evidence) = (None, None);
        }
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if !PHASES.contains(&self.phase.as_str()) {
            e.add("phase", "invalid");
        }
        if !crate::pint_ae::VERSIONS.iter().any(|(k, _)| *k == self.pint_rules) {
            e.add("pint_rules", "invalid");
        }
        if let Some(r) = self.revenue_aed {
            e.decimal("revenue_aed", r, Decimal::ZERO, Decimal::from(10_000_000_000_000_i64), 2);
            if self.revenue_year_end.is_none() {
                e.add("revenue_year_end", "required");
            }
        }
        for (field, value) in [
            ("non_taxable_from", &self.non_taxable_from),
            ("vat_due_from", &self.vat_due_from),
            ("revenue_year_end", &self.revenue_year_end),
            ("voluntary_from", &self.voluntary_from),
            ("asp_appointed_on", &self.asp_appointed_on),
            ("emaratax_onboarded_on", &self.emaratax_onboarded_on),
        ] {
            if value.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
                e.add(field, "invalid_date");
            }
        }
        if self.voluntary_from.as_deref().and_then(v::parse_date).is_some_and(|d| d < VOLUNTARY_FROM) {
            e.add("voluntary_from", "out_of_range");
        }
        if let Some(from) = day(&self.non_taxable_from) {
            if self.phase != "auto" || from < MD_269_ISSUED || from > invoices::today() {
                e.add("non_taxable_from", "invalid");
            }
            if day(&self.vat_due_from).is_some_and(|end| end <= from) {
                e.add("vat_due_from", "invalid_date");
            }
        } else if self.vat_due_from.is_some() {
            e.add("non_taxable_from", "required");
        }
        if self.pilot && self.voluntary_from.is_none() {
            e.add("voluntary_from", "required");
        }
        e.opt_text("evidence", &self.evidence, 500);
        e.finish()
    }
}

/// The PINT AE release the company's e-invoices follow today (`Profile::pint_rules`).
pub async fn pint_version(st: &AppState, ctx: &CompanyCtx) -> AppResult<&'static str> {
    Ok(crate::pint_ae::version(&saved_profile(st, ctx).await?.pint_rules))
}

fn natural_form(seller: &CompanyProfile) -> bool {
    matches!(seller.legal_form.as_str(), "sole_establishment" | "other")
}

async fn saved_profile(st: &AppState, ctx: &CompanyCtx) -> AppResult<Profile> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT einvoicing_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let mut p: Profile =
        enc.map(|d| open_doc(&ctx.dek, "companies-einvoicing", ctx.id, &d)).transpose()?.unwrap_or_default();
    if p.non_taxable_from.is_some() {
        let seller = ctx.profile(&st.db).await?;
        if !natural_form(&seller) || (seller.vat_registered && p.non_taxable(invoices::today())) {
            p.non_taxable_from = None;
            p.vat_due_from = None;
        }
    }
    Ok(p)
}

// Exclusively consumer sales (MD 244/2025 Art. 5(2)). A pre-rollout supply does not
// contradict a later retail-only business. Earlier voluntary adoption counts from its own date.
fn business_sale(p: &Profile, s: &Stored) -> bool {
    let first = date!(2027 - 01 - 01);
    let from = day(&p.voluntary_from).map_or(first, |d| d.min(first));
    s.kind != "self_billed" && !s.doc.b2c && s.imported.is_none() && filings::tax_date(s).is_some_and(|on| on >= from)
}

fn reassess() -> AppError {
    AppError::conflict(
        "business_transaction",
        "This company sells to businesses. Review its phase in Settings → E-invoicing before issuing.",
    )
}

fn contradicts(p: &Profile, sales: &[Stored]) -> bool {
    sales.iter().any(|s| s.issued() && business_sale(p, s))
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Profile> {
    let mut p = saved_profile(st, ctx).await?;
    // A profile saved before a business sale must not hide that sale from the worklist or VAT checks.
    if p.phase == "b2c_only" && contradicts(&p, &invoices::load_all(st, ctx).await?) {
        p.phase = "auto".into();
    }
    Ok(p)
}

/// Changes the profile under the company row's lock in the caller's transaction (as the payroll settings): an edit,
/// a change recorded by the company profile's save and a date recorded on it never overwrite each other.
async fn change(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    f: impl FnOnce(&mut Profile) -> AppResult<()>,
) -> AppResult<Profile> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT einvoicing_enc FROM companies WHERE id = $1 FOR NO KEY UPDATE")
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let mut p: Profile =
        enc.map(|d| open_doc(&ctx.dek, "companies-einvoicing", ctx.id, &d)).transpose()?.unwrap_or_default();
    f(&mut p)?;
    sqlx::query("UPDATE companies SET einvoicing_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-einvoicing", ctx.id, &p))
        .execute(&mut *tx)
        .await?;
    Ok(p)
}

// ---------------------------------------------------------------------------
// Phase and go-live
// ---------------------------------------------------------------------------

/// Dates as ISO text in the API (`time` writes a tuple of its own otherwise).
mod iso {
    pub fn date<S: serde::Serializer>(d: &time::Date, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&d.to_string())
    }
    pub fn opt<S: serde::Serializer>(d: &Option<time::Date>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_str(&d.to_string()),
            None => s.serialize_none(),
        }
    }
}

/// The Revenue the phase follows: entered from the financial statements (`entered`), or the income in the books of the
/// decisive Accounting Period (`books`; `books_12_months` for a company whose first period had not ended by then).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Revenue {
    pub amount_aed: Decimal,
    #[serde(serialize_with = "iso::opt")]
    pub from: Option<Date>,
    #[serde(serialize_with = "iso::date")]
    pub to: Date,
    pub source: &'static str,
}

/// The mandate as it applies to the company.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Scope {
    /// `large`, `standard`, `government`, `b2c_only` or `non_taxable_individual`.
    pub phase: &'static str,
    pub revenue: Option<Revenue>,
    /// The day to appoint a provider by and the day e-invoicing becomes mandatory (`None`: not subject).
    #[serde(serialize_with = "iso::opt")]
    pub asp_by: Option<Date>,
    #[serde(serialize_with = "iso::opt")]
    pub mandatory_from: Option<Date>,
    /// The day e-invoicing starts for the company: voluntary adoption, else the mandatory date. Checks and deadlines
    /// start then; penalties only from `mandatory_from`.
    #[serde(serialize_with = "iso::opt")]
    pub live_from: Option<Date>,
}

fn day(s: &Option<String>) -> Option<Date> {
    s.as_deref().and_then(v::parse_date)
}

/// The phase, dates and go-live of a profile with the Revenue its phase follows (MD 244/2025 Art. 5(1) as amended):
/// AED 50,000,000.00 or more appoints by 30 October 2026 and goes live 1 January 2027; less, by 31 March 2027 and on
/// 1 July 2027; a Government Entity by 31 March 2027 and on 1 October 2027.
pub fn decide(p: &Profile, revenue: Option<Revenue>) -> Scope {
    let large = revenue.as_ref().is_some_and(|r| r.amount_aed >= Decimal::from(THRESHOLD));
    let (phase, asp_by, mandatory_from) = match p.phase.as_str() {
        "government" => ("government", Some(date!(2027 - 03 - 31)), Some(date!(2027 - 10 - 01))),
        "b2c_only" => ("b2c_only", None, None),
        _ if large => ("large", Some(date!(2026 - 10 - 30)), Some(date!(2027 - 01 - 01))),
        _ => ("standard", Some(date!(2027 - 03 - 31)), Some(date!(2027 - 07 - 01))),
    };
    let (phase, asp_by, mandatory_from) = if p.phase == "auto" && p.non_taxable_from.is_some() {
        match day(&p.vat_due_from) {
            None => ("non_taxable_individual", None, None),
            Some(due) => (phase, asp_by.filter(|d| *d >= due), mandatory_from.map(|d| d.max(due))),
        }
    } else {
        (phase, asp_by, mandatory_from)
    };
    let live_from = [day(&p.voluntary_from), mandatory_from].into_iter().flatten().min();
    Scope { phase, revenue: revenue.filter(|_| p.phase == "auto"), asp_by, mandatory_from, live_from }
}

/// The Accounting Period whose Revenue decides the phase (MD 244/2025 Art. 1 "Revenue": the most recent Accounting
/// Period): the last financial year ended by `DECIDED_ON`, a June year end's ending 30 June 2026. A company whose first
/// period had not ended by then has the 12 months to that day instead.
pub fn decisive_period(end_month: i32, first: Option<(Date, Date)>) -> (Date, Date, &'static str) {
    let s = filings::Settings {
        vat_months: 1,
        vat_anchor: DECIDED_ON,
        vat_first_end: None,
        vat_changes: vec![],
        vat_final: None,
        ct_year_end_month: end_month,
        reminders: false,
        ct_first: first,
        ct_uae_formation: false,
        ct_transitions: vec![],
        tourist_refunds: false,
        rc_declarations: String::new(),
        holidays: Holidays::default(),
    };
    decisive_calendar(&s)
}

fn decisive_calendar(s: &filings::Settings) -> (Date, Date, &'static str) {
    if s.ct_first.is_some_and(|(_, end)| end > DECIDED_ON) {
        return (DECIDED_ON - Duration::days(364), DECIDED_ON, "books_12_months");
    }
    let current = filings::ct_period(s, DECIDED_ON);
    // A (first) period ending that very day had ended by then: it is the most recent one.
    if current.end <= DECIDED_ON {
        return (current.start, current.end, "books");
    }
    let last = filings::ct_period(s, current.start - Duration::days(1));
    (last.start, last.end, "books")
}

/// The Revenue the phase follows: the one entered, else the income in the books (sales and other income, accrual
/// basis, as financial statements show it: a fixed asset sold counts only its gain) of the decisive period.
async fn revenue(st: &AppState, ctx: &CompanyCtx, p: &Profile) -> AppResult<Revenue> {
    if let (Some(amount), Some(to)) = (p.revenue_aed, day(&p.revenue_year_end)) {
        return Ok(Revenue { amount_aed: amount, from: None, to, source: "entered" });
    }
    let (from, to, source) = filings::settings(&st.db, ctx.id)
        .await?
        .as_ref()
        .map(decisive_calendar)
        .unwrap_or_else(|| decisive_period(12, None));
    let pl = crate::ledger::Books::load(st, ctx).await?.profit_and_loss(from, to, crate::ledger::Basis::Accrual);
    Ok(Revenue { amount_aed: pl.revenue + pl.other_income, from: Some(from), to, source })
}

type Cache = std::sync::Mutex<std::collections::HashMap<Uuid, (std::time::Instant, Value, Revenue)>>;
/// Profile and worklist always refresh. Other reads may reuse the figure only while both the postings
/// and audit chains are unchanged, including edits and approvals from another server.
static BOOKS_REVENUE: std::sync::LazyLock<Cache> = std::sync::LazyLock::new(Default::default);
const KEEP: std::time::Duration = std::time::Duration::from_secs(600);

async fn books_revenue(st: &AppState, ctx: &CompanyCtx, p: &Profile, refresh: bool) -> AppResult<Revenue> {
    if p.revenue_aed.is_some() {
        return revenue(st, ctx, p).await;
    }
    // Read before calculating. A posting during the calculation invalidates it on the next read.
    let heads = crate::chain::heads(&st.db, ctx.id).await?;
    if !refresh
        && let Some((_, _, r)) = BOOKS_REVENUE
            .lock()
            .expect("revenue cache")
            .get(&ctx.id)
            .filter(|(at, key, _)| at.elapsed() < KEEP && *key == heads)
    {
        return Ok(r.clone());
    }
    let r = revenue(st, ctx, p).await?;
    let mut all = BOOKS_REVENUE.lock().expect("revenue cache");
    all.retain(|_, (at, _, _)| at.elapsed() < KEEP);
    all.insert(ctx.id, (std::time::Instant::now(), heads, r.clone()));
    Ok(r)
}

async fn recent_revenue(st: &AppState, ctx: &CompanyCtx, p: &Profile) -> AppResult<Revenue> {
    books_revenue(st, ctx, p, false).await
}

/// The profile and the mandate as it applies to the company.
pub async fn scope(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Profile, Scope)> {
    let p = load(st, ctx).await?;
    let revenue = if p.phase == "auto" { Some(books_revenue(st, ctx, &p, true).await?) } else { None };
    let s = decide(&p, revenue);
    Ok((p, s))
}

/// A go-live date sufficient to classify supplies in this period. Only Jan–Jun 2027 can differ
/// between the two Revenue phases (MD 244/2025 Art. 5).
pub(crate) async fn live_for(st: &AppState, ctx: &CompanyCtx, p: &Profile, start: Date, end: Date) -> AppResult<Date> {
    let live = decide(p, None).live_from.unwrap_or(Date::MAX);
    if p.phase != "auto" || end < date!(2027 - 01 - 01) || start >= live {
        return Ok(live);
    }
    let r = recent_revenue(st, ctx, p).await?;
    Ok(decide(p, Some(r)).live_from.unwrap_or(Date::MAX))
}

// ---------------------------------------------------------------------------
// Deadlines and penalties
// ---------------------------------------------------------------------------

fn month_end(d: Date) -> Date {
    Date::from_calendar_date(d.year(), d.month(), d.month().length(d.year())).expect("last day of the month")
}

/// The date of supply a document's deadline counts from: a credit note's event (Decree-Law Art. 61(1)) or its own
/// date, else the date of supply or the issue date; a summary invoice without one, its period's end.
fn base_date(s: &Stored) -> Option<Date> {
    let input = &s.doc.input;
    let issue = v::parse_date(&input.issue_date)?;
    if input.credit() {
        return Some(input.credit_note.as_ref().and_then(|c| day(&c.event_date)).unwrap_or(issue));
    }
    if let Some(supply) = s.late_supply_date() {
        return Some(supply);
    }
    if s.doc.period_is_reference {
        return Some(day(&s.doc.debit_tax_date).unwrap_or(issue));
    }
    // The supply was invoiced in its time by the invoice this one replaces.
    if s.doc.replaces.is_some() {
        return Some(issue);
    }
    let summary = input.flag(pint_ae::FLAG_SUMMARY);
    Some(day(&input.supply_date).or_else(|| day(&input.period_end).filter(|_| summary)).unwrap_or(issue))
}

/// The last day to issue and transmit `s` as an e-invoice (MD 243/2025 Art. 6(4)-(5) as amended by MD 197/2026). A
/// registrant's tax document (and a self-billed one, both parties being registrants: Art. 9) within the VAT law's
/// timeline: a tax invoice 14 days from its date of supply (Decree-Law Art. 67(1)), a summary one 14 days after the
/// month of supply (Executive Regulation Art. 59(13)(b)), a tax credit note 14 days from the event it records (Art.
/// 62(2)). The VAT law sets no timeline for a document that is no tax document (480, 81: only exempt or out-of-scope
/// lines), so it, and anyone else's, is due 14 Business Days from the Date of Business Transaction, the earlier of the
/// transaction and its payment (14 days before MD 197/2026 came into force on 1 October 2026).
pub fn deadline(s: &Stored, h: &Holidays) -> Option<Date> {
    let base = base_date(s)?;
    let tax_document = !matches!(s.doc.type_code.as_deref(), Some("480" | "81"));
    let registrant = s.kind == "self_billed" || s.doc.seller.as_ref().is_some_and(|p| p.vat_registered);
    if registrant && tax_document {
        let summary = !s.doc.input.credit() && !s.doc.period_is_reference && s.doc.input.flag(pint_ae::FLAG_SUMMARY);
        return Some(if summary { month_end(base) } else { base } + Duration::days(14));
    }
    let paid = s.doc.payments.iter().filter(|p| p.applied_with.is_none()).filter_map(|p| v::parse_date(&p.date)).min();
    let transaction = paid.map_or(base, |p| p.min(base));
    Some(if transaction < date!(2026 - 10 - 01) {
        transaction + Duration::days(14)
    } else {
        filings::business_days_after(h, transaction, 14)
    })
}

/// The days a tax invoice or tax credit note was issued after the VAT law's period (Decree-Law Art. 67(1), 62(2);
/// Executive Regulation Art. 59(13): a simplified one on the date of supply, a summary one 14 days after its month),
/// which Cabinet Decision 40/2017 Table 3 items 4-5 penalise with AED 2,500 a case. Not a debit note, an invoice that
/// is no tax invoice (only exempt or out-of-scope lines), a self-billed document or one of a company not registered.
pub fn issued_late(s: &Stored) -> Option<u32> {
    let registrant = s.doc.seller.as_ref().is_some_and(|p| p.vat_registered);
    let tax_document = matches!(s.doc.type_code.as_deref(), Some("380" | "381"));
    if !registrant || !tax_document || s.kind == "self_billed" || s.doc.input.debit_note.is_some() {
        return None;
    }
    let (issue, base) = (v::parse_date(&s.doc.input.issue_date)?, base_date(s)?);
    let due = if s.doc.input.credit() {
        base + Duration::days(14)
    } else if s.doc.b2c {
        base
    } else if s.doc.input.flag(pint_ae::FLAG_SUMMARY) {
        month_end(base) + Duration::days(14)
    } else {
        base + Duration::days(14)
    };
    u32::try_from((issue - due).whole_days()).ok().filter(|d| *d > 0)
}

/// One calendar month of penalties for e-invoices late (CD 173/2026 items 2-3), invoices and credit notes apart.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct MonthExposure {
    pub month: String,
    pub invoices: u32,
    pub invoices_aed: Decimal,
    pub credit_notes: u32,
    pub credit_notes_aed: Decimal,
}

/// AED 100 for each document, capped at AED 5,000 a calendar month for invoices and for credit notes: `late` is each
/// document's first late day and whether it is a credit note.
pub fn exposure(late: &[(Date, bool)]) -> Vec<MonthExposure> {
    let mut months: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
    for (d, credit) in late {
        let m = months.entry(format!("{:04}-{:02}", d.year(), u8::from(d.month()))).or_default();
        if *credit { m.1 += 1 } else { m.0 += 1 }
    }
    let amount = |n: u32| round2((Decimal::from(PER_DOCUMENT) * Decimal::from(n)).min(Decimal::from(MONTHLY_CAP)));
    months
        .into_iter()
        .map(|(month, (i, c))| MonthExposure {
            month,
            invoices: i,
            invoices_aed: amount(i),
            credit_notes: c,
            credit_notes_aed: amount(c),
        })
        .collect()
}

/// AED 250 for each day the provider was told late of a change, from the day after `due` to `until`, capped at AED
/// 5,000 a calendar month (CD 173/2026 item 4).
pub fn notice_exposure(due: Date, until: Date) -> Decimal {
    let (mut total, mut d) = (Decimal::ZERO, due + Duration::days(1));
    while d <= until {
        let end = month_end(d).min(until);
        let days = (end - d).whole_days() + 1;
        total += (Decimal::from(PER_DAY) * Decimal::from(days)).min(Decimal::from(MONTHLY_CAP));
        d = end + Duration::days(1);
    }
    round2(total)
}

/// What issuing records about the mandate (`invoices::issue_in_series`): why it is excluded (`excluded`: chosen on the
/// draft and checked, else as the invoice a note corrects (`inherited`: its reason, or `Some(None)` when that one was
/// sent voluntarily), else found here), the days it was issued late, and, when e-invoicing applies to it, the day it
/// must be transmitted by.
pub async fn on_issue(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &mut Stored,
    customer: &CustomerData,
    inherited: Option<Option<String>>,
) -> AppResult<()> {
    let p = saved_profile(st, ctx).await?;
    if p.phase == "b2c_only" && business_sale(&p, s) {
        return Err(reassess());
    }
    s.doc.pint_version = Some(crate::pint_ae::version(&p.pint_rules).into());
    let on = filings::tax_date(s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    s.doc.input.einvoice_excluded = match (s.doc.input.einvoice_excluded.clone(), inherited) {
        (Some(reason), _) => Some(check_exclusion(st, ctx, &p, s, customer, &reason, on).await?),
        // Not checked again: its window counts from the invoice it corrects (a credit note of 2029 for an intra-group
        // sale of 2028 stays out, as the sale did).
        (None, Some(Some(reason))) => Some(reason),
        // The note of an excluded transaction sent voluntarily is sent so too, and risks no penalty either (MD
        // 243/2025 Art. 4(3) as replaced by MD 197/2026).
        (None, Some(None)) => {
            s.doc.einvoice_voluntary = true;
            None
        }
        (None, None) if p.non_taxable(on) && !s.doc.b2c && s.kind != "self_billed" && !s.doc.input.agent() => {
            if day(&p.voluntary_from).is_some_and(|from| on >= from) {
                s.doc.einvoice_voluntary = true;
                None
            } else {
                Some("non_taxable_individual".into())
            }
        }
        (None, None) => found_exclusion(s, customer, on).map(str::to_string),
    };
    s.doc.issued_late_days = issued_late(s);
    set_deadline(st, ctx, s, &p, on).await
}

pub(crate) async fn elect_voluntary(st: &AppState, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    let p = saved_profile(st, ctx).await?;
    let on = filings::tax_date(s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    let relaxed = matches!(s.doc.excluded(), Some("non_taxable_individual" | "board_duties"));
    s.doc.einvoice_voluntary = true;
    // Complete what a relaxed issue left out only before the very first transmission.
    // Keep the issued VAT identities, group treatment, addresses and payment details.
    if relaxed && s.doc.einvoice.status == "not_sent" && s.doc.einvoice.attempts.is_empty() {
        let transfer = s.doc.input.payment_means == "30";
        if let Some(seller) = s.doc.seller.as_mut() {
            let no_iban = transfer && seller.bank.as_ref().is_none_or(|b| b.iban.is_none());
            if seller.tin.is_none() || no_iban {
                let current = ctx.profile(&st.db).await?;
                seller.tin = seller.tin.take().or(current.tin);
                if no_iban && current.bank.as_ref().is_some_and(|b| b.iban.is_some()) {
                    seller.bank = current.bank;
                }
            }
        }
        crate::items::take_hs_codes(st, ctx, &mut s.doc.input.lines).await?;
        if pint_ae::check(&s.doc).is_err()
            && let Some(customer) = s.doc.customer.as_mut()
        {
            let mut current = crate::customers::of_document(&st.db, ctx, customer.id).await?.data;
            current.discard_predefined();
            let buyer = &mut customer.data;
            if buyer.tin.is_none() {
                buyer.tin = current.tin;
            }
            if buyer.foreign_tax_id.is_none() {
                buyer.foreign_tax_id = current.foreign_tax_id;
            }
            if buyer.legal_id.is_none() || (buyer.legal_id == current.legal_id && buyer.legal_id_type.is_none()) {
                buyer.legal_id = current.legal_id;
                buyer.legal_id_type = current.legal_id_type;
                buyer.legal_id_authority = current.legal_id_authority;
                buyer.passport_country = current.passport_country;
            }
            if buyer.legal_name.is_none() {
                buyer.legal_name = current.legal_name;
            }
            if buyer.peppol_endpoint.is_none() && buyer.einvoicing_status.is_none() {
                buyer.peppol_endpoint = current.peppol_endpoint;
                buyer.einvoicing_status = current.einvoicing_status;
                buyer.einvoicing_from = current.einvoicing_from;
            }
        }
    }
    pint_ae::check(&s.doc).map_err(|e| completable(&s.doc.input.lines, e))?;
    set_deadline(st, ctx, s, &p, on).await
}

/// What `elect_voluntary` still misses: the fields as they are while entering them in the profile, the customer or the
/// line's item completes the document, else only a new one can be sent.
fn completable(lines: &[invoices::Line], e: AppError) -> AppError {
    let AppError::Validation(fields) = &e else { return e };
    let known = |f: &str| match f.strip_prefix("lines.").and_then(|f| f.strip_suffix(".hs_code")) {
        Some(i) => i.parse().ok().and_then(|i: usize| lines.get(i)).is_some_and(|l| l.item_id.is_some()),
        None => [
            "company.tin",
            "payment_means",
            "customer.tin",
            "customer.foreign_tax_id",
            "customer.legal_id",
            "customer.legal_id_type",
            "customer.legal_name",
        ]
        .contains(&f),
    };
    if fields.iter().all(|(f, _)| known(f)) {
        return e;
    }
    AppError::conflict(
        "reissue_required",
        "This issued invoice lacks details an e-invoice needs and cannot get them: credit and re-issue it, complete the \
         new draft and send that one",
    )
}

async fn set_deadline(st: &AppState, ctx: &CompanyCtx, s: &mut Stored, p: &Profile, on: Date) -> AppResult<()> {
    s.doc.einvoice_due = None;
    if !s.doc.b2c && s.imported.is_none() && s.doc.excluded().is_none() && on >= live_for(st, ctx, p, on, on).await? {
        let h = filings::holidays(&st.db, ctx.id).await?;
        s.doc.einvoice_due = deadline(s, &h).map(|d| d.to_string());
    }
    Ok(())
}

/// Every line an exempt financial service (Decree-Law Art. 46(1), Executive Regulation Art. 42).
fn financial_services(s: &Stored) -> bool {
    let lines = &s.doc.input.lines;
    !lines.is_empty() && lines.iter().all(|l| l.tax_category == "E" && l.exemption_code.as_deref() == Some("DL8.46.1"))
}

/// The exclusion a document has without anyone choosing it: only exempt financial services, or a sale to a member of
/// our Tax Group while that exclusion lasts.
fn found_exclusion(s: &Stored, customer: &CustomerData, on: Date) -> Option<&'static str> {
    if financial_services(s) {
        Some("financial_services")
    } else if customer.same_vat_group && tax_group_window(on) {
        Some("tax_group")
    } else {
        None
    }
}

/// An exclusion chosen on the draft, as far as the app can tell: a sovereign activity only of a Government Entity,
/// financial services only on exempt (DL8.46.1) or zero-rated (exported) lines, and the temporary ones within their
/// time (an airway bill 24 months from the company's go-live, a Tax Group until 31 December 2028).
async fn check_exclusion(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Profile,
    s: &Stored,
    customer: &CustomerData,
    reason: &str,
    on: Date,
) -> AppResult<String> {
    let field = |code: &'static str| Err(AppError::field("einvoice_excluded", code));
    match reason {
        "board_duties" | "non_taxable_individual" | "import_agent" => {
            // The consolidated decision dates MD 269 to 10 December. Art. 4 makes Gazette
            // publication decisive. Require confirmation it applied on this supply date.
            let input = &s.doc.input;
            if on < MD_269_ISSUED || s.kind == "self_billed" || input.agent() {
                return field("invalid");
            }
            if input.exclusion_evidence.as_deref().is_none_or(|e| e.trim().is_empty()) {
                return Err(AppError::field("exclusion_evidence", "required"));
            }
            let Some(seller) = s.doc.seller.as_ref() else { return field("invalid") };
            if reason == "import_agent" {
                if !seller.vat_registered {
                    return field("invalid");
                }
                let cleared =
                    day(&input.customs_cleared_on).ok_or_else(|| AppError::field("customs_cleared_on", "required"))?;
                if cleared > date!(2027 - 06 - 30) {
                    return field("expired");
                }
                if input.customs_value_aed.is_none() {
                    return Err(AppError::field("customs_value_aed", "required"));
                }
            } else if !natural_form(seller)
                || (reason == "non_taxable_individual" && (seller.vat_registered || !p.non_taxable(on)))
            {
                return field("invalid");
            }
        }
        "sovereign" if p.phase != "government" => return field("invalid"),
        "financial_services"
            if !s.doc.input.lines.iter().all(|l| {
                l.tax_category == "Z" || (l.tax_category == "E" && l.exemption_code.as_deref() == Some("DL8.46.1"))
            }) =>
        {
            return field("invalid");
        }
        "tax_group" if on > TAX_GROUP_UNTIL => return field("expired"),
        "tax_group" if !tax_group_window(on) || !customer.same_vat_group => return field("invalid"),
        "airway_bill" => {
            let live = scope(st, ctx).await?.1.mandatory_from;
            if live.is_some_and(|l| on >= crate::expenses::add_months(l, 24)) {
                return field("expired");
            }
        }
        _ => {}
    }
    Ok(reason.to_string())
}

// ---------------------------------------------------------------------------
// Worklist
// ---------------------------------------------------------------------------

/// The last day to transmit an e-invoice: the one set on issue, else its deadline now. A document issued while its
/// date was thought to be before the company's go-live (its Revenue entered later, or booked since) has none set, yet
/// e-invoicing applied to it all along.
fn transmit_by(s: &Stored, h: &Holidays) -> Option<Date> {
    day(&s.doc.einvoice_due).or_else(|| deadline(s, h))
}

/// Where an issued e-invoice stands (`None`: nothing to do): `refused` by the provider, `to_send` (not transmitted
/// through a live provider yet), `late` (either, past its deadline `due`), or `unconfirmed` (transmitted two days ago
/// or more and its report to the FTA not confirmed: MoF E-invoicing Guidelines App. 3 §15.3).
fn state(s: &Stored, due: Option<Date>, today: Date, now: OffsetDateTime) -> Option<&'static str> {
    let e = &s.doc.einvoice;
    if !e.sent() {
        return Some(if due.is_some_and(|d| d < today) {
            "late"
        } else if ["rejected", "failed"].contains(&e.status.as_str()) {
            "refused"
        } else {
            "to_send"
        });
    }
    if !e.handed_over() {
        return Some("refused"); // the FTA has it, the buyer's side refused it
    }
    let reported = e.reporting.as_ref().is_some_and(|r| ["reported", "not_required"].contains(&r.status.as_str()));
    // Sent with no time kept: by a version before it was, so long before now.
    (!reported && transmitted_at(s).is_none_or(|t| now - t >= Duration::hours(48))).then_some("unconfirmed")
}

/// When a document sent through the live provider went: its `sent_at`, else (recorded before that was kept) when it
/// was accepted, which it went before; `None` when neither was kept, or it is not sent.
fn transmitted_at(s: &Stored) -> Option<OffsetDateTime> {
    let e = &s.doc.einvoice;
    instant(&e.sent_at).or_else(|| instant(&e.accepted_at)).filter(|_| e.sent())
}

fn instant(t: &Option<String>) -> Option<OffsetDateTime> {
    t.as_deref().and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
}

/// The first late day of a document the mandate penalises, if it was or is late: transmitted after its deadline
/// `due`, or still not transmitted after it. One sent without the time kept (by an earlier version) is not shown
/// late: nothing says it was.
fn late_since(s: &Stored, due: Option<Date>, today: Date) -> Option<Date> {
    let due = due?;
    let e = &s.doc.einvoice;
    let late = if e.sent() {
        instant(&e.sent_at).is_some_and(|t| t.to_offset(time::macros::offset!(+4)).date() > due)
    } else {
        today > due
    };
    late.then(|| due + Duration::days(1))
}

/// The issued documents e-invoicing applies to: not to a consumer, not brought over from another app, not excluded
/// (unless sent voluntarily), dated on or after `live_from`.
pub fn einvoices<'a>(docs: impl IntoIterator<Item = &'a Stored>, live_from: Date) -> impl Iterator<Item = &'a Stored> {
    docs.into_iter().filter(move |s| {
        s.issued()
            && !s.doc.b2c
            && s.imported.is_none()
            && s.doc.excluded().is_none()
            && s.doc.raised_by_buyer.is_none() // the customer that raised it transmits it
            && filings::tax_date(s).is_some_and(|d| d >= live_from)
    })
}

async fn worklist(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(worklist_data(&st, &ctx).await?))
}

/// What is left to do about the company's e-invoices (the invoices list, the dashboard): counts by state, the
/// documents, and the penalties at stake. Self-billed documents count for a member who reaches purchases.
pub async fn worklist_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (_, scope) = scope(st, ctx).await?;
    let mut docs = invoices::load_all(st, ctx).await?;
    if ctx.reaches(crate::access::Area::Purchases, false) {
        docs.extend(invoices::load_self_billed(st, ctx).await?);
    }
    let h = filings::holidays(&st.db, ctx.id).await?;
    Ok(summarize(&docs, &scope, &h, invoices::today(), OffsetDateTime::now_utc()))
}

fn summarize(docs: &[Stored], scope: &Scope, h: &Holidays, today: Date, now: OffsetDateTime) -> Value {
    let mut counts = json!({ "to_send": 0, "late": 0, "refused": 0, "unconfirmed": 0 });
    let mut list = Vec::new();
    let mut late = Vec::new();
    for s in einvoices(docs, scope.live_from.unwrap_or(Date::MAX)) {
        let due = transmit_by(s, h);
        if let Some(state) = state(s, due, today, now) {
            counts[state] = json!(counts[state].as_u64().unwrap_or_default() + 1);
            list.push(json!({ "id": s.id, "kind": s.kind, "number": s.number, "issue_date": s.doc.input.issue_date,
                              "einvoice_due": due.map(|d| d.to_string()), "einvoice_status": s.doc.einvoice.status,
                              "state": state }));
        }
        // Penalties apply from the mandatory date only, never to voluntary e-invoicing, nor to an excluded
        // transaction sent voluntarily (MD 243/2025 Art. 4(3) as replaced by MD 197/2026).
        let mandatory = !s.doc.einvoice_voluntary
            && scope.mandatory_from.is_some_and(|m| filings::tax_date(s).is_some_and(|d| d >= m));
        if let Some(since) = late_since(s, due, today).filter(|_| mandatory) {
            late.push((since, s.doc.input.credit()));
        }
    }
    let months = exposure(&late);
    let total: Decimal = months.iter().map(|m| m.invoices_aed + m.credit_notes_aed).sum();
    json!({
        "phase": scope.phase, "live_from": scope.live_from.map(|d| d.to_string()),
        "mandatory_from": scope.mandatory_from.map(|d| d.to_string()),
        "counts": counts, "documents": list, "exposure": { "total_aed": round2(total), "months": months },
    })
}

// ---------------------------------------------------------------------------
// Changes of registered data
// ---------------------------------------------------------------------------

/// The company profile's data registered with the FTA (TPL Executive Regulation Art. 6(4): name, address, email,
/// licence and legal form; the registrations themselves and the VAT group, Guidelines §13.5).
fn registered(old: &CompanyProfile, new: &CompanyProfile) -> Vec<String> {
    let mut out = Vec::new();
    let mut diff = |name: &str, changed: bool| {
        if changed {
            out.push(name.to_string());
        }
    };
    diff("legal_name", old.legal_name != new.legal_name || old.legal_name_ar != new.legal_name_ar);
    diff("legal_form", old.legal_form != new.legal_form);
    diff(
        "licence",
        (&old.legal_id_type, &old.legal_id, &old.legal_id_authority)
            != (&new.legal_id_type, &new.legal_id, &new.legal_id_authority),
    );
    diff("address", old.address != new.address);
    diff("email", old.email != new.email);
    diff("trn", old.trn != new.trn || old.vat_registered != new.vat_registered);
    diff("tin", old.tin != new.tin || old.ct_trn != new.ct_trn);
    diff("vat_group", old.vat_group != new.vat_group);
    out
}

/// Records a change of registered data when the company profile is saved (`company::update`, in its transaction): a
/// company registered with the FTA before the change (a TRN or TIN) gets a record to report it; identifiers entered
/// here for the first time are no change to report.
pub async fn on_profile_saved(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    old: &CompanyProfile,
    new: &CompanyProfile,
) -> AppResult<()> {
    let fields = registered(old, new);
    let known = old.trn.is_some() || old.tin.is_some();
    if fields.is_empty() || !known {
        return Ok(());
    }
    let today = invoices::today().to_string();
    change(tx, ctx, |p| {
        p.changes.push(DataChange { id: Uuid::now_v7(), changed_on: today, fields, ..Default::default() });
        // Only the latest records are kept.
        let extra = p.changes.len().saturating_sub(50);
        p.changes.drain(..extra);
        Ok(())
    })
    .await?;
    Ok(())
}

/// A change's deadlines: the FTA's (20 Business Days from the change), and once the FTA confirmed it the provider's (5
/// Business Days from then), with the penalty the provider's risks when it passed: for the days from the company's
/// `mandatory` date on (voluntary e-invoicing is not penalised), none for a company the mandate does not reach.
fn change_json(c: &DataChange, h: &Holidays, today: Date, mandatory: Option<Date>) -> Value {
    let fta_due = v::parse_date(&c.changed_on).map(|d| filings::business_days_after(h, d, 20));
    let asp_due = day(&c.fta_confirmed_on).map(|d| filings::business_days_after(h, d, 5));
    let until = day(&c.asp_notified_on).unwrap_or(today);
    let exposure = asp_due
        .zip(mandatory)
        .filter(|(d, _)| until > *d)
        .map(|(d, m)| notice_exposure(d.max(m - Duration::days(1)), until));
    let text = |d: Option<Date>| d.map(|d| d.to_string());
    json!({ "id": c.id, "changed_on": c.changed_on, "fields": c.fields, "fta_confirmed_on": c.fta_confirmed_on,
            "asp_notified_on": c.asp_notified_on, "evidence": c.evidence, "fta_due": text(fta_due), "asp_due": text(asp_due),
            "open": c.asp_notified_on.is_none(), "exposure_aed": exposure })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChangeIn {
    fta_confirmed_on: Option<String>,
    asp_notified_on: Option<String>,
    evidence: Option<String>,
}

/// Owner or admin: the day the FTA confirmed the change, and the day (and how) the provider was told.
async fn put_change(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ChangeIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    for (field, value) in [("fta_confirmed_on", &req.fta_confirmed_on), ("asp_notified_on", &req.asp_notified_on)] {
        let parsed = day(value);
        if value.is_some() && parsed.is_none() {
            e.add(field, "invalid_date");
        } else if parsed.is_some_and(|d| d > invoices::today()) {
            e.add(field, "out_of_range");
        }
    }
    e.opt_text("evidence", &req.evidence, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let p = change(&mut tx, &ctx, |p| {
        p.changes.iter_mut().find(|c| c.id == id).ok_or_else(AppError::not_found)?.update(req)
    })
    .await?;
    tx.commit().await?;
    let c = p.changes.iter().find(|c| c.id == id).expect("just changed");
    let notified = c.asp_notified_on.is_some();
    ctx.audit(&st.db, "einvoicing.data_change_updated", json!({ "change_id": id, "asp_notified": notified })).await;
    let h = filings::holidays(&st.db, ctx.id).await?;
    let revenue = if p.phase == "auto" { Some(recent_revenue(&st, &ctx, &p).await?) } else { None };
    Ok(Json(change_json(c, &h, invoices::today(), decide(&p, revenue).mandatory_from)))
}

impl DataChange {
    /// The dates and evidence given (absent: kept as they are), in their order: the FTA confirms the change on or
    /// after it, and the provider is told on or after that, whichever of the two a request moves.
    fn update(&mut self, req: ChangeIn) -> AppResult<()> {
        let fta = day(&req.fta_confirmed_on).or(day(&self.fta_confirmed_on));
        let asp = day(&req.asp_notified_on).or(day(&self.asp_notified_on));
        if fta.zip(v::parse_date(&self.changed_on)).is_some_and(|(f, c)| f < c) {
            return Err(AppError::field("fta_confirmed_on", "out_of_range"));
        }
        if asp.is_some_and(|n| fta.is_none_or(|f| n < f)) {
            let moved = if req.asp_notified_on.is_some() { "asp_notified_on" } else { "fta_confirmed_on" };
            return Err(AppError::field(moved, "out_of_range"));
        }
        (self.fta_confirmed_on, self.asp_notified_on, self.evidence) = (
            req.fta_confirmed_on.or(self.fta_confirmed_on.take()),
            req.asp_notified_on.or(self.asp_notified_on.take()),
            req.evidence.or(self.evidence.take()),
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Profile, readiness and notices
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/einvoicing/profile", get(get_profile).put(put_profile))
        .route("/api/companies/{cid}/einvoicing/readiness", get(readiness))
        .route("/api/companies/{cid}/einvoicing/changes/{id}", put(put_change))
        .route("/api/companies/{cid}/einvoices/worklist", get(worklist))
}

async fn profile_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (p, mut scope) = scope(st, ctx).await?;
    // The income in the books is the accounting area's (the phase and its dates are not).
    if !ctx.reaches(crate::access::Area::Accounting, false) {
        scope.revenue = scope.revenue.filter(|r| r.source == "entered");
    }
    let (h, today) = (filings::holidays(&st.db, ctx.id).await?, invoices::today());
    let mut out = json!(p);
    let changes: Vec<Value> = p.changes.iter().rev().map(|c| change_json(c, &h, today, scope.mandatory_from)).collect();
    out["changes"] = json!(changes);
    let versions: serde_json::Map<String, Value> =
        crate::pint_ae::VERSIONS.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    Ok(json!({ "profile": out, "scope": scope, "threshold_aed": THRESHOLD, "pint_versions": versions }))
}

async fn get_profile(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(profile_json(&st, &ctx).await?))
}

/// Owner or admin. The recorded changes of registered data stay as they are (`PUT …/changes/{id}`).
async fn put_profile(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut new): Input<Profile>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    new.normalize();
    new.validate()?;
    if new.non_taxable_from.is_some() {
        let seller = ctx.profile(&st.db).await?;
        if !natural_form(&seller) || (seller.vat_registered && new.non_taxable(invoices::today())) {
            return Err(AppError::field("non_taxable_from", "invalid"));
        }
    }
    // Hold off issuance until a retail-only claim has been checked and saved.
    let mut tx = if new.phase == "b2c_only" {
        let mut tx = ctx.begin_exclusive(&st.db).await?;
        if contradicts(&new, &invoices::load_kinds(&mut *tx, &ctx, false).await?) {
            return Err(reassess());
        }
        tx
    } else {
        ctx.begin(&st.db).await?
    };
    let saved = change(&mut tx, &ctx, |p| {
        *p = Profile { changes: std::mem::take(&mut p.changes), ..new };
        Ok(())
    })
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "einvoicing.profile_updated",
        json!({ "phase": saved.phase, "voluntary": saved.voluntary_from.is_some(), "pint_rules": saved.pint_rules }),
    )
    .await;
    Ok(Json(profile_json(&st, &ctx).await?))
}

/// What the company still needs before it goes live (MoF E-invoicing Guidelines App. 2): the onboarding steps it
/// recorded, and the master data e-invoices need: the company's own identifiers, business customers' TIN, legal
/// registration and emirate, goods' HS codes and units of the UN/ECE Recommendation 20 list.
async fn readiness(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let (p, scope) = scope(&st, &ctx).await?;
    let company = ctx.profile(&st.db).await?;
    let asp = crate::company::load_asp(&st, &ctx).await?;
    let live_provider = asp.provider != "none" && crate::asp::environment(&asp) == "live";
    // A VAT group member whose TIN is its (the group's) VAT TRN's, with no Corporate Tax TRN of its own: the
    // representative's identifier, most likely (MoF Mandatory Fields v1.1 §2). A recorded registration names the
    // group's TRN and refused that TIN already (`vat_group::put`).
    let group_tin = company.vat_group
        && company.ct_trn.is_none()
        && company.tin.is_some()
        && company.tin.as_deref() == company.trn.as_deref().and_then(|t| t.get(..10))
        && crate::vat_group::load(&st, &ctx).await?.is_none();
    let tin_ok = company.tin.is_some() && !group_tin;
    // Books without any income in that year most likely do not hold it (the company moved here later): the phase is
    // known once its Revenue is entered.
    let books_empty = scope.revenue.as_ref().is_some_and(|r| r.source != "entered" && r.amount_aed.is_zero());
    let checklist = json!([
        { "item": "phase_known", "done": (scope.mandatory_from.is_some() && !books_empty) || matches!(scope.phase, "b2c_only" | "non_taxable_individual") },
        { "item": "asp_appointed", "done": p.asp_appointed_on.is_some() },
        { "item": "tin", "done": tin_ok },
        { "item": "emaratax_onboarded", "done": p.emaratax_onboarded_on.is_some() },
        { "item": "participant_confirmed", "done": p.participant_confirmed },
        { "item": "provider_connected", "done": live_provider },
        { "item": "receiving", "done": live_provider && asp.fetch_inbound },
    ]);
    let mut own = Vec::new();
    if !tin_ok {
        own.push("tin");
    }
    if company.vat_registered && company.trn.is_none() {
        own.push("trn");
    }
    if company.legal_id.trim().is_empty() || (company.legal_id_type == "TL" && company.legal_id_authority.is_none()) {
        own.push("legal_id");
    }
    let customers: Vec<Value> = if ctx.reaches(crate::access::Area::Sales, false) {
        crate::customers::load_all(&st.db, &ctx)
            .await?
            .iter()
            .filter_map(|c| {
                let d = &c.data;
                let uae = d.address.country == "AE";
                let abroad = !uae || d.einvoicing_status.as_deref() == Some("not_subject");
                let mut missing = Vec::new();
                if d.kind == "individual" {
                    return None; // a consumer gets no e-invoice
                }
                // One outside the UAE e-invoicing framework is still named by its TIN, TRN or Emirates ID (ibr-135-ae).
                let named = d.trn.is_some() || d.foreign_tax_id.is_some() || d.legal_id_type.as_deref() == Some("EID");
                if uae && d.tin.is_none() && (!abroad || !named) {
                    missing.push("tin");
                }
                if !abroad && (d.legal_id.is_none() || d.legal_id_type.is_none()) {
                    missing.push("legal_id");
                }
                if uae && d.address.emirate.is_none() {
                    missing.push("emirate");
                }
                (!missing.is_empty()).then(|| json!({ "id": c.id, "name": d.name, "missing": missing }))
            })
            .collect()
    } else {
        Vec::new()
    };
    let items: Vec<Value> = if ctx.reaches(crate::access::Area::Sales, false) {
        crate::items::load_items(&st, &ctx)
            .await?
            .iter()
            .filter(|i| !i.data.archived)
            .filter_map(|i| {
                let mut missing = Vec::new();
                if i.data.item_type != "S" && i.data.hs_code.is_none() {
                    missing.push("hs_code");
                }
                // Asked of services only by PINT AE 1.0.4 (`pint_ae::check_legacy`).
                if p.pint_rules == "legacy" && i.data.item_type != "G" && i.data.service_code.is_none() {
                    missing.push("service_code");
                }
                if !v::is_unit(&i.data.unit_code) {
                    missing.push("unit");
                }
                (!missing.is_empty()).then(|| json!({ "id": i.id, "name": i.data.name, "missing": missing }))
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(Json(json!({ "checklist": checklist, "company": own, "customers": customers, "items": items })))
}

/// The provider and go-live dates of the company's phase still ahead on `today`, the provider's until it is appointed:
/// the dashboard's notices and the reminder emails. The provider's notice says whose date it is (MD 244/2025 Art.
/// 5(1)(a)-(c) as amended by MD 66/2026); the second phase keeps the original code.
fn deadlines(p: &Profile, s: &Scope, today: Date) -> Vec<(&'static str, Date)> {
    let mut out = Vec::new();
    if let Some(by) = s.asp_by.filter(|by| today <= *by && p.asp_appointed_on.is_none()) {
        let code = match s.phase {
            "large" => "einvoicing_asp_deadline_large",
            "government" => "einvoicing_asp_deadline_government",
            _ => "einvoicing_asp_deadline",
        };
        out.push((code, by));
    }
    out.extend(s.mandatory_from.filter(|d| today <= *d).map(|d| ("einvoicing_golive", d)));
    out
}

/// The reminder due `today` for a date: 90, 30 and 7 days before it, each stage once (`automate`).
fn stage(due: Date, today: Date) -> Option<&'static str> {
    let left = (due - today).whole_days();
    [(7, "due_7"), (30, "due_30"), (90, "due_90")].into_iter().find(|(t, _)| (0..=*t).contains(&left)).map(|(_, s)| s)
}

/// Emails owners and admins of the provider and go-live dates ahead (`deadlines`) 90, 30 and 7 days before each, once
/// per stage (`reminder_log`), unless the company turned reminders off (Settings → Tax). Runs in `automation/run`:
/// the profile is sealed.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let today = filings::today();
    let on: bool =
        sqlx::query_scalar("SELECT reminders FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    if st.mailer.is_none() || !on || today > date!(2027 - 10 - 01) {
        return Ok(json!({ "sent": 0 }));
    }
    let p = load(st, ctx).await?;
    if p.phase == "b2c_only" {
        return Ok(json!({ "sent": 0 }));
    }
    let s = decide(&p, if p.phase == "auto" { Some(recent_revenue(st, ctx, &p).await?) } else { None });
    let mut sent = 0;
    for (code, due) in deadlines(&p, &s, today) {
        let Some(stage) = stage(due, today) else { continue };
        let link = format!("{}/c/{}/settings?tab=einvoicing", st.cfg.public_url, ctx.id);
        let (subject, body) = crate::mail::einvoicing_deadline(code, &due.to_string(), &link);
        if !crate::mail::send_tax_reminder(st, ctx.id, code, due, stage, false, (subject, body)).await? {
            continue;
        }
        ctx.audit(&st.db, "einvoicing.reminder_sent", json!({ "kind": code, "date": due.to_string(), "stage": stage }))
            .await;
        sent += 1;
    }
    Ok(json!({ "sent": sent }))
}

/// The dashboard's e-invoicing notices (`filings::overview_data`): the provider and go-live dates until they pass,
/// for a company subject to the mandate; and each change of registered data to report, with its deadline.
pub async fn notices(st: &AppState, ctx: &CompanyCtx, today: Date) -> AppResult<Vec<Value>> {
    let p = load(st, ctx).await?;
    let mut out = Vec::new();
    // The last of these dates is a Government Entity's go-live: past it, the phase is not read at all.
    if today <= date!(2027 - 10 - 01) && p.phase != "b2c_only" {
        let s = decide(&p, if p.phase == "auto" { Some(recent_revenue(st, ctx, &p).await?) } else { None });
        for (code, d) in deadlines(&p, &s, today) {
            out.push(json!({ "code": code, "date": d.to_string() }));
        }
    }
    let open: Vec<&DataChange> = p.changes.iter().filter(|c| c.asp_notified_on.is_none()).collect();
    if !open.is_empty() {
        let h = filings::holidays(&st.db, ctx.id).await?;
        for c in open {
            let v = change_json(c, &h, today, None);
            let (code, due) = match c.fta_confirmed_on {
                None => ("einvoicing_fta_update", &v["fta_due"]),
                // Only consumers as customers: not subject, so no provider to tell (MD 244/2025 Art. 5(2)).
                Some(_) if p.phase == "b2c_only" || p.non_taxable(today) => continue,
                Some(_) => ("einvoicing_asp_update", &v["asp_due"]),
            };
            out.push(json!({ "code": code, "date": due, "tone": "warn" }));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoices::{CreditNoteRef, InvoiceDoc, InvoiceInput, Payment};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn revenue(amount: &str) -> Option<Revenue> {
        Some(Revenue { amount_aed: d(amount), from: None, to: date!(2025 - 12 - 31), source: "books" })
    }

    #[test]
    fn the_phase_follows_revenue_and_kind() {
        let auto = Profile::default();
        let large = decide(&auto, revenue("50000000.00"));
        assert_eq!(
            (large.phase, large.asp_by, large.mandatory_from),
            ("large", Some(date!(2026 - 10 - 30)), Some(date!(2027 - 01 - 01)))
        );
        let standard = decide(&auto, revenue("49999999.99"));
        assert_eq!(
            (standard.phase, standard.asp_by, standard.live_from),
            ("standard", Some(date!(2027 - 03 - 31)), Some(date!(2027 - 07 - 01)))
        );
        let gov = decide(&Profile { phase: "government".into(), ..Default::default() }, None);
        assert_eq!((gov.phase, gov.mandatory_from), ("government", Some(date!(2027 - 10 - 01))));
        let b2c = decide(&Profile { phase: "b2c_only".into(), ..Default::default() }, None);
        assert_eq!((b2c.phase, b2c.mandatory_from, b2c.live_from), ("b2c_only", None, None));
        // Voluntary adoption starts the checks early; the mandatory date (and penalties) stay.
        let early = Profile { voluntary_from: Some("2026-09-01".into()), ..Default::default() };
        let s = decide(&early, revenue("10000000"));
        assert_eq!((s.live_from, s.mandatory_from), (Some(date!(2026 - 09 - 01)), Some(date!(2027 - 07 - 01))));
    }

    /// The provider's notice and email name the phase whose date it is; each date is reminded of 90, 30 and 7 days
    /// before, and nothing after it.
    #[test]
    fn deadlines_name_the_phase_and_remind_in_stages() {
        let gov = Profile { phase: "government".into(), ..Default::default() };
        let today = date!(2026 - 12 - 15);
        assert_eq!(
            deadlines(&gov, &decide(&gov, None), today),
            [
                ("einvoicing_asp_deadline_government", date!(2027 - 03 - 31)),
                ("einvoicing_golive", date!(2027 - 10 - 01))
            ]
        );
        let auto = Profile::default();
        let standard = decide(&auto, revenue("49999999.99"));
        assert_eq!(deadlines(&auto, &standard, today)[0], ("einvoicing_asp_deadline", date!(2027 - 03 - 31)));
        let large = decide(&auto, revenue("50000000.00"));
        assert_eq!(
            deadlines(&auto, &large, date!(2026 - 10 - 30)),
            [("einvoicing_asp_deadline_large", date!(2026 - 10 - 30)), ("einvoicing_golive", date!(2027 - 01 - 01))]
        );
        assert_eq!(deadlines(&auto, &large, date!(2026 - 10 - 31)), [("einvoicing_golive", date!(2027 - 01 - 01))]);
        let appointed = Profile { asp_appointed_on: Some("2026-12-01".into()), ..gov.clone() };
        assert_eq!(
            deadlines(&appointed, &decide(&appointed, None), today),
            [("einvoicing_golive", date!(2027 - 10 - 01))]
        );

        let due = date!(2027 - 03 - 31);
        let on = |d: Date| stage(due, d);
        assert_eq!(on(due - Duration::days(91)), None);
        assert_eq!(on(due - Duration::days(90)), Some("due_90"));
        assert_eq!(on(due - Duration::days(31)), Some("due_90"));
        assert_eq!(on(due - Duration::days(30)), Some("due_30"));
        assert_eq!(on(due - Duration::days(8)), Some("due_30"));
        assert_eq!(on(due - Duration::days(7)), Some("due_7"));
        assert_eq!(on(due), Some("due_7"));
        assert_eq!(on(due + Duration::days(1)), None);
    }

    #[test]
    fn the_decisive_period_is_the_last_year_ended_by_the_appointment_date() {
        assert_eq!(decisive_period(12, None), (date!(2025 - 01 - 01), date!(2025 - 12 - 31), "books"));
        assert_eq!(decisive_period(6, None), (date!(2025 - 07 - 01), date!(2026 - 06 - 30), "books"));
        // A first period of 18 months that ended in 2025 is the period.
        let first = Some((date!(2024 - 07 - 01), date!(2025 - 12 - 31)));
        assert_eq!(decisive_period(12, first), (date!(2024 - 07 - 01), date!(2025 - 12 - 31), "books"));
        // A first period that ended that very day is the most recent one, not a year before the company existed.
        let ended = Some((date!(2025 - 06 - 01), date!(2026 - 10 - 30)));
        assert_eq!(decisive_period(10, ended), (date!(2025 - 06 - 01), date!(2026 - 10 - 30), "books"));
        // A first period still running then: the 12 months to that day.
        let young = Some((date!(2026 - 03 - 01), date!(2027 - 02 - 28)));
        assert_eq!(decisive_period(2, young), (date!(2025 - 10 - 31), date!(2026 - 10 - 30), "books_12_months"));
    }

    fn doc(kind: &str, issue: &str, supply: Option<&str>, registered: bool) -> Stored {
        let seller = CompanyProfile { vat_registered: registered, ..Default::default() };
        Stored {
            id: Uuid::nil(),
            kind: kind.into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            doc: InvoiceDoc {
                input: InvoiceInput {
                    kind: kind.into(),
                    issue_date: issue.into(),
                    supply_date: supply.map(str::to_string),
                    ..Default::default()
                },
                seller: Some(Box::new(seller)),
                type_code: Some(if kind == "credit_note" { "381" } else { "380" }.into()),
                ..Default::default()
            },
            imported: None,
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
        }
    }

    #[test]
    fn deadlines_follow_the_vat_timeline_or_business_days() {
        let h = Holidays::of([date!(2027 - 03 - 25)]);
        // A registrant: 14 days from the date of supply.
        let inv = doc("invoice", "2027-02-10", Some("2027-02-01"), true);
        assert_eq!(deadline(&inv, &h), Some(date!(2027 - 02 - 15)));
        // A summary invoice: 14 days after the month of supply.
        let mut summary = doc("invoice", "2027-02-03", Some("2027-01-20"), true);
        summary.doc.input.transaction_flags = "00010000".into();
        assert_eq!(deadline(&summary, &h), Some(date!(2027 - 02 - 14)));
        // A credit note: 14 days from its event, else its own date.
        let mut cn = doc("credit_note", "2027-04-16", None, true);
        cn.doc.input.credit_note = Some(CreditNoteRef {
            reason_code: "DL8.61.1.C".into(),
            event_date: Some("2027-04-01".into()),
            ..Default::default()
        });
        assert_eq!(deadline(&cn, &h), Some(date!(2027 - 04 - 15)));
        // A company not registered: 14 Business Days from Thursday 18 March 2027, past two weekends and a holiday.
        let unregistered = doc("invoice", "2027-03-18", None, false);
        assert_eq!(deadline(&unregistered, &h), Some(date!(2027 - 04 - 08)));
        assert_eq!(deadline(&unregistered, &Holidays::default()), Some(date!(2027 - 04 - 07)));
        // Paid before the transaction: the payment is the Date of Business Transaction.
        let mut paid = unregistered.clone_for_test();
        paid.doc.payments.push(Payment { date: "2027-03-16".into(), ..Default::default() });
        assert_eq!(deadline(&paid, &Holidays::default()), Some(date!(2027 - 04 - 05)));
        // A registrant's invoice that is no tax invoice (only exempt lines, 480) or its credit note (81): Business
        // Days too, as the VAT law sets no timeline for it.
        let mut exempt = doc("invoice", "2027-03-18", None, true);
        exempt.doc.type_code = Some("480".into());
        assert_eq!(deadline(&exempt, &h), Some(date!(2027 - 04 - 08)));
        exempt.doc.type_code = Some("380".into());
        assert_eq!(deadline(&exempt, &h), Some(date!(2027 - 04 - 01)));
        // Before 1 October 2026 (MD 197/2026) the 14 days were calendar days.
        let early = doc("invoice", "2026-09-30", None, false);
        assert_eq!(deadline(&early, &h), Some(date!(2026 - 10 - 14)));
        let first = doc("invoice", "2026-10-01", None, false);
        assert_eq!(deadline(&first, &Holidays::default()), Some(date!(2026 - 10 - 21)));
    }

    impl Stored {
        fn clone_for_test(&self) -> Stored {
            Stored {
                id: self.id,
                kind: self.kind.clone(),
                status: self.status.clone(),
                number: self.number.clone(),
                doc: self.doc.clone(),
                imported: self.imported,
                created_at: self.created_at,
                updated_at: self.updated_at,
            }
        }
    }

    #[test]
    fn a_sale_billed_after_filing_is_due_from_supply() {
        let mut sale = doc("invoice", "2026-07-21", None, true);
        sale.doc.supply_dropped = Some("2026-06-28".into());
        sale.doc.period_is_reference = true;
        assert_eq!(deadline(&sale, &Holidays::default()), Some(date!(2026 - 07 - 12)));
        assert_eq!(issued_late(&sale), Some(9));
        sale.doc.replaces = Some(Uuid::nil());
        assert_eq!(issued_late(&sale), None);
    }

    #[test]
    fn issued_late_counts_days_past_the_vat_period() {
        assert_eq!(issued_late(&doc("invoice", "2027-02-15", Some("2027-02-01"), true)), None, "on the 14th day");
        assert_eq!(issued_late(&doc("invoice", "2027-02-16", Some("2027-02-01"), true)), Some(1));
        // An invoice that replaces one of that supply keeps its day and is not late: 14 days from its own.
        let mut again = doc("invoice", "2027-12-28", Some("2027-10-10"), true);
        assert_eq!(issued_late(&again), Some(65));
        again.doc.replaces = Some(Uuid::nil());
        assert_eq!(issued_late(&again), None);
        assert_eq!(deadline(&again, &Holidays::default()), Some(date!(2028 - 01 - 11)));
        assert_eq!(issued_late(&doc("invoice", "2026-11-15", Some("2026-11-01"), true)), None);
        assert_eq!(issued_late(&doc("invoice", "2026-11-16", Some("2026-11-01"), true)), Some(1));
        // A consumer's simplified tax invoice is due on the date of supply.
        let mut b2c = doc("invoice", "2026-11-02", Some("2026-11-01"), true);
        b2c.doc.b2c = true;
        assert_eq!(issued_late(&b2c), Some(1));
        let mut cn = doc("credit_note", "2026-11-16", None, true);
        cn.doc.input.credit_note = Some(CreditNoteRef {
            reason_code: "DL8.61.1.A".into(),
            event_date: Some("2026-11-01".into()),
            ..Default::default()
        });
        assert_eq!(issued_late(&cn), Some(1));
        let mut on_time = cn.clone_for_test();
        on_time.doc.input.credit_note.as_mut().unwrap().event_date = Some("2026-11-02".into());
        assert_eq!(issued_late(&on_time), None);
        // Not registered, or not a tax invoice: no such period.
        assert_eq!(issued_late(&doc("invoice", "2026-12-30", Some("2026-11-01"), false)), None);
        let mut exempt = doc("invoice", "2026-12-30", Some("2026-11-01"), true);
        exempt.doc.type_code = Some("480".into());
        assert_eq!(issued_late(&exempt), None);
    }

    #[test]
    fn penalties_are_capped_per_month_and_kind() {
        let march = date!(2027 - 03 - 16);
        assert_eq!(exposure(&[(march, false)])[0].invoices_aed, d("100.00"));
        let sixty: Vec<(Date, bool)> = (0..60).map(|_| (march, false)).collect();
        let m = &exposure(&sixty)[0];
        assert_eq!((m.invoices, m.invoices_aed, m.credit_notes_aed), (60, d("5000.00"), d("0.00")));
        let mut both: Vec<(Date, bool)> = (0..70).map(|_| (march, false)).collect();
        both.extend([(march, true), (date!(2027 - 04 - 01), false)]);
        let months = exposure(&both);
        assert_eq!(months.len(), 2);
        assert_eq!((months[0].invoices_aed, months[0].credit_notes_aed), (d("5000.00"), d("100.00")));
        assert_eq!(months[1].month, "2027-04");
        // AED 250 a day for a late notice to the provider, at most 5,000 a calendar month.
        assert_eq!(notice_exposure(date!(2027 - 03 - 25), date!(2027 - 03 - 25)), d("0.00"));
        assert_eq!(notice_exposure(date!(2027 - 03 - 25), date!(2027 - 03 - 27)), d("500.00"));
        assert_eq!(notice_exposure(date!(2027 - 03 - 01), date!(2027 - 04 - 02)), d("5500.00"));
    }

    fn sent(s: &mut Stored, at: &str) {
        s.doc.einvoice = crate::invoices::EInvoiceState {
            status: "accepted".into(),
            asp_ref: Some("A-1".into()),
            environment: Some("live".into()),
            sent_at: Some(at.into()),
            ..Default::default()
        };
    }

    #[test]
    fn the_worklist_counts_late_documents_and_penalties_from_the_mandatory_date() {
        let large = decide(&Profile::default(), revenue("60000000"));
        let due = |kind: &str| {
            let mut s = doc(kind, "2027-03-01", None, true);
            s.doc.einvoice_due = Some("2027-03-15".into());
            s
        };
        let mut docs: Vec<Stored> = (0..60).map(|_| due("invoice")).collect();
        let mut on_time = due("invoice");
        sent(&mut on_time, "2027-03-01T10:00:00Z");
        let mut sent_late = due("invoice");
        sent(&mut sent_late, "2027-03-20T08:00:00Z");
        let mut credit = due("credit_note");
        credit.doc.input.credit_note = Some(CreditNoteRef { reason_code: "DL8.61.1.C".into(), ..Default::default() });
        let mut excluded = due("invoice");
        excluded.doc.input.einvoice_excluded = Some("tax_group".into());
        docs.extend([on_time, sent_late, credit, excluded]);
        let now =
            OffsetDateTime::parse("2027-04-01T08:00:00Z", &time::format_description::well_known::Rfc3339).unwrap();
        let h = Holidays::default();
        let w = summarize(&docs, &large, &h, date!(2027 - 04 - 01), now);
        assert_eq!(w["counts"]["late"], 61, "{w}");
        let march = &w["exposure"]["months"][0];
        assert_eq!((march["month"].as_str(), march["invoices"].as_u64()), (Some("2027-03"), Some(61)));
        assert_eq!(
            (march["invoices_aed"].as_str(), march["credit_notes_aed"].as_str()),
            (Some("5000.00"), Some("100.00"))
        );
        assert_eq!(w["exposure"]["total_aed"], "5100.00");
        // On 16 March one document unsent is AED 100; sent the day it was issued, none.
        let w = summarize(&docs[..1], &large, &h, date!(2027 - 03 - 16), now);
        assert_eq!(w["exposure"]["total_aed"], "100.00");
        let w = summarize(&docs[60..61], &large, &h, date!(2027 - 03 - 16), now);
        assert_eq!((w["exposure"]["total_aed"].as_str(), w["counts"]["late"].as_u64()), (Some("0.00"), Some(0)));
        // A voluntary adopter's late document before its mandatory date: on the list, no penalty.
        let voluntary = Profile { voluntary_from: Some("2026-07-01".into()), ..Default::default() };
        let scope = decide(&voluntary, revenue("1000"));
        let mut early = doc("invoice", "2026-10-01", None, true);
        early.doc.einvoice_due = Some("2026-10-15".into());
        let w = summarize(&[early], &scope, &h, date!(2026 - 12 - 14), now);
        assert_eq!((w["counts"]["late"].as_u64(), w["exposure"]["total_aed"].as_str()), (Some(1), Some("0.00")));
        // Issued while the books showed no Revenue for the first phase (no deadline then), the Revenue entered since:
        // e-invoicing applied all along, so the deadline counts now and so does its penalty.
        let mut unknown = doc("invoice", "2027-01-10", None, true);
        unknown.doc.einvoice_due = None;
        let w = summarize(std::slice::from_ref(&unknown), &large, &h, date!(2027 - 02 - 01), now);
        assert_eq!((w["counts"]["late"].as_u64(), w["exposure"]["total_aed"].as_str()), (Some(1), Some("100.00")));
        assert_eq!(w["documents"][0]["einvoice_due"], "2027-01-24", "{w}");
        // An excluded transaction sent voluntarily, and the notes that follow it: late as any, never penalised (MD
        // 243/2025 Art. 4(3) as replaced by MD 197/2026).
        let mut note = due("credit_note");
        note.doc.input.credit_note = Some(CreditNoteRef { reason_code: "DL8.61.1.C".into(), ..Default::default() });
        note.doc.einvoice_voluntary = true;
        let w = summarize(&[note], &large, &h, date!(2027 - 04 - 01), now);
        assert_eq!((w["counts"]["late"].as_u64(), w["exposure"]["total_aed"].as_str()), (Some(1), Some("0.00")));
    }

    #[test]
    fn sent_documents_are_unconfirmed_two_days_on_without_the_ftas_receipt() {
        let at = |t: &str| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).unwrap();
        let mut s = doc("invoice", "2027-03-01", None, true);
        sent(&mut s, "2027-03-01T10:00:00Z");
        let due = Some(date!(2027 - 03 - 15));
        assert_eq!(state(&s, due, date!(2027 - 03 - 03), at("2027-03-03T09:59:59Z")), None, "47:59 hours");
        assert_eq!(state(&s, due, date!(2027 - 03 - 03), at("2027-03-03T10:00:00Z")), Some("unconfirmed"));
        s.doc.einvoice.reporting = Some(crate::invoices::Track { status: "reported".into(), ..Default::default() });
        assert_eq!(state(&s, due, date!(2027 - 03 - 20), at("2027-03-20T10:00:00Z")), None);
        assert_eq!(late_since(&s, due, date!(2027 - 03 - 20)), None, "sent in time");
        // Accepted, sent before the time of sending was kept: not late (nothing says it was), and unconfirmed while
        // the FTA's receipt is not, from its acceptance (it went before) or at once without that either.
        let mut old = doc("invoice", "2027-03-01", None, true);
        sent(&mut old, "");
        old.doc.einvoice.sent_at = None;
        assert_eq!(late_since(&old, due, date!(2027 - 06 - 01)), None);
        assert_eq!(state(&old, due, date!(2027 - 06 - 01), at("2027-06-01T10:00:00Z")), Some("unconfirmed"));
        old.doc.einvoice.accepted_at = Some("2027-03-02T10:00:00Z".into());
        assert_eq!(state(&old, due, date!(2027 - 03 - 03), at("2027-03-03T10:00:00Z")), None, "24 hours");
        assert_eq!(state(&old, due, date!(2027 - 03 - 04), at("2027-03-04T10:00:00Z")), Some("unconfirmed"));
        // Sent through the sandbox only: still to send, and late after the deadline.
        s.doc.einvoice.environment = Some("sandbox".into());
        assert_eq!(state(&s, due, date!(2027 - 03 - 16), at("2027-03-16T10:00:00Z")), Some("late"));
        assert_eq!(late_since(&s, due, date!(2027 - 03 - 16)), Some(date!(2027 - 03 - 16)));
    }

    #[test]
    fn data_changes_have_their_two_deadlines() {
        let c = DataChange {
            changed_on: "2027-03-01".into(),
            fta_confirmed_on: Some("2027-03-18".into()),
            ..Default::default()
        };
        let live = Some(date!(2027 - 01 - 01));
        let v = change_json(&c, &Holidays::default(), date!(2027 - 03 - 20), live);
        assert_eq!((v["fta_due"].as_str(), v["asp_due"].as_str()), (Some("2027-03-29"), Some("2027-03-25")));
        assert!(v["exposure_aed"].is_null(), "not due yet");
        let h = Holidays::of([date!(2027 - 03 - 22)]);
        let v = change_json(&c, &h, date!(2027 - 03 - 30), live);
        assert_eq!(v["asp_due"], "2027-03-26", "a holiday in between moves it");
        assert_eq!(v["exposure_aed"], "1000.00", "four days late");
        // The penalty counts from the mandatory date only, and never for a company the mandate does not reach.
        let v = change_json(&c, &h, date!(2027 - 03 - 30), Some(date!(2027 - 03 - 29)));
        assert_eq!(v["exposure_aed"], "500.00", "29 and 30 March");
        let v = change_json(&c, &h, date!(2027 - 03 - 30), Some(date!(2027 - 07 - 01)));
        assert_eq!(v["exposure_aed"], "0.00", "late, before the mandatory date");
        assert!(change_json(&c, &h, date!(2027 - 03 - 30), None)["exposure_aed"].is_null(), "only consumers");
        let notified = DataChange { asp_notified_on: Some("2027-03-25".into()), ..c };
        let v = change_json(&notified, &Holidays::default(), date!(2027 - 04 - 30), live);
        assert_eq!((v["open"].as_bool(), v["exposure_aed"].is_null()), (Some(false), true));
    }

    #[test]
    fn a_change_is_confirmed_by_the_fta_before_the_provider_is_told() {
        let given = |fta: Option<&str>, asp: Option<&str>| ChangeIn {
            fta_confirmed_on: fta.map(str::to_string),
            asp_notified_on: asp.map(str::to_string),
            evidence: None,
        };
        let mut c = DataChange { changed_on: "2027-03-01".into(), ..Default::default() };
        let refused = |r: AppResult<()>| match r {
            Err(AppError::Validation(f)) => f[0].0.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(c.clone().update(given(Some("2027-02-28"), None))), "fta_confirmed_on");
        assert_eq!(refused(c.clone().update(given(None, Some("2027-03-02")))), "asp_notified_on", "not confirmed yet");
        c.update(given(Some("2027-03-02"), Some("2027-03-03"))).unwrap();
        // The confirmation moved past the day the provider was told, without saying that day again: refused.
        assert_eq!(refused(c.clone().update(given(Some("2027-03-05"), None))), "fta_confirmed_on");
        assert_eq!(refused(c.clone().update(given(None, Some("2027-03-01")))), "asp_notified_on");
        c.update(given(Some("2027-03-03"), None)).unwrap();
        assert_eq!(
            (c.fta_confirmed_on.as_deref(), c.asp_notified_on.as_deref()),
            (Some("2027-03-03"), Some("2027-03-03"))
        );
    }

    #[test]
    fn registered_data_changes_are_named() {
        let old =
            CompanyProfile { legal_name: "Falcon".into(), trn: Some("100123456700003".into()), ..Default::default() };
        let mut new = old.clone();
        assert!(registered(&old, &new).is_empty());
        new.address.street = "New street".into();
        new.trn = Some("100123456700004".into());
        new.phone = Some("+97140000000".into()); // not registered data
        assert_eq!(registered(&old, &new), ["address", "trn"]);
    }
}
