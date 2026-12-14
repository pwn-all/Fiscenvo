//! UAE Corporate Tax computation for one Tax Period, as a pure function of the period's figures.
//!
//! The rules and their sources are in docs/CORPORATE-TAX.md. In short (Federal Decree-Law 47/2022,
//! "CTL"):
//! - Taxable income starts from accounting income on the accrual basis (IFRS / IFRS for SMEs) or, when
//!   revenue on the cash basis is at most AED 3m (or the FTA approved it), on the cash basis
//!   (Ministerial Decision 114/2023). Prepayments are therefore deductible over the service period
//!   (accrual) or when paid (cash).
//! - Add-backs: 50% of client entertainment (Art. 32); fines, non-qualifying donations, bribes,
//!   distributions, Corporate Tax, foreign tax, owner drawings (Art. 33); private use; connected-person
//!   excess over market value (Art. 36).
//! - Small Business Relief (Art. 21; MD 73/2023 as amended by MD 131/2026): revenue at most AED 3m in
//!   this and every earlier Tax Period, periods from 1 June 2023 to 31 December 2029; taxable income is
//!   deemed nil and losses are neither used nor created.
//! - Losses (Art. 37-39): mandatory use, capped at 75% of taxable income before relief, kept only with
//!   ownership continuity (or the same business); natural persons are not tested.
//! - Rate (Cabinet Decision 116/2022): 0% up to AED 375,000 per Tax Period, never pro-rated; 9% above.
use std::collections::BTreeMap;

use axum::extract::State;
use axum::{
    Json, Router,
    routing::{get, put},
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Date, Month};

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::AppResult;
use crate::ledger::{self, ProfitAndLoss};
use crate::registry::Rotated;
use crate::validate::{Errors, Input as Body};
use crate::{qfzp, transfer_pricing};

pub const ZERO_RATE_BAND: i64 = 375_000;
/// The rate above the band (CT Law Art. 3(1)(b); Cabinet Decision 116/2022).
pub const RATE: Decimal = Decimal::from_parts(9, 0, 0, false, 2);

/// What adding `delta` to the taxable income of a Tax Period computed as `prev` changes its tax by: the rate on what it
/// moves above the zero-rate band (none for a Qualifying Free Zone Person's period, whose band is nil), nothing when
/// Small Business Relief applied or no tax did. The test of a prior-period error (Executive Regulation of the Tax
/// Procedures Law Art. 10(1): above AED 10,000 a voluntary disclosure) and a Corporate Tax disclosure's tax.
// shortcut: losses carried forward are not re-applied to the corrected income (the impact is the larger, safe side);
// work the earlier period out again with the correction when companies with losses report such errors.
pub fn tax_impact(prev: &Result, delta: Decimal) -> Decimal {
    if !prev.taxable_person || prev.sbr_applied {
        return round2(Decimal::ZERO);
    }
    let tax = |ti: Decimal| round2((ti - prev.zero_rate_band).max(Decimal::ZERO) * RATE);
    tax(prev.taxable_income + delta) - tax(prev.taxable_income)
}
pub const SMALL_BUSINESS_LIMIT: i64 = 3_000_000;
pub const CASH_BASIS_LIMIT: i64 = 3_000_000;
pub const IFRS_FOR_SMES_LIMIT: i64 = 50_000_000;
pub const NATURAL_PERSON_THRESHOLD: i64 = 1_000_000;
pub const INTEREST_DE_MINIMIS: i64 = 12_000_000;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    #[default]
    Accrual,
    Cash,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum Entity {
    #[default]
    Juridical,
    NaturalPerson,
}

/// Amounts to add back to accounting income, all positive AED.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AddBacks {
    /// Full cost of entertaining customers, shareholders, suppliers or business partners (incl.
    /// irrecoverable VAT); half of it is added back.
    pub client_entertainment: Decimal,
    /// Fines and penalties, except compensation for damages or breach of contract.
    pub fines: Decimal,
    pub donations_non_qualifying: Decimal,
    pub bribes: Decimal,
    pub distributions: Decimal,
    pub corporate_tax: Decimal,
    pub foreign_tax: Decimal,
    /// Natural-person owner's own "salary" or drawings booked as expense.
    pub owner_drawings: Decimal,
    /// Pension contributions above 15% of remuneration or not yet paid.
    pub pension_excess: Decimal,
    /// Owner's private share of mixed-use costs.
    pub private_use: Decimal,
    /// Payments to connected persons above market value (user assessment).
    pub connected_excess: Decimal,
    /// Costs of earning exempt income.
    pub exempt_income_costs: Decimal,
    /// Interest on loans from Related Parties that is not deductible (Art. 31; return field 9.2.6), entered by the user.
    pub interest_specific: Decimal,
    /// Other add-backs entered by the user.
    pub other: Decimal,
    /// Errors of earlier Tax Periods with a tax impact of AED 10,000 or less, corrected here (return fields 9.5.1-9.5.4,
    /// FTA guide CTGTXR1 §9.5; `filings::CtError`).
    pub prior_period_errors: Decimal,
}

impl AddBacks {
    pub fn total(&self) -> Decimal {
        round2(self.unrounded())
    }

    /// The total before rounding: linear in every category, so amounts can be taken out before rounding.
    pub fn unrounded(&self) -> Decimal {
        self.client_entertainment / Decimal::TWO
            + self.fines
            + self.donations_non_qualifying
            + self.bribes
            + self.distributions
            + self.corporate_tax
            + self.foreign_tax
            + self.owner_drawings
            + self.pension_excess
            + self.private_use
            + self.connected_excess
            + self.exempt_income_costs
            + self.interest_specific
            + self.other
            + self.prior_period_errors
    }
}

/// The period's figures on one accounting basis.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct BasisFigures {
    /// Revenue as defined for the thresholds: gross income of every kind, net of VAT.
    pub revenue: Decimal,
    /// Net profit (negative for a loss) in the financial statements on this basis.
    pub accounting_income: Decimal,
    pub add_backs: AddBacks,
    /// Exempt income (e.g. UAE dividends) that is included in `accounting_income`.
    pub exempt_income: Decimal,
    /// Other deductions entered by the user.
    pub other_deductions: Decimal,
    /// Interest expenditure and income in the P&L (return field 9.2.1; [`interest`]).
    pub interest_expense: Decimal,
    pub interest_income: Decimal,
    /// Net interest expenditure (Art. 30(2)): the expenditure, less what another rule disallows (the Art. 31 add-back,
    /// Art. 30(5)), less the income; negative for net interest income.
    pub net_interest: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PriorPeriod {
    #[serde(with = "iso_date")]
    pub start: Date,
    #[serde(with = "iso_date")]
    pub end: Date,
    pub revenue: Decimal,
}

/// Dates as `YYYY-MM-DD`, as the app sends them. Earlier versions stored `[year, day of year]` (the time
/// crate's default), which is still read.
mod iso_date {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use time::{Date, macros::format_description};

    pub fn serialize<S: Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
        let text = d.format(format_description!("[year]-[month]-[day]")).map_err(serde::ser::Error::custom)?;
        s.serialize_str(&text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Date, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Ordinal(i32, u16),
        }
        match Raw::deserialize(d)? {
            Raw::Text(t) => Date::parse(&t, format_description!("[year]-[month]-[day]")).map_err(D::Error::custom),
            Raw::Ordinal(y, o) => Date::from_ordinal_date(y, o).map_err(D::Error::custom),
        }
    }
}

/// Unused tax losses carried forward, by the period they arose in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LossBlock {
    #[serde(with = "iso_date")]
    pub origin_end: Date,
    pub amount: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Input {
    pub start: Date,
    pub end: Date,
    pub entity: Entity,
    /// This is the person's first Tax Period (may be 6 to 18 months).
    pub first_period: bool,
    pub resident: bool,
    pub qualifying_free_zone: bool,
    pub mne_member: bool,
    /// Natural persons: business turnover in the calendar year (wages and personal investment income
    /// excluded).
    pub turnover: Option<Decimal>,
    /// Basis the business wants to use.
    pub basis: Basis,
    /// The FTA approved the cash basis despite revenue above AED 3m.
    pub cash_basis_approved: bool,
    pub accrual: BasisFigures,
    /// Figures on the cash basis, when the books can produce them.
    pub cash: Option<BasisFigures>,
    pub sbr_elected: bool,
    pub prior_periods: Vec<PriorPeriod>,
    pub losses: Vec<LossBlock>,
    /// At least 50% of ownership unchanged, or the same or a similar business carried on (Art. 39).
    pub loss_continuity: bool,
    pub foreign_tax_credit: Decimal,
    /// A Bank or Insurance Provider: the interest limitation rule does not apply (Art. 30(6)).
    pub interest_excluded: bool,
    /// Tax Group: members' pre-grouping losses usable this period, already limited to the income
    /// attributable to each member (CT Law Art. 42(3); MD 301/2024 Art. 7). Used before the pool;
    /// what is not used stays with the members, outside the pool.
    pub pre_grouping: Decimal,
    /// An Exempt Person's approved exemption takes effect on this day (Art. 4(4)); `exemption_pending`: applied for
    /// (or not yet dated), so the tax is still computed.
    pub exempt_from: Option<Date>,
    pub exemption_pending: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Result {
    /// False when no Corporate Tax applies (period before 1 June 2023, natural person under AED 1m).
    pub taxable_person: bool,
    pub basis: Basis,
    pub revenue: Decimal,
    pub accounting_income: Decimal,
    pub add_backs: Decimal,
    pub exempt_income: Decimal,
    pub other_deductions: Decimal,
    pub income_before_losses: Decimal,
    pub sbr_eligible: bool,
    pub sbr_applied: bool,
    /// Codes explaining why SBR is not available.
    pub sbr_blockers: Vec<String>,
    pub losses_available: Decimal,
    /// Losses used this period, pre-grouping losses included.
    pub losses_used: Decimal,
    #[serde(default)]
    pub pre_grouping_used: Decimal,
    pub loss_created: Decimal,
    pub losses_forfeited: Decimal,
    /// Pool to carry into the next period.
    pub losses_after: Vec<LossBlock>,
    pub taxable_income: Decimal,
    pub zero_rate_band: Decimal,
    pub tax: Decimal,
    pub foreign_tax_credit: Decimal,
    pub payable: Decimal,
    /// What tax would be without the SBR election (to compare), when SBR applies.
    pub tax_without_sbr: Option<Decimal>,
    /// Warning codes for the user (accountant to review).
    pub warnings: Vec<String>,
}

fn date(y: i32, m: Month, d: u8) -> Date {
    Date::from_calendar_date(y, m, d).expect("valid date")
}

/// First and last day that Small Business Relief can cover (MD 73/2023 Art. 2 as amended by MD 131/2026).
pub fn sbr_window() -> (Date, Date) {
    (date(2023, Month::June, 1), date(2029, Month::December, 31))
}

/// Length of a period in whole months (inclusive).
fn months(start: Date, end: Date) -> i32 {
    (end.year() - start.year()) * 12 + (end.month() as i32 - start.month() as i32) + 1
}

pub fn compute(inp: &Input) -> Result {
    let zero = round2(Decimal::ZERO);
    let mut out = Result {
        zero_rate_band: round2(Decimal::from(ZERO_RATE_BAND)),
        losses_after: inp.losses.clone(),
        foreign_tax_credit: zero,
        ..Default::default()
    };
    let w = &mut out.warnings;

    // 1. Is this a Tax Period of a taxable person at all?
    if inp.start < sbr_window().0 {
        w.push("period_before_ct".into());
        return out;
    }
    // An Exempt Person owes no Corporate Tax from the start of the Tax Period its exemption takes effect in (Art. 4(4));
    // until the FTA approves it, the tax is computed as for anyone. A date inside the period is the FTA's own ("any
    // other date", Art. 4(4)): the app cannot split the period, so it says so.
    match inp.exempt_from {
        Some(from) if from <= inp.start => {
            w.push("exempt_person".into());
            (out.taxable_income, out.tax, out.payable) = (zero, zero, zero);
            return out;
        }
        Some(from) if from <= inp.end => w.push("exemption_mid_period".into()),
        _ if inp.exemption_pending => w.push("exemption_pending".into()),
        _ => {}
    }
    let len = months(inp.start, inp.end);
    if inp.first_period && !(6..=18).contains(&len) {
        w.push("first_period_length".into());
    } else if !inp.first_period && len != 12 {
        w.push("period_not_12_months".into());
    }
    if inp.entity == Entity::NaturalPerson {
        if inp.turnover.is_some_and(|t| t <= Decimal::from(NATURAL_PERSON_THRESHOLD)) {
            w.push("natural_person_below_threshold".into());
            return out;
        }
        if inp.turnover.is_none() {
            w.push("natural_person_turnover_missing".into());
        }
    }
    out.taxable_person = true;

    // 2. Basis: cash only within the limit (or with FTA approval) and only if the books produced it.
    let cash_allowed =
        inp.cash.as_ref().is_some_and(|c| c.revenue <= Decimal::from(CASH_BASIS_LIMIT) || inp.cash_basis_approved);
    let (basis, f) = match (&inp.basis, &inp.cash) {
        (Basis::Cash, Some(c)) if cash_allowed => (Basis::Cash, c),
        (Basis::Cash, _) => {
            w.push("cash_basis_not_allowed".into());
            (Basis::Accrual, &inp.accrual)
        }
        _ => (Basis::Accrual, &inp.accrual),
    };
    out.basis = basis;
    if inp.accrual.revenue > Decimal::from(IFRS_FOR_SMES_LIMIT) {
        w.push("full_ifrs_and_audit_required".into());
    }
    // AED 12m, in proportion to the length of a Tax Period of more or less than 12 months (MD 126/2023 Art. 8(1), (3)):
    // a 12-month period of a leap year keeps the 12m.
    let days = Decimal::from((inp.end - inp.start).whole_days() + 1);
    let de_minimis =
        Decimal::from(INTEREST_DE_MINIMIS) * if len == 12 { Decimal::ONE } else { days / Decimal::from(365) };
    // Natural persons, banks and insurers are outside the rule (Art. 30(6)).
    if inp.entity == Entity::Juridical && !inp.interest_excluded && f.net_interest > de_minimis {
        w.push("interest_limitation_applies".into());
    }

    // 3. Taxable income before losses.
    out.revenue = round2(f.revenue);
    out.accounting_income = round2(f.accounting_income);
    out.add_backs = f.add_backs.total();
    out.exempt_income = round2(f.exempt_income.max(Decimal::ZERO));
    out.other_deductions = round2(f.other_deductions.max(Decimal::ZERO));
    let before = round2(out.accounting_income + out.add_backs - out.exempt_income - out.other_deductions);
    out.income_before_losses = before;

    // 4. Small Business Relief.
    let (from, to) = sbr_window();
    let limit = Decimal::from(SMALL_BUSINESS_LIMIT);
    let blockers = &mut out.sbr_blockers;
    if !inp.resident {
        blockers.push("non_resident".into());
    }
    if inp.qualifying_free_zone {
        blockers.push("qualifying_free_zone_person".into());
    }
    if inp.mne_member {
        blockers.push("mne_group_member".into());
    }
    if out.revenue > limit {
        blockers.push("revenue_above_limit".into());
    }
    // Earlier Tax Periods count; financial years before CT started are not Tax Periods.
    if inp.prior_periods.iter().any(|p| p.start >= from && p.end < inp.start && p.revenue > limit) {
        blockers.push("earlier_period_above_limit".into());
    }
    if inp.start < from || inp.end > to {
        blockers.push("outside_relief_window".into());
    }
    out.sbr_eligible = blockers.is_empty();
    out.sbr_applied = out.sbr_eligible && inp.sbr_elected;
    if inp.sbr_elected && !out.sbr_eligible {
        w.push("sbr_elected_but_not_eligible".into());
    }

    let pool: Decimal = inp.losses.iter().map(|l| l.amount).sum();
    out.losses_available = round2(pool);
    let band = out.zero_rate_band;
    let tax_on = |ti: Decimal| round2((ti - band).max(Decimal::ZERO) * Decimal::new(9, 2));

    // 5. Losses and tax.
    let (taxable, used, created, forfeited, after, pre) = apply_losses(inp, before);
    if out.sbr_applied {
        // Deemed nil taxable income; losses neither used nor created (MD 73/2023 Art. 4).
        out.tax_without_sbr = Some(tax_on(taxable));
        if before < Decimal::ZERO {
            w.push("sbr_forfeits_loss".into());
        }
        out.taxable_income = zero;
        out.losses_used = zero;
        out.loss_created = zero;
        // Earlier losses are kept only while continuity holds (CTL Art. 39), relief year or not.
        out.losses_forfeited = forfeited;
        out.losses_after = if forfeited.is_zero() { inp.losses.clone() } else { Vec::new() };
        out.tax = zero;
    } else {
        out.taxable_income = taxable;
        out.losses_used = used;
        out.pre_grouping_used = pre;
        out.loss_created = created;
        out.losses_forfeited = forfeited;
        out.losses_after = after;
        out.tax = tax_on(taxable);
    }
    if out.losses_forfeited > Decimal::ZERO {
        w.push("losses_forfeited_continuity".into());
    }
    out.foreign_tax_credit = round2(inp.foreign_tax_credit.max(Decimal::ZERO).min(out.tax));
    out.payable = out.tax - out.foreign_tax_credit;
    if !out.sbr_applied && out.sbr_eligible && out.tax > Decimal::ZERO {
        w.push("sbr_available".into());
    }
    out
}

/// Art. 37-39: a loss joins the pool; otherwise the pool must be used (oldest first) up to 75% of
/// taxable income, provided continuity holds (natural persons are not tested). A Tax Group's
/// pre-grouping losses go first (MD 301/2024 Art. 7(2)).
/// Returns (taxable income, used, created, forfeited, pool after, pre-grouping used).
fn apply_losses(inp: &Input, before: Decimal) -> (Decimal, Decimal, Decimal, Decimal, Vec<LossBlock>, Decimal) {
    let zero = round2(Decimal::ZERO);
    let mut pool = inp.losses.clone();
    pool.sort_by_key(|l| l.origin_end);
    let continuity = inp.loss_continuity || inp.entity == Entity::NaturalPerson;
    let forfeited = if continuity { zero } else { round2(pool.iter().map(|l| l.amount).sum()) };
    if !continuity {
        pool.clear();
    }
    if before <= Decimal::ZERO {
        let created = round2(-before);
        if created > Decimal::ZERO {
            pool.push(LossBlock { origin_end: inp.end, amount: created });
        }
        return (zero, zero, created, forfeited, pool, zero);
    }
    let mut room = round2(before * Decimal::new(75, 2));
    let pre = if continuity { round2(inp.pre_grouping.max(Decimal::ZERO).min(room)) } else { zero };
    room -= pre;
    let mut used = pre;
    for block in pool.iter_mut() {
        let take = block.amount.min(room);
        block.amount -= take;
        room -= take;
        used += take;
    }
    pool.retain(|l| l.amount > Decimal::ZERO);
    (round2(before - used), round2(used), zero, forfeited, pool, pre)
}

// ---------------------------------------------------------------------------
// Company profile and per-period inputs
// ---------------------------------------------------------------------------

/// Company facts the computation needs that the books cannot know, encrypted with the company key.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Profile {
    pub entity: Entity,
    pub resident: bool,
    pub qualifying_free_zone: bool,
    pub mne_member: bool,
    /// Exempt Person (Art. 4): cannot be a member of a Tax Group (Art. 40(1)(e)).
    pub exempt: bool,
    /// The exemption's category and approval (Art. 4(1), (3)-(4)); it stops the computation from `effective_from`.
    pub exemption: Option<Exemption>,
    /// A Bank or Insurance Provider: outside the interest limitation rule (Art. 30(6)(a), (b)).
    pub bank_or_insurer: bool,
    /// Codes of the company's own accounts that hold interest income or expense, besides the accounts kept for those
    /// roles (`ledger::ROLE_ACCOUNTS`), e.g. a "Loan interest" account brought over from another app.
    pub interest_accounts: Vec<String>,
    /// Basis used unless a period chooses otherwise.
    pub basis: Basis,
    /// Unused tax losses from before the books in this app.
    pub opening_losses: Vec<LossBlock>,
    /// Revenue of earlier Tax Periods not kept in this app (for the relief test).
    pub history: Vec<PriorPeriod>,
    /// Counterparties tagged as Related Parties or Connected Persons (own endpoint).
    pub related_parties: Vec<transfer_pricing::Party>,
    /// How revenue is classified while a Qualifying Free Zone Person (own endpoint).
    pub qfzp_rules: Vec<qfzp::Rule>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            entity: Entity::Juridical,
            resident: true,
            qualifying_free_zone: false,
            mne_member: false,
            exempt: false,
            exemption: None,
            bank_or_insurer: false,
            interest_accounts: vec![],
            basis: Basis::Accrual,
            opening_losses: vec![],
            history: vec![],
            related_parties: vec![],
            qfzp_rules: vec![],
        }
    }
}

/// Paragraphs of CT Law Art. 4(1): government entities (a, b), extractive and natural resource businesses (c, d),
/// Qualifying Public Benefit Entities (e), investment and pension funds and their subsidiaries (f to h), others named
/// by Cabinet Decision (i). Categories (f) to (i) apply to the FTA (Art. 4(3); FTA Decision 15/2026).
pub const EXEMPTION_CATEGORIES: [&str; 9] = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];

/// An Exempt Person's exemption, as the FTA approved it. Dates are `YYYY-MM-DD`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Exemption {
    pub category: String,
    pub applied_on: Option<String>,
    /// The FTA's approval reference.
    pub approved_ref: Option<String>,
    /// From when the FTA exempts the person: the start of the Tax Period applied for, or its own date (Art. 4(4)).
    pub effective_from: Option<String>,
}

/// Choices made in one period's return.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PeriodInputs {
    pub basis: Option<Basis>,
    pub cash_basis_approved: bool,
    /// Art. 39 continuity; assumed true unless the user says otherwise.
    pub loss_continuity: Option<bool>,
    /// Natural persons: business turnover of the calendar year.
    pub turnover: Option<Decimal>,
    /// A Qualifying Free Zone Person's answers for this Tax Period (`qfzp::CONDITIONS` → met); one not answered is
    /// taken as met and reported (`ct_qfzp_conditions_unanswered`), as before the question existed.
    pub qfzp_conditions: BTreeMap<String, bool>,
}

/// Manual adjustments a CT return accepts (all positive AED). `qfzp_non_qualifying_income` is a
/// Qualifying Free Zone Person's own figure for the taxable income taxed at 9% (its excluded revenue's);
/// `interest_specific` the interest on Related Party loans Art. 31 disallows (return field 9.2.6).
pub const ADJUSTMENTS: [&str; 8] = [
    "exempt_income",
    "other_addbacks",
    "other_deductions",
    "connected_excess",
    "pension_excess",
    "foreign_tax_credit",
    "qfzp_non_qualifying_income",
    "interest_specific",
];

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "ct_profiles.data",
    aad: "ct-profiles",
    select: "SELECT company_id AS id, data FROM ct_profiles WHERE company_id = $1",
    update: "UPDATE ct_profiles SET data = $2, updated_at = now() WHERE company_id = $1",
}];

pub async fn load_profile(st: &AppState, ctx: &CompanyCtx) -> AppResult<Profile> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM ct_profiles WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map(|d| open_doc(&ctx.dek, "ct-profiles", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/ct-profile", get(get_profile).put(put_profile))
        .route("/api/companies/{cid}/ct-profile/related-parties", put(put_related_parties))
        .route("/api/companies/{cid}/ct-profile/qfzp-rules", put(put_qfzp_rules))
}

async fn get_profile(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Profile>> {
    Ok(Json(load_profile(&st, &ctx).await?))
}

async fn put_profile(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Body(mut p): Body<Profile>,
) -> AppResult<Json<Profile>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    let max = Decimal::from(1_000_000_000_000i64);
    if p.opening_losses.len() > 20 {
        e.add("opening_losses", "too_many");
    }
    for (i, l) in p.opening_losses.iter().enumerate() {
        e.decimal(&format!("opening_losses.{i}.amount"), l.amount, Decimal::ZERO, max, 2);
    }
    p.interest_accounts.sort();
    p.interest_accounts.dedup();
    if p.interest_accounts.len() > 50 {
        e.add("interest_accounts", "too_many");
    }
    for (i, c) in p.interest_accounts.iter().enumerate() {
        if c.len() != 4 || !c.bytes().all(|b| b.is_ascii_digit()) || !(c.starts_with('4') || c.as_str() >= "5000") {
            e.add(format!("interest_accounts.{i}"), "invalid"); // an income (4xxx) or cost (5xxx-9xxx) account
        }
    }
    if p.history.len() > 20 {
        e.add("history", "too_many");
    }
    for (i, h) in p.history.iter().enumerate() {
        if h.end < h.start {
            e.add(format!("history.{i}.end"), "before_start");
        }
        e.decimal(&format!("history.{i}.revenue"), h.revenue, Decimal::ZERO, max, 2);
    }
    if let Some(x) = &mut p.exemption {
        if !EXEMPTION_CATEGORIES.contains(&x.category.as_str()) {
            e.add("exemption.category", "invalid");
        }
        for (field, day) in [("applied_on", &mut x.applied_on), ("effective_from", &mut x.effective_from)] {
            *day = day.take().filter(|d| !d.trim().is_empty());
            if day.as_deref().is_some_and(|d| crate::validate::parse_date(d).is_none()) {
                e.add(format!("exemption.{field}"), "invalid_date");
            }
        }
        x.approved_ref = x.approved_ref.take().map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        e.opt_text("exemption.approved_ref", &x.approved_ref, 50);
    }
    e.finish()?;
    // The tags and classification rules have their own endpoints (and role).
    let p = update_profile(&st, &ctx, |old| {
        (p.related_parties, p.qfzp_rules) =
            (std::mem::take(&mut old.related_parties), std::mem::take(&mut old.qfzp_rules));
        *old = p;
    })
    .await?;
    ctx.audit(&st.db, "tax.ct_profile_updated", json!({})).await;
    Ok(Json(p))
}

/// Changes the profile under the company row's lock (also when there is no profile yet): the profile, the
/// related parties and the QFZP rules are saved on separate routes, and none may overwrite a change another
/// made meanwhile.
async fn update_profile(st: &AppState, ctx: &CompanyCtx, change: impl FnOnce(&mut Profile)) -> AppResult<Profile> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM ct_profiles WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?;
    let mut p: Profile = data.map(|d| open_doc(&ctx.dek, "ct-profiles", ctx.id, &d)).transpose()?.unwrap_or_default();
    change(&mut p);
    let enc = seal_doc(&ctx.dek, "ct-profiles", ctx.id, &p);
    crate::revisions::track(&mut tx, ctx, "ct_profiles", ctx.id, &p).await?;
    sqlx::query(
        "INSERT INTO ct_profiles (company_id, data) VALUES ($1, $2)          ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(enc)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(p)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PartiesIn {
    parties: Vec<transfer_pricing::Party>,
}

/// Tagging counterparties is bookkeeping: accountants may do it.
async fn put_related_parties(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Body(mut req): Body<PartiesIn>,
) -> AppResult<Json<Profile>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    transfer_pricing::validate(&mut req.parties, &mut e);
    e.finish()?;
    let p = update_profile(&st, &ctx, |p| p.related_parties = req.parties).await?;
    ctx.audit(&st.db, "tax.related_parties_updated", json!({ "count": p.related_parties.len() })).await;
    Ok(Json(p))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RulesIn {
    rules: Vec<qfzp::Rule>,
}

async fn put_qfzp_rules(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Body(req): Body<RulesIn>,
) -> AppResult<Json<Profile>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    qfzp::validate(&req.rules, &mut e);
    e.finish()?;
    let p = update_profile(&st, &ctx, |p| p.qfzp_rules = req.rules).await?;
    ctx.audit(&st.db, "tax.qfzp_rules_updated", json!({ "count": p.qfzp_rules.len() })).await;
    Ok(Json(p))
}

/// Add-backs derived from the expense tags in the P&L, plus the manual ones.
pub fn add_backs(tax: &ledger::TaxSummary, adj: &BTreeMap<String, Decimal>) -> AddBacks {
    let tag = |k: &str| tax.by_deductibility.get(k).copied().unwrap_or_default();
    let manual = |k: &str| adj.get(k).copied().unwrap_or_default();
    AddBacks {
        client_entertainment: tag("client_entertainment"),
        fines: tag("fine_penalty"),
        donations_non_qualifying: tag("donation_non_qualifying"),
        bribes: tag("bribe"),
        distributions: tag("distribution"),
        corporate_tax: tag("corporate_tax"),
        foreign_tax: tag("foreign_tax"),
        owner_drawings: tag("owner_drawings"),
        pension_excess: manual("pension_excess"),
        private_use: tax.private_use,
        connected_excess: manual("connected_excess"),
        exempt_income_costs: Decimal::ZERO,
        interest_specific: manual("interest_specific"),
        other: manual("other_addbacks"),
        prior_period_errors: manual("prior_period_errors"),
    }
}

/// Interest expenditure and income in the P&L, `(expense, income)` (return field 9.2.1; Art. 30(2)): on the accounts
/// kept for the interest roles (`ledger::ROLE_ACCOUNTS` 4150 and 7150, at the company's codes of them) and on the
/// accounts the profile names as interest.
pub fn interest(books: &ledger::Books, pl: &ProfitAndLoss, tagged: &[String]) -> (Decimal, Decimal) {
    use ledger::acct::{INTEREST_EXPENSE, INTEREST_INCOME};
    pl.lines.iter().fold((Decimal::ZERO, Decimal::ZERO), |(expense, income), l| {
        let a = books.account(&l.code);
        if !(matches!(a.role, Some(INTEREST_INCOME | INTEREST_EXPENSE | "7160")) || tagged.contains(&l.code)) {
            return (expense, income);
        }
        match a.kind {
            ledger::AccountType::Expense => (expense + l.amount, income),
            ledger::AccountType::Income => (expense, income + l.amount),
            _ => (expense, income),
        }
    })
}

/// The period's figures on one basis, from the ledger, with its interest `(expense, income)`.
pub fn basis_figures(
    pl: &ProfitAndLoss,
    adj: &BTreeMap<String, Decimal>,
    interest: (Decimal, Decimal),
) -> BasisFigures {
    let revenue = match pl.basis {
        ledger::Basis::Cash => pl.income_cash_basis,
        ledger::Basis::Accrual => pl.income_accrual_basis,
    } + pl.disposal_proceeds;
    let add_backs = add_backs(&pl.tax, adj);
    BasisFigures {
        revenue,
        accounting_income: pl.profit_before_tax,
        // Exempt income only counts when it is part of accounting income.
        exempt_income: adj.get("exempt_income").copied().unwrap_or_default().min(pl.other_income.max(Decimal::ZERO)),
        other_deductions: adj.get("other_deductions").copied().unwrap_or_default(),
        interest_expense: interest.0,
        interest_income: interest.1,
        net_interest: interest.0 - add_backs.interest_specific - interest.1,
        add_backs,
    }
}

/// Everything the computation needs for one period.
#[allow(clippy::too_many_arguments)]
pub fn period_input(
    books: &ledger::Books,
    profile: &Profile,
    start: Date,
    end: Date,
    first_period: bool,
    period: &PeriodInputs,
    adj: &BTreeMap<String, Decimal>,
    sbr_elected: bool,
    losses: Vec<LossBlock>,
    prior_periods: Vec<PriorPeriod>,
) -> (Input, ProfitAndLoss) {
    let basis = period.basis.unwrap_or(profile.basis);
    // The details count only while the profile says Exempt Person; without them it is pending.
    let exemption = profile.exempt.then(|| profile.exemption.clone().unwrap_or_default());
    let exemption = exemption.as_ref();
    let accrual = books.profit_and_loss(start, end, ledger::Basis::Accrual);
    let cash = books.profit_and_loss(start, end, ledger::Basis::Cash);
    let input = Input {
        start,
        end,
        entity: profile.entity,
        first_period,
        resident: profile.resident,
        qualifying_free_zone: profile.qualifying_free_zone,
        mne_member: profile.mne_member,
        turnover: period.turnover,
        basis,
        cash_basis_approved: period.cash_basis_approved,
        accrual: basis_figures(&accrual, adj, interest(books, &accrual, &profile.interest_accounts)),
        cash: Some(basis_figures(&cash, adj, interest(books, &cash, &profile.interest_accounts))),
        sbr_elected,
        prior_periods,
        losses,
        loss_continuity: period.loss_continuity.unwrap_or(true),
        foreign_tax_credit: adj.get("foreign_tax_credit").copied().unwrap_or_default(),
        interest_excluded: profile.bank_or_insurer,
        pre_grouping: Decimal::ZERO,
        exempt_from: exemption.and_then(|x| x.effective_from.as_deref()).and_then(crate::validate::parse_date),
        exemption_pending: exemption.is_some_and(|x| x.effective_from.is_none()),
    };
    let shown = if compute_basis(&input) == Basis::Cash { cash } else { accrual };
    (input, shown)
}

/// The basis `compute` will actually use for this input.
pub fn compute_basis(inp: &Input) -> Basis {
    let cash_ok =
        inp.cash.as_ref().is_some_and(|c| c.revenue <= Decimal::from(CASH_BASIS_LIMIT) || inp.cash_basis_approved);
    if inp.basis == Basis::Cash && cash_ok { Basis::Cash } else { Basis::Accrual }
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_dates_are_iso_and_old_ones_still_read() {
        let block: super::LossBlock = serde_json::from_str(r#"{"origin_end":"2025-12-31","amount":"1000"}"#).unwrap();
        assert_eq!(serde_json::to_value(&block).unwrap()["origin_end"], "2025-12-31");
        let old: super::LossBlock = serde_json::from_str(r#"{"origin_end":[2025,365],"amount":"1000"}"#).unwrap();
        assert_eq!(old.origin_end, block.origin_end);
    }

    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn input(start: Date, end: Date, accrual_profit: &str, revenue: &str) -> Input {
        Input {
            start,
            end,
            entity: Entity::Juridical,
            first_period: false,
            resident: true,
            qualifying_free_zone: false,
            mne_member: false,
            turnover: None,
            basis: Basis::Accrual,
            cash_basis_approved: false,
            accrual: BasisFigures { revenue: d(revenue), accounting_income: d(accrual_profit), ..Default::default() },
            cash: None,
            sbr_elected: false,
            prior_periods: vec![],
            losses: vec![],
            loss_continuity: true,
            foreign_tax_credit: Decimal::ZERO,
            interest_excluded: false,
            pre_grouping: Decimal::ZERO,
            exempt_from: None,
            exemption_pending: false,
        }
    }

    fn year(y: i32) -> (Date, Date) {
        (date(y, Month::January, 1), date(y, Month::December, 31))
    }

    /// Research worked example: AED 120,000 rent for 2027 paid on 20 Dec 2026.
    #[test]
    fn prepaid_rent_accrual_vs_cash() {
        let (s26, e26) = year(2026);
        let (s27, e27) = year(2027);
        // Scenario 1: profit before rent 900k in both years; revenue above the cash/SBR limit is not
        // needed for the arithmetic, so keep revenue at 3.5m (no SBR, accrual) and test cash with 2.9m.
        let acc26 = compute(&input(s26, e26, "900000", "3500000"));
        let acc27 = compute(&input(s27, e27, "780000", "3500000"));
        assert_eq!((acc26.taxable_income, acc26.tax), (d("900000.00"), d("47250.00")));
        assert_eq!((acc27.taxable_income, acc27.tax), (d("780000.00"), d("36450.00")));

        let cash = |s, e, profit: &str| {
            let mut i = input(s, e, "0", "2900000");
            i.basis = Basis::Cash;
            i.cash = Some(BasisFigures { revenue: d("2900000"), accounting_income: d(profit), ..Default::default() });
            compute(&i)
        };
        let c26 = cash(s26, e26, "780000");
        let c27 = cash(s27, e27, "900000");
        assert_eq!(c26.basis, Basis::Cash);
        assert_eq!((c26.tax, c27.tax), (d("36450.00"), d("47250.00")));
        assert_eq!(acc26.tax + acc27.tax, c26.tax + c27.tax, "scenario 1: timing only");

        // Scenario 2: profit 400k in 2026 → accrual total 38,700; cash wastes the band → 47,250.
        let a = compute(&input(s26, e26, "400000", "3500000")).tax + acc27.tax;
        let c = cash(s26, e26, "280000").tax + c27.tax;
        assert_eq!((a, c), (d("38700.00"), d("47250.00")));
    }

    #[test]
    fn cash_basis_needs_revenue_within_limit_or_approval() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "500000", "3200000");
        i.basis = Basis::Cash;
        i.cash = Some(BasisFigures { revenue: d("3100000"), accounting_income: d("100000"), ..Default::default() });
        let r = compute(&i);
        assert_eq!(r.basis, Basis::Accrual);
        assert!(r.warnings.contains(&"cash_basis_not_allowed".to_string()));
        assert_eq!(r.taxable_income, d("500000.00"));
        i.cash_basis_approved = true;
        assert_eq!(compute(&i).basis, Basis::Cash);
    }

    #[test]
    fn add_backs_half_client_entertainment_and_full_fines() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "400000", "3500000");
        i.accrual.add_backs = AddBacks { client_entertainment: d("10000"), fines: d("2000"), ..Default::default() };
        i.accrual.exempt_income = d("5000");
        let r = compute(&i);
        assert_eq!(r.add_backs, d("7000.00"));
        assert_eq!(r.taxable_income, d("402000.00"));
        assert_eq!(r.tax, d("2430.00"));
    }

    #[test]
    fn small_business_relief_rules() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "600000", "2000000");
        i.sbr_elected = true;
        let r = compute(&i);
        assert!(r.sbr_applied);
        assert_eq!(
            (r.taxable_income, r.tax, r.tax_without_sbr),
            (Decimal::ZERO.round_dp(2), d("0.00"), Some(d("20250.00")))
        );
        // An earlier Tax Period above AED 3m blocks the relief for good.
        i.prior_periods = vec![PriorPeriod {
            start: date(2024, Month::January, 1),
            end: date(2024, Month::December, 31),
            revenue: d("3000000.01"),
        }];
        let r = compute(&i);
        assert!(!r.sbr_applied && r.sbr_blockers == ["earlier_period_above_limit"]);
        assert!(r.warnings.contains(&"sbr_elected_but_not_eligible".to_string()));
        // Financial years before CT started are not Tax Periods.
        i.prior_periods = vec![PriorPeriod {
            start: date(2022, Month::January, 1),
            end: date(2022, Month::December, 31),
            revenue: d("9000000"),
        }];
        assert!(compute(&i).sbr_applied);
        // The window ends on 31 Dec 2029 (MD 131/2026).
        let mut late = input(date(2030, Month::January, 1), date(2030, Month::December, 31), "600000", "2000000");
        late.sbr_elected = true;
        assert_eq!(compute(&late).sbr_blockers, ["outside_relief_window"]);
        // Free zone persons and MNE members are excluded.
        let mut fz = input(s, e, "600000", "2000000");
        fz.qualifying_free_zone = true;
        fz.mne_member = true;
        assert_eq!(compute(&fz).sbr_blockers, ["qualifying_free_zone_person", "mne_group_member"]);
    }

    #[test]
    fn sbr_year_neither_uses_nor_creates_losses() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "-50000", "2000000");
        i.sbr_elected = true;
        i.losses = vec![LossBlock { origin_end: date(2024, Month::December, 31), amount: d("100000") }];
        let r = compute(&i);
        assert_eq!((r.loss_created, r.losses_used), (d("0.00"), d("0.00")));
        assert_eq!(r.losses_after, i.losses, "earlier losses are kept");
        assert!(r.warnings.contains(&"sbr_forfeits_loss".to_string()));
        // A change of ownership in the relief year still ends the earlier losses (Art. 39).
        i.loss_continuity = false;
        let r = compute(&i);
        assert!(r.sbr_applied && r.losses_after.is_empty(), "{:?}", r.losses_after);
        assert_eq!(r.losses_forfeited, d("100000.00"));
        assert!(r.warnings.contains(&"losses_forfeited_continuity".to_string()));
    }

    #[test]
    fn losses_are_mandatory_capped_at_75_percent_oldest_first() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "1000000", "5000000");
        i.losses = vec![
            LossBlock { origin_end: date(2025, Month::December, 31), amount: d("500000") },
            LossBlock { origin_end: date(2024, Month::December, 31), amount: d("400000") },
        ];
        let r = compute(&i);
        assert_eq!((r.losses_used, r.taxable_income), (d("750000.00"), d("250000.00")));
        assert_eq!(r.tax, d("0.00"), "below the band after relief");
        assert_eq!(
            r.losses_after,
            vec![LossBlock { origin_end: date(2025, Month::December, 31), amount: d("150000") }]
        );
        // A loss year adds to the pool instead of vanishing.
        let r = compute(&input(s, e, "-80000", "5000000"));
        assert_eq!((r.taxable_income, r.loss_created), (d("0.00"), d("80000.00")));
        assert_eq!(r.losses_after.last().unwrap().amount, d("80000.00"));
        // Without continuity the pool is forfeited.
        i.loss_continuity = false;
        let r = compute(&i);
        assert_eq!((r.losses_used, r.losses_forfeited, r.taxable_income), (d("0.00"), d("900000.00"), d("1000000.00")));
    }

    #[test]
    fn who_and_when_is_taxable() {
        let r = compute(&input(date(2023, Month::January, 1), date(2023, Month::December, 31), "900000", "1"));
        assert!(!r.taxable_person && r.warnings == ["period_before_ct"]);
        let mut np = input(date(2026, Month::January, 1), date(2026, Month::December, 31), "900000", "900000");
        np.entity = Entity::NaturalPerson;
        np.turnover = Some(d("950000"));
        assert!(!compute(&np).taxable_person);
        np.turnover = Some(d("1000000.01"));
        assert!(compute(&np).taxable_person);
        // A first period of 18 months is fine; 20 months is not.
        let mut first = input(date(2025, Month::July, 1), date(2026, Month::December, 31), "1", "1");
        first.first_period = true;
        assert!(compute(&first).warnings.is_empty());
        first.start = date(2025, Month::May, 1);
        assert!(compute(&first).warnings.contains(&"first_period_length".to_string()));
    }

    /// An exemption approved from 1 January 2026 (applied for on 10 February 2027): no tax for 2026 and no relief
    /// offered; not yet dated, the tax is computed as before; a date inside the period is flagged (Art. 4(4)).
    #[test]
    fn exempt_person_from_its_effective_date() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "600000", "2000000");
        assert!(compute(&i).warnings.contains(&"sbr_available".to_string()));
        i.exempt_from = Some(date(2026, Month::January, 1));
        let r = compute(&i);
        assert_eq!((r.taxable_person, r.tax, r.payable, r.sbr_eligible), (false, d("0.00"), d("0.00"), false));
        assert_eq!(r.warnings, ["exempt_person"]);
        // Effective the day after the period starts: the app cannot split the period.
        i.exempt_from = Some(date(2026, Month::January, 2));
        let r = compute(&i);
        assert!(r.taxable_person && r.warnings.contains(&"exemption_mid_period".to_string()));
        // Effective after the period: as before.
        i.exempt_from = Some(date(2027, Month::January, 1));
        assert!(compute(&i).taxable_person);
        i.exempt_from = None;
        i.exemption_pending = true;
        let r = compute(&i);
        assert_eq!((r.taxable_person, r.tax), (true, d("20250.00")));
        assert!(r.warnings.contains(&"exemption_pending".to_string()));
    }

    /// Net interest of exactly AED 12m in a 12-month period passes and one fils more warns, a leap year included (MD
    /// 126/2023 Art. 8(1), (3)); six months (184 days) allow 12m × 184 / 365 = 6,049,315.068...; natural persons,
    /// banks and insurers are outside the rule (Art. 30(6)).
    #[test]
    fn interest_limitation_at_the_de_minimis() {
        let warns = |i: &Input| compute(i).warnings.contains(&"interest_limitation_applies".to_string());
        let with = |start, end, net: &str| {
            let mut i = input(start, end, "100000", "5000000");
            i.accrual.net_interest = d(net);
            i
        };
        for y in [2026, 2028] {
            let (s, e) = year(y);
            assert!(!warns(&with(s, e, "12000000")) && warns(&with(s, e, "12000000.01")), "{y}");
        }
        let mut half = with(date(2026, Month::July, 1), date(2026, Month::December, 31), "6049315.06");
        half.first_period = true;
        assert!(!warns(&half));
        half.accrual.net_interest = d("6049315.07");
        assert!(warns(&half));
        let (s, e) = year(2026);
        let mut np = with(s, e, "20000000");
        (np.entity, np.turnover) = (Entity::NaturalPerson, Some(d("5000000")));
        let mut bank = with(s, e, "20000000");
        bank.interest_excluded = true;
        assert!(!warns(&np) && !warns(&bank));
    }

    #[test]
    fn foreign_tax_credit_capped_at_tax() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "475000", "5000000");
        i.foreign_tax_credit = d("50000");
        let r = compute(&i);
        assert_eq!((r.tax, r.foreign_tax_credit, r.payable), (d("9000.00"), d("9000.00"), d("0.00")));
    }
}
