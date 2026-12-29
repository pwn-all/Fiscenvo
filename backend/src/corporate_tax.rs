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
//! - Interest (Art. 30; MD 126/2023): above the de minimis, net interest is deductible up to the higher of AED 12m and
//!   30% of EBITDA; the rest is carried forward ten Tax Periods, used oldest first.
//! - Foreign tax credit (Art. 47): per source of income, up to the UAE tax on that income.
//! - R&D Tax Credit (Art. 44(3); Cabinet Decision 215/2025, Ministerial Decision 24/2026): after the foreign tax credit,
//!   oldest first, the rest carried forward; clawed back as MD 24/2026 Art. 16(2) says (`rd_credit`).
//! - Participations (Art. 22-23, `participations`), the realisation basis (Art. 20(3)), transfer pricing adjustments
//!   (Art. 34, 36) and losses transferred between group companies (Art. 38).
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
use uuid::Uuid;

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{self, ProfitAndLoss};
use crate::registry::Rotated;
use crate::validate::{Errors, Input as Body};
use crate::{participations, qfzp, transfer_pricing};

pub const ZERO_RATE_BAND: i64 = 375_000;
/// The rate above the band (CT Law Art. 3(1)(b); Cabinet Decision 116/2022).
pub const RATE: Decimal = Decimal::from_parts(9, 0, 0, false, 2);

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

/// CT Law Art. 20(6), CTGACS1 §4.2.5. Reconcile what was already recognised
/// when changing accounting method without altering either set of books.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct BasisChange {
    pub from: Basis,
    pub adjustment: Decimal,
    pub approval_required: bool,
}

#[derive(Default)]
pub(crate) struct BasisHistory {
    previous: Option<Basis>,
    accrual_less_cash: Decimal,
    /// The period before was in a Tax Group.
    pub grouped: bool,
}

impl BasisHistory {
    pub fn bring_forward(&mut self, r: &Result, books: &ledger::Books, profile: &Profile, start: Date, end: Date) {
        // Old snapshots have no parallel-basis comparison. Derive only their
        // timing difference and leave their filed income and loss relief alone.
        let difference = r.timing_difference.unwrap_or_else(|| {
            let profit = |basis| {
                let pl = books.profit_and_loss(start, end, basis);
                pl.profit_before_tax + add_backs(&pl.tax, &BTreeMap::new()).total()
            };
            profit(ledger::Basis::Accrual) - profit(ledger::Basis::Cash)
        });
        // What the realisation basis leaves out of the accrual basis was not taxed there (Art. 20(3)).
        let untaxed = r.accrual_unrealised.unwrap_or_else(|| match r.basis {
            Basis::Accrual => r.unrealised_excluded,
            Basis::Cash => {
                let pl = books.profit_and_loss(start, end, ledger::Basis::Accrual);
                round2(unrealised(books, &pl, profile.realisation_on(start), start))
            }
        });
        self.accrual_less_cash += difference - untaxed;
        self.previous = Some(r.basis);
        self.grouped = false;
    }

    /// The choices of the period after these. Right after a Tax Group they go on with the group's basis, the accrual one
    /// (MD 301/2024 Art. 13): a later period may change it as any other (Art. 20(6)).
    pub fn choices<'a>(&self, period: &'a PeriodInputs) -> std::borrow::Cow<'a, PeriodInputs> {
        if self.grouped {
            std::borrow::Cow::Owned(PeriodInputs { basis: Some(Basis::Accrual), ..period.clone() })
        } else {
            std::borrow::Cow::Borrowed(period)
        }
    }

    /// What a company on the cash basis so far brings into its first period of a Tax Group, always on the accrual basis.
    pub fn accrual_brought_in(&self) -> Decimal {
        if self.previous == Some(Basis::Cash) { round2(self.accrual_less_cash) } else { Decimal::ZERO }
    }

    pub fn apply(&self, input: &mut Input) {
        let basis = compute_basis(input);
        input.basis_change = self.previous.filter(|b| *b != basis).map(|from| {
            let amount = if basis == Basis::Accrual { self.accrual_less_cash } else { -self.accrual_less_cash };
            BasisChange {
                from,
                adjustment: round2(if amount.is_zero() { Decimal::ZERO } else { amount }),
                // Moving above the cash ceiling requires accrual in the absence of an exception.
                approval_required: from == Basis::Cash
                    && input
                        .cash
                        .as_ref()
                        .is_some_and(|c| c.revenue <= Decimal::from(CASH_BASIS_LIMIT) || input.cash_basis_approved),
            }
        });
    }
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
    /// Costs of earning exempt income (Art. 28(2)(b)), entered by the user (adjustment `exempt_income_costs`).
    pub exempt_income_costs: Decimal,
    /// Interest on loans from Related Parties that is not deductible (Art. 31; return field 9.2.6), entered by the user.
    pub interest_specific: Decimal,
    /// Other add-backs entered by the user.
    pub other: Decimal,
    /// Errors of earlier Tax Periods with a tax impact of AED 10,000 or less, corrected here (return fields 9.5.1-9.5.4,
    /// FTA guide CTGTXR1 §9.5; `filings::CtError`).
    pub prior_period_errors: Decimal,
    /// Upward transfer pricing adjustments from the values recorded in the return: Related Party transactions brought
    /// to arm's length (Art. 34; return field 16.1.9) and payments to Connected Persons above Market Value (Art. 36;
    /// 16.2.7). `transfer_pricing::Schedule`.
    pub transfer_pricing: Decimal,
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
            + self.transfer_pricing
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
    /// Depreciation and amortisation that Taxable Income deducts, for EBITDA (MD 126/2023 Art. 9(1)(b);
    /// `deducted_depreciation`).
    pub depreciation: Decimal,
    /// Income from participations excluding UAE dividends (Art. 23; `participations::exempt`): gains less losses.
    pub participation: Decimal,
    /// Unrealised gains (positive) less losses the realisation basis election takes out (Art. 20(3); `unrealised`), without
    /// those of a participation that leave Taxable Income as exempt.
    pub unrealised: Decimal,
    /// Those of a participation: in `participation`, and on the accounts of the election (`participation_lines`).
    #[serde(skip)]
    pub unrealised_exempt: Decimal,
    /// Participations with an impairment or exchange difference those accounts may hold too (`participations::Line::unclear`):
    /// the user is asked.
    #[serde(skip)]
    pub unclear: Vec<uuid::Uuid>,
    /// What transfers between members of a Tax Group left out of its income, taken in when one of the two leaves it
    /// (Art. 42(9)-(10); `tax_group::Transfer`).
    #[serde(skip)]
    pub group_transfers: Decimal,
    /// Art. 34(1) downward transfer pricing adjustments (CTP011).
    pub tp_downward: Decimal,
    /// Of `revenue`, what brings it to market value (Directive 9/2026).
    #[serde(skip)]
    pub tp_revenue: Decimal,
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
pub(crate) mod iso_date {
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

pub(crate) mod iso_dates {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::Date;

    #[derive(serde::Serialize, Deserialize)]
    struct Day(#[serde(with = "super::iso_date")] Date);

    pub fn serialize<S: Serializer>(days: &[Date], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(days.iter().map(|d| Day(*d)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Date>, D::Error> {
        Ok(Vec::<Day>::deserialize(d)?.into_iter().map(|x| x.0).collect())
    }
}

/// `iso_date` of days that each have an amount.
pub(crate) mod dated_amounts {
    use rust_decimal::Decimal;
    use serde::{Deserialize, Deserializer, Serializer};
    use time::Date;

    #[derive(serde::Serialize, Deserialize)]
    struct Dated(#[serde(with = "super::iso_date")] Date, Decimal);

    pub fn serialize<S: Serializer>(list: &[(Date, Decimal)], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(list.iter().map(|x| Dated(x.0, x.1)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(Date, Decimal)>, D::Error> {
        Ok(Vec::<Dated>::deserialize(d)?.into_iter().map(|x| (x.0, x.1)).collect())
    }
}

pub(crate) mod iso_date_opt {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::Date;

    pub fn serialize<S: Serializer>(d: &Option<Date>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => super::iso_date::serialize(d, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Date>, D::Error> {
        #[derive(Deserialize)]
        struct Day(#[serde(with = "super::iso_date")] Date);
        Ok(Option::<Day>::deserialize(d)?.map(|x| x.0))
    }
}

/// Unused tax losses carried forward, by the period they arose in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LossBlock {
    #[serde(with = "iso_date")]
    pub origin_end: Date,
    pub amount: Decimal,
}

/// The Tax Periods a disallowed Net Interest Expenditure may be deducted in after its own (Art. 30(4)).
pub const INTEREST_CARRY_PERIODS: u8 = 10;

/// Net Interest Expenditure disallowed in the Tax Period ending `origin_end`, still to deduct in `periods_left` of the
/// next Tax Periods (Art. 30(4)); none left: it expired at the end of the last one (return field 19.3.4).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct InterestBlock {
    #[serde(with = "iso_date")]
    pub origin_end: Date,
    pub amount: Decimal,
    pub periods_left: u8,
}

/// Keep the inputs to Schedule 19 with the approved figures. The EBITDA floor and the
/// oldest-first deduction discard information needed to correct income later.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct InterestInputs {
    expense: Decimal,
    income: Decimal,
    current: Decimal,
    /// Bank and insurer contributions remain taxable but are outside group EBITDA.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub(crate) excluded_income: Decimal,
    depreciation: Decimal,
    de_minimis: Decimal,
    pub(crate) brought_in: Vec<InterestBlock>,
    /// Older schedules recorded the total used without its origin dates. Never invent dates for it.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    undated_used: Decimal,
}

/// The General Interest Deduction Limitation Rule for one Tax Period, as Schedule 19 of the return shows it (CTGTXR1
/// §19.2-19.3; Art. 30; MD 126/2023 Art. 8-9).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct InterestCap {
    /// 19.2.1-19.2.2: interest expenditure (less what Art. 31 disallows, Art. 30(5)) and income of the period.
    pub expense: Decimal,
    pub income: Decimal,
    /// 19.2.3: disallowed Net Interest Expenditure brought forward, still within its ten periods.
    pub brought_forward: Decimal,
    /// 19.2.4: Net Interest Expenditure with what was brought forward.
    pub net: Decimal,
    /// 19.2.5: taxable income before this rule and losses, plus the period's net interest and depreciation (nil if
    /// negative).
    pub ebitda: Decimal,
    /// 19.2.6: the higher of AED 12m (in proportion for a period of more or less than 12 months) and 30% of EBITDA.
    pub limit: Decimal,
    /// The limitation applies: net interest above the de minimis (Art. 30(3); MD 126/2023 Art. 8(1)).
    pub applies: bool,
    /// 19.2.7-19.2.9: deductible, disallowed of this period's own, brought forward deducted now.
    pub deductible: Decimal,
    pub disallowed: Decimal,
    pub brought_forward_used: Decimal,
    /// 19.3.4: brought forward more than ten periods ago and never deducted.
    pub expired: Decimal,
    /// 19.3.8: carried into the next period.
    pub carried_forward: Decimal,
    /// What the rule changes taxable income by: plus what is disallowed, minus what was brought forward and deducted.
    pub adjustment: Decimal,
}

/// A source of foreign income in the period and the foreign tax paid on it (Art. 47; return Schedule "Foreign Tax
/// Credit"). Amounts in AED.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ForeignSource {
    /// Where the income arose, ISO alpha-2; empty for the single amount returns held before sources existed.
    pub country: String,
    /// The foreign income included in this period's taxable income; `None`: not given (that single amount), limited by
    /// the whole tax as it was.
    pub income: Option<Decimal>,
    pub tax_paid: Decimal,
    /// What proves the tax paid (Art. 47(4)): a certificate, an assessment.
    pub evidence: Option<String>,
}

/// One source's credit: the foreign tax paid up to the UAE tax attributable to its income.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ForeignCredit {
    pub country: String,
    pub income: Decimal,
    pub tax_paid: Decimal,
    /// The period's tax at its average rate on this income (tax x income / taxable income).
    pub attributable: Decimal,
    pub credit: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unused: Option<Decimal>,
}

/// The R&D Tax Credit (Cabinet Decision 215/2025, "CD"; Ministerial Decision 24/2026, "MD"): Tax Periods starting on or
/// after 1 January 2026 (CD Art. 13; MD Art. 17).
pub fn rd_from() -> Date {
    date(2026, Month::January, 1)
}
/// A project's qualifying spend in a Tax Period, before the staff uplift, below which it earns nothing (CD Art. 5(3)(b)).
pub const RD_PROJECT_MIN: i64 = 500_000;
/// Staff Costs are uplifted by 30% for overheads (MD Art. 8(3)).
pub const RD_STAFF_UPLIFT: Decimal = Decimal::from_parts(30, 0, 0, false, 2);
/// MD Art. 2(1): each slice of the period's qualifying expenditure, up to the amount, earns its rate when the average R&D
/// Staff reach the minimum. Nothing above AED 5m: at most AED 2m of credit per entity or Tax Group and period.
pub const RD_TIERS: [(i64, i64, Decimal); 3] = [
    (1_000_000, 2, Decimal::from_parts(15, 0, 0, false, 2)),
    (2_000_000, 6, Decimal::from_parts(35, 0, 0, false, 2)),
    (5_000_000, 14, Decimal::from_parts(50, 0, 0, false, 2)),
];
/// Years from the end of the Tax Period of the last claim in which applying Small Business Relief, becoming a Qualifying
/// Free Zone Person or ceasing to be a Taxable Person claws the used credits back (MD Art. 16(2)).
pub const RD_CLAWBACK_YEARS: i32 = 5;

/// One R&D Project's qualifying spend in a Tax Period, AED, as the return claims it (CD Art. 5; MD Art. 8-11). Costs
/// capitalised for an internally generated intangible go under their own category (CD Art. 5(1)(f)).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdSpend {
    pub project_id: Uuid,
    /// Staff Costs of the R&D Staff's time on it, before the uplift (MD Art. 8).
    pub staff_costs: Decimal,
    pub consumables: Decimal,
    pub subcontracting: Decimal,
    /// The arm's length share contributed under a Cost Contribution Arrangement (MD Art. 11).
    pub cost_contribution: Decimal,
    /// The common Cost Contribution Arrangement and the FTEs already included in the claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrangement_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrangement_staff: Option<Decimal>,
}

impl RdSpend {
    pub fn amounts(&self) -> [(&'static str, Decimal); 4] {
        [
            ("staff_costs", self.staff_costs),
            ("consumables", self.consumables),
            ("subcontracting", self.subcontracting),
            ("cost_contribution", self.cost_contribution),
        ]
    }
}

/// A return's R&D Tax Credit claim, made in the return of the period the spend is incurred in (CD Art. 9(2)).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdClaim {
    /// Average R&D Staff of the period: each month's R&D Staff added up, divided by the months with R&D activity (MD
    /// Art. 2(4)).
    pub staff: Decimal,
    pub projects: Vec<RdSpend>,
    /// A Qualifying Free Zone Person: its income from the R&D activities is taxed at 9%, or it is subject to Top-up Tax
    /// (CD Art. 3(2)).
    pub qfzp_taxed: bool,
    /// The FTA accepted a claim made after the return's due date, in exceptional circumstances (CD Art. 9(3)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub accepted_late: bool,
}

impl RdClaim {
    /// MD 24/2026 Art. 2(3), (6). A contribution can span multiple projects.
    /// Each arrangement's staff is included once in this member's total.
    pub(crate) fn shared_staff(
        &self,
        required: bool,
    ) -> std::result::Result<BTreeMap<String, Decimal>, (usize, &'static str)> {
        let mut shared = BTreeMap::new();
        let mut total = Decimal::ZERO;
        for (i, p) in self.projects.iter().enumerate() {
            if p.arrangement_ref.is_none()
                && p.arrangement_staff.is_none()
                && (!required || p.cost_contribution.is_zero())
            {
                continue;
            }
            let Some(reference) = p.arrangement_ref.as_deref().map(crate::validate::fold).filter(|r| !r.is_empty())
            else {
                return Err((i, "arrangement_ref"));
            };
            let Some(count) = p.arrangement_staff else { return Err((i, "arrangement_staff")) };
            if p.cost_contribution <= Decimal::ZERO {
                return Err((i, "cost_contribution"));
            }
            match shared.insert(reference, count) {
                Some(other) if other != count => return Err((i, "arrangement_staff")),
                Some(_) => {}
                None => total = total.checked_add(count).ok_or((i, "arrangement_staff"))?,
            }
            if total > self.staff || count < Decimal::ZERO {
                return Err((i, "arrangement_staff"));
            }
        }
        Ok(shared)
    }
}

/// An unused R&D Tax Credit by the Tax Period it arose in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RdBlock {
    #[serde(with = "iso_date")]
    pub origin_end: Date,
    pub amount: Decimal,
}

/// The last Tax Period that claimed a credit, and whether a Qualifying Free Zone Person claimed it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RdLastClaim {
    #[serde(with = "iso_date")]
    pub end: Date,
    pub qfzp: bool,
}

/// What the R&D Tax Credit hands from one Tax Period to the next: the unused credits, oldest first, never expiring (CD
/// Art. 6(3)); what was used so far and the last claim, for the claw-back.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdCarry {
    pub credits: Vec<RdBlock>,
    pub used: Decimal,
    pub last_claim: Option<RdLastClaim>,
}

impl RdCarry {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One project of the schedule: its spend, the uplift on its staff costs, and whether it reaches the minimum.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdLine {
    #[serde(flatten)]
    pub spend: RdSpend,
    /// The spend without the uplift: AED 500,000 or more counts (CD Art. 5(3)(b)).
    pub spend_total: Decimal,
    pub uplift: Decimal,
    pub meets_minimum: bool,
}

/// A slice of the expenditure at its rate (MD Art. 2(1), (7)).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdTier {
    pub portion: Decimal,
    pub rate: Decimal,
    pub credit: Decimal,
}

/// The period's R&D Tax Credit as the return shows it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdSchedule {
    pub lines: Vec<RdLine>,
    /// Qualifying R&D Expenditure of the projects at the minimum, uplift included.
    pub expenditure: Decimal,
    pub staff: Decimal,
    pub tiers: Vec<RdTier>,
    /// The credit of this period's claim.
    pub credit: Decimal,
    /// Why the claim earns nothing: `not_taxable` (CD Art. 4(1)), `period_before_2026`, `natural_person`,
    /// `small_business_relief`, `qualifying_free_zone_person`, `staff_below_minimum`, `no_project_at_minimum`.
    pub blockers: Vec<String>,
    pub brought_forward: Decimal,
    /// Credits carried in and lost: ownership changed (MD Art. 5) or a claw-back.
    pub forfeited: Decimal,
    pub used: Decimal,
    /// Preserve origins even when the entire block was used. A disclosure can restore it later.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_from: Vec<RdBlock>,
    pub carried_forward: Decimal,
    /// Credits used in earlier periods, to repay (MD Art. 16(2)).
    pub clawback: Decimal,
    /// Nothing carried in passes this period, not even a credit a disclosure of an earlier one restores since
    /// (`rd_through`): `continuity` (ownership, MD Art. 5(1)) or `clawback` (MD Art. 16(2), which also starts the credit
    /// used afresh). Left out when it passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_lost: Option<String>,
}

/// The last day of the claw-back window of a claim for the Tax Period ending `end` (MD Art. 16(2)); 29 February gives 28.
pub fn rd_clawback_until(end: Date) -> Date {
    let year = end.year() + RD_CLAWBACK_YEARS;
    end.replace_year(year).unwrap_or_else(|_| date(year, Month::February, 28))
}

/// The credit on a period's qualifying expenditure, uplift included, with its average R&D Staff (MD Art. 2(1), (7)):
/// each slice at its rate when the staff reach its minimum, else at the highest rate whose minimum they reach; nothing
/// below 2 staff or above AED 5m. Each slice is rounded to the fils; the credit is their sum.
pub fn rd_tiers(expenditure: Decimal, staff: Decimal) -> Vec<RdTier> {
    let (mut out, mut lower, mut rate) = (Vec::new(), Decimal::ZERO, None);
    for (upper, min, r) in RD_TIERS {
        let upper = Decimal::from(upper);
        if staff >= Decimal::from(min) {
            rate = Some(r);
        }
        let portion = round2((expenditure.min(upper) - lower).max(Decimal::ZERO));
        lower = upper;
        if let Some(rate) = rate.filter(|_| portion > Decimal::ZERO) {
            out.push(RdTier { portion, rate, credit: round2(portion * rate) });
        }
    }
    out
}

/// A Tax Loss transferred between two companies of the user's group for one Tax Period (Art. 38; return schedules 17.2
/// and 17.3), written into both companies' returns by `tax_group::put_loss_transfer` only.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LossTransfer {
    /// "in" (received from `company`) or "out" (transferred to it).
    pub direction: String,
    pub company: Uuid,
    pub name: String,
    pub trn: Option<String>,
    pub amount: Decimal,
    /// The common ownership declared (Art. 38(1)(c)), in percent.
    pub ownership: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_since: Option<String>,
}

/// An amount of Tax Losses transferred away, out of those of the Tax Periods starting on or after `from`, the day the common
/// ownership has held (Art. 38(1)(d)); out of any without it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Given {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "iso_date_opt")]
    pub from: Option<Date>,
    pub amount: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Input {
    #[serde(with = "iso_date")]
    pub start: Date,
    #[serde(with = "iso_date")]
    pub end: Date,
    pub entity: Entity,
    /// The person's first Tax Period or a transition period (may be 6 to 18 months).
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis_change: Option<BasisChange>,
    pub accrual: BasisFigures,
    /// Figures on the cash basis, when the books can produce them.
    pub cash: Option<BasisFigures>,
    pub sbr_elected: bool,
    pub prior_periods: Vec<PriorPeriod>,
    pub losses: Vec<LossBlock>,
    /// At least 50% of ownership unchanged, or the same or a similar business carried on (Art. 39); the same answer for
    /// the R&D credits carried in (MD 24/2026 Art. 5(1)).
    pub loss_continuity: bool,
    /// Shares listed on a Recognised Stock Exchange: neither continuity is tested (Art. 39(3); MD 24/2026 Art. 5(2)).
    #[serde(default)]
    pub listed: bool,
    /// Foreign income and the foreign tax paid on it, per source (Art. 47).
    pub foreign_tax: Vec<ForeignSource>,
    /// Disallowed Net Interest Expenditure of earlier periods, oldest first (Art. 30(4)).
    pub interest_carried: Vec<InterestBlock>,
    /// Tax Losses another company transfers to this one for this period, and this one transfers away (Art. 38).
    pub losses_received: Decimal,
    pub losses_transferred: Vec<Given>,
    /// A Bank or Insurance Provider: the interest limitation rule does not apply (Art. 30(6)).
    pub interest_excluded: bool,
    /// Tax Group: members' pre-grouping losses usable this period, already limited to the income
    /// attributable to each member (CT Law Art. 42(3); MD 301/2024 Art. 7). Used before the pool;
    /// what is not used stays with the members, outside the pool.
    pub pre_grouping: Decimal,
    /// Net income attributable to subsidiaries by the first day of their membership.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "dated_amounts")]
    pub joined_income: Vec<(Date, Decimal)>,
    /// An Exempt Person's approved exemption takes effect on this day (Art. 4(4)); `exemption_pending`: applied for
    /// (or not yet dated), so the tax is still computed.
    #[serde(default, with = "iso_date_opt")]
    pub exempt_from: Option<Date>,
    pub exemption_pending: bool,
    /// The R&D Tax Credit claimed in this period's return, on pre-approved projects only (`rd_credit`).
    pub rd: Option<RdClaim>,
    pub rd_carried: RdCarry,
    /// The end of the latest earlier Tax Period from whose start the shareholder register shows that the same persons did
    /// not hold at least 50% to the end of this one: losses and R&D credits that arose then or before do not pass, later
    /// ones do (each is tested from the start of the period it arose in: Art. 39(1)(a); MD 24/2026 Art. 5(1)(a)). `None`
    /// without such a period, or when the return answers the question itself (`loss_continuity`).
    #[serde(default, with = "iso_date_opt")]
    pub continuity_cut: Option<Date>,
    /// The return holding the claim is submitted after its due date (CD 215/2025 Art. 9(3)).
    #[serde(default)]
    pub rd_late: bool,
    /// `LossBlock::origin_end` of losses whose own Tax Period is not known: a transfer out of the losses since a day takes
    /// none of them (Art. 38(1)(d)).
    #[serde(default, with = "iso_dates")]
    pub undated: Vec<Date>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Result {
    /// False when no Corporate Tax applies (period before 1 June 2023, natural person under AED 1m).
    pub taxable_person: bool,
    pub basis: Basis,
    /// This period only, before any opening adjustment. Freeze both methods' timing difference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_difference: Option<Decimal>,
    /// Of it, the unrealised gains less losses the accrual basis leaves out of Taxable Income, whichever basis applied.
    /// Results kept before leave it out (`BasisHistory::bring_forward`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accrual_unrealised: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis_change: Option<BasisChange>,
    pub revenue: Decimal,
    /// A natural person's business turnover of the calendar year: Small Business Relief takes the higher of the two
    /// (`relief_revenue`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turnover: Option<Decimal>,
    pub accounting_income: Decimal,
    pub add_backs: Decimal,
    pub exempt_income: Decimal,
    pub other_deductions: Decimal,
    /// Signed result at 0% under Art. 3(2), removed before applying interest and loss relief.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub qualifying_income: Decimal,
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
    /// Kept for replay and corrections after a change of membership (Art. 42(4)).
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "dated_amounts")]
    pub joined_income: Vec<(Date, Decimal)>,
    pub loss_created: Decimal,
    pub losses_forfeited: Decimal,
    /// The part lost by individual members, independent of the group pool.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub pre_grouping_forfeited: Decimal,
    /// Pool to carry into the next period.
    pub losses_after: Vec<LossBlock>,
    /// The pool brought in, by the period each loss arose in: a disclosure gives back what the period used with its
    /// dates (`brought_in`). Results before it was kept leave it out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub losses_brought_in: Vec<LossBlock>,
    /// A disclosure's: losses this period takes for errors a later filed return corrected. That return added them to its
    /// own income, so they are handed on all the same (`handed_on`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub losses_settled: Vec<LossBlock>,
    /// Ownership continuity failed (Art. 39): nothing carried in passes this period, a loss restored since neither.
    /// Always written, so a result from before it is told apart (`filings::ct_result`).
    #[serde(default)]
    pub continuity_failed: bool,
    /// `Input::continuity_cut` as applied: a loss or credit that arose in a Tax Period ending on or before it does not pass
    /// this period, nor does one a disclosure of such a period restores since (`passes`).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "iso_date_opt")]
    pub continuity_cut: Option<Date>,
    /// The Tax Period's first day and whether it was a Qualifying Free Zone Person, which an R&D credit a later disclosure
    /// brings in is clawed back by (`carried_lost`). Results kept before leave them out.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "iso_date_opt")]
    pub start: Option<Date>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub qualifying_free_zone: bool,
    pub taxable_income: Decimal,
    pub zero_rate_band: Decimal,
    pub tax: Decimal,
    pub foreign_tax_credit: Decimal,
    pub payable: Decimal,
    /// What tax would be without the SBR election (to compare), when SBR applies.
    pub tax_without_sbr: Option<Decimal>,
    /// Warning codes for the user (accountant to review).
    pub warnings: Vec<String>,
    // Fields below are left out while empty: results approved before they existed compare equal.
    /// The interest limitation, when it applies or interest was brought forward or expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interest: Option<InterestCap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interest_inputs: Option<InterestInputs>,
    /// Disallowed Net Interest Expenditure to carry into the next period.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interest_after: Vec<InterestBlock>,
    /// The credit of each source of foreign income with an income given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_credits: Vec<ForeignCredit>,
    /// What the participation exemption, the realisation basis and transfer pricing (upward less downward)
    /// change taxable income by, as `BasisFigures` hold them.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub participation_exempt: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub unrealised_excluded: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub tp_adjustment: Decimal,
    /// Income of transfers between members taken in when one left the Tax Group (`BasisFigures::group_transfers`).
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub group_transfers: Decimal,
    /// Art. 38: losses received and used (17.2.3), received beyond the cap (lost, CTGTXR1 17.3.4), transferred (17.3.4).
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub losses_received: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub losses_received_unused: Decimal,
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub losses_transferred: Decimal,
    /// The same by transfer, in the return's order. Results kept before leave it out (`given`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<Given>,
    /// The R&D Tax Credit used against this period's tax, after the foreign tax credit (Art. 44(3)), its schedule, and
    /// what it carries into the next period.
    #[serde(default, skip_serializing_if = "Decimal::is_zero")]
    pub rd_tax_credit: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rd: Option<RdSchedule>,
    #[serde(default, skip_serializing_if = "RdCarry::is_empty")]
    pub rd_after: RdCarry,
    /// Before any Art. 16 event, for a disclosure that changes the SBR election.
    #[serde(default, skip_serializing_if = "RdCarry::is_empty")]
    pub rd_brought_in: RdCarry,
}

impl Result {
    /// The revenue Small Business Relief tests (Art. 21(1)(a)), in this period and as an earlier one of later periods: a
    /// natural person's other businesses count, so the higher of these books' and the turnover declared.
    pub(crate) fn relief_revenue(&self) -> Decimal {
        self.revenue.max(self.turnover.unwrap_or_default())
    }

    /// A loss or R&D credit that arose in the Tax Period ending `origin` meets this period's ownership test, as far as the
    /// shareholder register decided it (`continuity_cut`).
    pub(crate) fn passes(&self, origin: Date) -> bool {
        self.continuity_cut.is_none_or(|cut| origin > cut)
    }

    /// Nothing carried in passes this period: its continuity failed. Results kept before `continuity_failed` said so by
    /// the losses they forfeited, which since `continuity_cut` may be only the older ones; a Tax Group member's own
    /// pre-grouping losses lost (`pre_grouping_forfeited`) leave the group's pool alone.
    pub(crate) fn lost_all(&self) -> bool {
        self.continuity_failed || (self.losses_forfeited > self.pre_grouping_forfeited && self.continuity_cut.is_none())
    }

    /// The transfers it made; those of a result kept before each had its day, out of any loss.
    pub(crate) fn given(&self) -> Vec<Given> {
        if self.transfers.is_empty() && !self.losses_transferred.is_zero() {
            return vec![Given { from: None, amount: self.losses_transferred }];
        }
        self.transfers.clone()
    }

    /// The losses the next Tax Period carries in.
    pub(crate) fn handed_on(&self) -> Vec<LossBlock> {
        self.losses_after.iter().chain(&self.losses_settled).cloned().collect()
    }
}

fn date(y: i32, m: Month, d: u8) -> Date {
    Date::from_calendar_date(y, m, d).expect("valid date")
}

/// First and last day that Small Business Relief can cover (MD 73/2023 Art. 2 as amended by MD 131/2026).
pub fn sbr_window() -> (Date, Date) {
    (date(2023, Month::June, 1), date(2029, Month::December, 31))
}

/// Art. 37(3), Art. 69 and CTP003. Migrated years may predate the
/// books, but cannot end before the first possible taxable year.
pub(crate) fn valid_loss_origin(entity: Entity, first: Option<(Date, Date)>, end: Date) -> bool {
    first.is_none_or(|(_, last)| end >= last)
        && match entity {
            Entity::NaturalPerson => end.year() >= 2024 && end.month() == Month::December && end.day() == 31,
            Entity::Juridical => end >= date(2023, Month::November, 30),
        }
}

pub(crate) fn prior_above_limit(history: &[PriorPeriod], before: Date) -> bool {
    history
        .iter()
        .any(|p| p.start >= sbr_window().0 && p.end < before && p.revenue > Decimal::from(SMALL_BUSINESS_LIMIT))
}

/// Compare the first day after the inclusive interval with the calendar anniversaries.
/// Counting touched months overstates the length when the first one is partial (CTP003).
pub(crate) fn period_length(start: Date, end: Date, min: u32, max: u32) -> bool {
    let Some(next) = end.next_day() else { return false };
    crate::sales::add_months(start, min).is_some_and(|d| next >= d)
        && crate::sales::add_months(start, max).is_some_and(|d| next <= d)
}

/// A natural person's Tax Period is the Gregorian calendar year from 2024 (CTGRNP1 §3.3.2).
pub(crate) fn natural_period(start: Date, end: Date) -> bool {
    start.year() >= 2024 && start.ordinal() == 1 && period_length(start, end, 12, 12)
}

pub fn compute(inp: &Input) -> Result {
    compute_period(inp, None)
}

/// CTGFZP1 §§5.4-5.5. Apply the limitation and losses to taxable operations alone.
/// Interest expense here is net of any specific disallowance (Art. 30(5)).
pub(crate) fn compute_period(
    inp: &Input,
    free_zone: Option<(&mut qfzp::Result, &BTreeMap<String, Decimal>)>,
) -> Result {
    compute_with_attribution(inp, free_zone, Decimal::ZERO, |_| (inp.pre_grouping, inp.joined_income.clone()))
}

/// Only a Tax Group needs to attribute the deductible interest before working
/// out how much pre-grouping loss is available (CTGTGR1 §9.2.3).
pub(crate) fn compute_with_attribution(
    inp: &Input,
    mut free_zone: Option<(&mut qfzp::Result, &BTreeMap<String, Decimal>)>,
    excluded_income: Decimal,
    attribute: impl FnOnce(Option<&InterestCap>) -> (Decimal, Vec<(Date, Decimal)>),
) -> Result {
    let zero = round2(Decimal::ZERO);
    let mut out = Result {
        zero_rate_band: round2(Decimal::from(ZERO_RATE_BAND)),
        // Art. 37(1). A Tax Loss can only relieve a subsequent Tax Period.
        losses_after: inp
            .losses
            .iter()
            .filter(|l| l.origin_end < inp.start && l.amount > Decimal::ZERO)
            .cloned()
            .collect(),
        interest_after: inp.interest_carried.clone(),
        rd_after: inp.rd_carried.clone(),
        rd_brought_in: inp.rd_carried.clone(),
        foreign_tax_credit: zero,
        // Natural persons are not tested (Art. 39), nor listed companies (Art. 39(3); MD 24/2026 Art. 5(2)).
        continuity_cut: inp
            .continuity_cut
            .filter(|_| inp.loss_continuity && !inp.listed && inp.entity == Entity::Juridical),
        start: Some(inp.start),
        qualifying_free_zone: inp.qualifying_free_zone,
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
            rd_credit(inp, &mut out); // ceasing to be a Taxable Person may claw R&D credits back
            return out;
        }
        Some(from) if from <= inp.end => w.push("exemption_mid_period".into()),
        _ if inp.exemption_pending => w.push("exemption_pending".into()),
        _ => {}
    }
    let full_year = period_length(inp.start, inp.end, 12, 12);
    if inp.first_period && !period_length(inp.start, inp.end, 6, 18) {
        w.push("first_period_length".into());
    } else if !inp.first_period && !full_year {
        w.push("period_not_12_months".into());
    }
    if inp.entity == Entity::NaturalPerson {
        if !natural_period(inp.start, inp.end) {
            w.push("natural_person_calendar".into());
            (out.taxable_income, out.tax, out.payable) = (zero, zero, zero);
            return out;
        }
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
    out.basis_change = inp.basis_change;
    // Manual add-backs are common to both methods. Expense tags follow each
    // cost, so a private or non-deductible share is never reconciled twice.
    let adjusted =
        |f: &BasisFigures| f.accounting_income + f.add_backs.total() - round2(f.tp_downward.max(Decimal::ZERO));
    out.timing_difference = inp.cash.as_ref().map(|cash| round2(adjusted(&inp.accrual) - adjusted(cash)));
    let unrealised = inp.accrual.unrealised + inp.accrual.unrealised_exempt;
    out.accrual_unrealised = out.timing_difference.map(|_| round2(unrealised));
    if inp.accrual.revenue > Decimal::from(IFRS_FOR_SMES_LIMIT) {
        w.push("full_ifrs_and_audit_required".into());
    }

    // 3. Taxable income before losses: every adjustment, then the interest limitation, which comes after all of them
    // and before the loss rules (FTA guide CTGIDL1 §4.1; MD 126/2023 Art. 10).
    out.revenue = round2(f.revenue);
    out.turnover = inp.turnover.filter(|_| inp.entity == Entity::NaturalPerson);
    out.accounting_income = round2(f.accounting_income);
    out.add_backs = f.add_backs.total();
    out.exempt_income = round2(f.exempt_income);
    out.other_deductions = round2(f.other_deductions.max(Decimal::ZERO));
    out.participation_exempt = round2(f.participation);
    out.unrealised_excluded = round2(f.unrealised);
    out.group_transfers = round2(f.group_transfers);
    let downward = round2(f.tp_downward.max(Decimal::ZERO));
    out.tp_adjustment = round2(f.add_backs.transfer_pricing) - downward;
    let before_interest = round2(
        out.accounting_income + out.add_backs + out.basis_change.map_or(Decimal::ZERO, |c| c.adjustment)
            - out.exempt_income
            - out.other_deductions
            - out.participation_exempt
            - out.unrealised_excluded
            - downward
            + out.group_transfers,
    );
    let mut taxable;
    let (f, before_interest) = if let Some((q, adj)) = &mut free_zone {
        let income = q.allocate(before_interest, adj.get("qfzp_non_qualifying_income").copied());
        out.zero_rate_band = zero;
        out.qualifying_income = q.qualifying_income;
        let part =
            |key: &str, amount: Decimal| adj.get(key).copied().unwrap_or_else(|| round2(amount * q.taxable_share()));
        taxable = f.clone();
        taxable.interest_expense = part("qfzp_interest_expense", f.interest_expense - f.add_backs.interest_specific);
        taxable.interest_income = part("qfzp_interest_income", f.interest_income);
        taxable.add_backs.interest_specific = Decimal::ZERO;
        taxable.net_interest = taxable.interest_expense - taxable.interest_income;
        taxable.depreciation = part("qfzp_depreciation", f.depreciation);
        (&taxable, income)
    } else {
        (f, before_interest)
    };
    // AED 12m, in proportion to the length of a Tax Period of more or less than 12 months (MD 126/2023 Art. 8(1), (3)):
    // a 12-month period of a leap year keeps the 12m.
    let days = Decimal::from((inp.end - inp.start).whole_days() + 1);
    let de_minimis =
        Decimal::from(INTEREST_DE_MINIMIS) * if full_year { Decimal::ONE } else { days / Decimal::from(365) };
    // Natural persons, banks and insurers are outside the rule (Art. 30(6)).
    let (cap, carried) = if inp.entity == Entity::Juridical && !inp.interest_excluded {
        let basis = InterestInputs {
            expense: round2(f.interest_expense - f.add_backs.interest_specific),
            income: round2(f.interest_income),
            current: round2(f.net_interest),
            excluded_income,
            depreciation: f.depreciation,
            de_minimis,
            brought_in: inp.interest_carried.clone(),
            undated_used: Decimal::ZERO,
        };
        let (cap, carried) = interest_cap(&basis, before_interest, inp.end);
        out.interest_inputs = Some(basis);
        (Some(cap), carried)
    } else {
        (None, inp.interest_carried.clone())
    };
    if cap.as_ref().is_some_and(|c| c.applies) {
        w.push("interest_limitation_applies".into());
    }
    let before = before_interest + cap.as_ref().map_or(zero, |c| c.adjustment);
    out.income_before_losses = before;

    // 4. Small Business Relief.
    let (from, to) = sbr_window();
    let limit = Decimal::from(SMALL_BUSINESS_LIMIT);
    let relief_revenue = out.revenue.max(out.turnover.unwrap_or_default()); // `Result::relief_revenue`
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
    if relief_revenue > limit {
        blockers.push("revenue_above_limit".into());
    }
    // Earlier Tax Periods count; financial years before CT started are not Tax Periods.
    if prior_above_limit(&inp.prior_periods, inp.start) {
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

    out.losses_available = round2(out.losses_after.iter().map(|l| l.amount).sum());
    out.losses_brought_in = out.losses_after.clone();
    let band = out.zero_rate_band;
    let tax_on = |ti: Decimal| round2((ti - band).max(Decimal::ZERO) * Decimal::new(9, 2));

    // 5. Losses and tax.
    let continuity = inp.loss_continuity || inp.listed || inp.entity == Entity::NaturalPerson;
    out.continuity_failed = !continuity;
    // Each loss is tested from the start of the period it arose in (Art. 39(1)(a)): the older ones may be lost alone.
    let cut = out.continuity_cut;
    let (losses, cut): (Vec<LossBlock>, Vec<LossBlock>) =
        out.losses_brought_in.iter().cloned().partition(|l| cut.is_none_or(|c| l.origin_end > c));
    let gone = round2(cut.iter().map(|l| l.amount).sum());
    let (pre_grouping, joined) = attribute(cap.as_ref());
    out.joined_income = joined;
    let a = apply_losses(
        losses.clone(),
        continuity,
        (pre_grouping, &out.joined_income),
        inp.losses_received,
        (&inp.losses_transferred, &inp.undated),
        inp.end,
        before,
    );
    let asked: Decimal = inp.losses_transferred.iter().map(|t| round2(t.amount.max(Decimal::ZERO))).sum();
    if out.sbr_applied {
        // Deemed nil taxable income; losses neither used nor created (MD 73/2023 Art. 4), deductions and loss relief
        // (interest limitation, transfers of losses) do not apply (Art. 21(2)).
        out.tax_without_sbr = Some(tax_on(a.taxable));
        // No interest limitation either: return line 19 is lines 1-18, nothing carried in is deducted.
        out.income_before_losses = before_interest;
        if before_interest < Decimal::ZERO {
            w.push("sbr_forfeits_loss".into());
        }
        if !(inp.losses_received.is_zero() && asked.is_zero()) {
            w.push("loss_transfer_under_sbr".into());
        }
        out.taxable_income = zero;
        out.losses_used = zero;
        out.loss_created = zero;
        // Earlier losses are kept only while continuity holds (CTL Art. 39), relief year or not.
        out.losses_forfeited = a.forfeited + gone;
        out.losses_after = if continuity { losses } else { Vec::new() };
        out.losses_received_unused = round2(inp.losses_received.max(Decimal::ZERO));
        out.tax = zero;
        out.interest_after = inp
            .interest_carried
            .iter()
            .filter(|b| b.periods_left > 0)
            .map(|b| InterestBlock { periods_left: b.periods_left - 1, ..b.clone() })
            .collect();
    } else {
        out.taxable_income = a.taxable;
        out.losses_used = a.used;
        out.pre_grouping_used = a.pre;
        out.loss_created = a.created;
        out.losses_forfeited = a.forfeited + gone;
        out.losses_after = a.after;
        out.losses_received = a.received;
        out.losses_received_unused = a.received_unused;
        out.losses_transferred = total_given(&a.transferred);
        out.transfers = a.transferred;
        out.tax = tax_on(a.taxable);
        out.interest_after = carried;
        out.interest = cap.filter(|c| c.applies || !c.brought_forward.is_zero() || !c.expired.is_zero());
        if a.received_unused > Decimal::ZERO {
            w.push("loss_transfer_unused".into());
        }
        if out.losses_transferred < asked {
            w.push("loss_transfer_exceeds_available".into());
        }
    }
    if out.losses_forfeited > Decimal::ZERO {
        w.push("losses_forfeited_continuity".into());
    }
    if !out.sbr_applied && out.sbr_eligible && out.tax > Decimal::ZERO {
        w.push("sbr_available".into());
    }
    if let Some((q, _)) = free_zone {
        q.taxable_non_qualifying = out.taxable_income;
        q.tax = Some(out.tax);
    }
    settle(inp, &mut out);
    out
}

/// The period's tax settled in the order of Art. 44 (as replaced by Federal Decree-Law 28/2025): the foreign tax credit
/// (Art. 47; Withholding Tax is levied at 0%, so it has no credit), then the R&D Tax Credit (Art. 44(3)); the rest is
/// payable. The taxable component of Free Zone income is already allocated at this point.
pub fn settle(inp: &Input, out: &mut Result) {
    rd_credit(inp, out);
    settle_available(out, &inp.foreign_tax);
}

/// The R&D Tax Credit of one Tax Period (CD 215/2025, MD 24/2026; docs/CORPORATE-TAX.md "R&D tax credit"):
/// - claw-back (MD Art. 16(2)): within five years of the end of the last period with a claim, a period that applies
///   Small Business Relief, is a Qualifying Free Zone Person when that claim was not, or is no longer a Taxable Person
///   repays every credit used and loses the rest;
/// - carried credits are lost when ownership continuity fails (MD Art. 5(1));
/// - the claim: projects of at least AED 500,000 before the uplift (CD Art. 5(3)(b)), staff costs uplifted by 30% (MD
///   Art. 8(3)), the tiers of MD Art. 2; none in a period before 2026, for a natural person (CD Art. 1: juridical
///   persons), with Small Business Relief (CD Art. 4(2)), or for a Qualifying Free Zone Person whose R&D income is not
///   taxed at 9% (CD Art. 3(2));
/// - use against the tax left after the foreign tax credit, oldest first (CD Art. 6(2)), the period's own credit before
///   anything is carried forward (Art. 6(1), (3)); never refunded (MD Art. 2(2)).
fn rd_credit(inp: &Input, out: &mut Result) {
    out.warnings.retain(|w| !w.starts_with("rd_"));
    (out.rd_tax_credit, out.rd_after, out.rd) = (Decimal::ZERO, inp.rd_carried.clone(), None);
    if inp.rd.is_none() && inp.rd_carried.is_empty() {
        return;
    }
    let total = |b: &[RdBlock]| round2(b.iter().map(|b| b.amount).sum());
    let RdCarry { mut credits, mut used, mut last_claim } = inp.rd_carried.clone();
    let mut s = RdSchedule { brought_forward: total(&credits), ..Default::default() };
    let event = !out.taxable_person
        || out.sbr_applied
        || (inp.qualifying_free_zone && last_claim.as_ref().is_some_and(|c| !c.qfzp));
    if event && last_claim.as_ref().is_some_and(|c| inp.start <= rd_clawback_until(c.end)) {
        s.carried_lost = Some("clawback".into());
        (s.clawback, s.forfeited) = (round2(used), total(&credits));
        (credits, used, last_claim) = (Vec::new(), Decimal::ZERO, None);
        // Repaying applies only to credit used; what was never used is only lost.
        for (amount, code) in [(s.clawback, "rd_clawback"), (s.forfeited, "rd_forfeited_clawback")] {
            if amount > Decimal::ZERO {
                out.warnings.push(code.into());
            }
        }
    } else if !inp.loss_continuity && !inp.listed {
        // Recorded with nothing carried in too: a credit restored since must not pass either.
        s.carried_lost = Some("continuity".into());
        if !credits.is_empty() {
            s.forfeited = total(&credits);
            credits.clear();
            out.warnings.push("rd_forfeited_continuity".into());
        }
    } else {
        // Each credit is tested from the start of the period it arose in (MD 24/2026 Art. 5(1)(a)).
        let (kept, lost): (Vec<RdBlock>, Vec<RdBlock>) = credits.into_iter().partition(|b| out.passes(b.origin_end));
        credits = kept;
        if !lost.is_empty() {
            s.forfeited = total(&lost);
            out.warnings.push("rd_forfeited_continuity".into());
        }
    }
    if let Some(c) = &inp.rd {
        let minimum = Decimal::from(RD_PROJECT_MIN);
        for p in &c.projects {
            let spend_total = round2(p.amounts().iter().map(|(_, a)| *a).sum());
            let uplift = round2(p.staff_costs * RD_STAFF_UPLIFT);
            s.lines.push(RdLine { spend: p.clone(), spend_total, uplift, meets_minimum: spend_total >= minimum });
        }
        s.expenditure = round2(s.lines.iter().filter(|l| l.meets_minimum).map(|l| l.spend_total + l.uplift).sum());
        s.staff = c.staff;
        let blockers = [
            (!out.taxable_person, "not_taxable"),
            (inp.start < rd_from(), "period_before_2026"),
            (inp.entity == Entity::NaturalPerson, "natural_person"),
            (out.sbr_applied, "small_business_relief"),
            (inp.qualifying_free_zone && !c.qfzp_taxed, "qualifying_free_zone_person"),
            (c.staff < Decimal::from(RD_TIERS[0].1), "staff_below_minimum"),
            (s.expenditure.is_zero(), "no_project_at_minimum"),
            (inp.rd_late && !c.accepted_late, "claimed_after_due_date"),
        ];
        s.blockers = blockers.iter().filter(|(on, _)| *on).map(|(_, code)| code.to_string()).collect();
        if s.blockers.is_empty() {
            s.tiers = rd_tiers(s.expenditure, c.staff);
            s.credit = round2(s.tiers.iter().map(|t| t.credit).sum());
        }
    }
    if s.credit > Decimal::ZERO {
        credits.push(RdBlock { origin_end: inp.end, amount: s.credit });
        last_claim = Some(RdLastClaim { end: inp.end, qfzp: inp.qualifying_free_zone });
    }
    out.rd_after = RdCarry { credits, used, last_claim };
    out.rd = Some(s);
}

/// Settle the filed claims again without re-evaluating eligibility against today's records.
pub(crate) fn resettle(out: &mut Result, mut sources: Vec<ForeignSource>) {
    if sources.is_empty() {
        sources.extend(out.foreign_credits.iter().map(|c| ForeignSource {
            country: c.country.clone(),
            income: Some(c.income),
            tax_paid: c.tax_paid,
            evidence: None,
        }));
    }
    if sources.is_empty() && !out.foreign_tax_credit.is_zero() {
        sources.push(ForeignSource { tax_paid: out.foreign_tax_credit, ..Default::default() });
    }
    if let Some(s) = &mut out.rd {
        let carry = &mut out.rd_after;
        carry.used -= s.used;
        // Older returns recorded only the last claim and surviving blocks. The last claim is
        // the only known origin when all credit was used.
        if s.used_from.is_empty()
            && !s.used.is_zero()
            && let Some(last) = &carry.last_claim
        {
            s.used_from.push(RdBlock { origin_end: last.end, amount: s.used });
        }
        for block in s.used_from.drain(..) {
            if let Some(b) = carry.credits.iter_mut().find(|b| b.origin_end == block.origin_end) {
                b.amount += block.amount;
            } else {
                carry.credits.push(block);
            }
        }
    }
    settle_available(out, &sources);
}

/// The R&D credits a filed Tax Period ending `end` had before using any, when what it carried in (`carried`) changed
/// after it was filed (a disclosure of an earlier period): those carried in unless its return lost them, even with
/// nothing carried in then (`RdSchedule::carried_lost`; a claw-back also starts the credit used afresh), and its own
/// claim (CD 215/2025 Art. 6(1)-(3); MD 24/2026 Art. 5(1), 16(2)).
pub(crate) fn rd_before_use(r: &Result, carried: &RdCarry, end: Date) -> RdCarry {
    let mut c = carried.clone();
    match carried_lost(r, carried, end).as_deref() {
        Some("clawback") => c = RdCarry::default(),
        Some(_) => c.credits.clear(),
        None => c.credits.retain(|b| r.passes(b.origin_end)),
    }
    // Its own claim is the last one; without one, the last claim that reaches it now (one worked out since may be newer).
    if let Some(s) = r.rd.as_ref().filter(|s| s.credit > Decimal::ZERO) {
        c.credits.push(RdBlock { origin_end: end, amount: s.credit });
        c.last_claim = r.rd_after.last_claim.clone();
    }
    c.credits.sort_by_key(|b| b.origin_end);
    c
}

/// What a filed Tax Period ending `end` lost of what it carried in (`RdSchedule::carried_lost`). One kept without an R&D
/// schedule (nothing carried in nor claimed when filed) says it by its own facts against what reaches it now, as
/// `rd_credit` does: no longer a Taxable Person, Small Business Relief applied or a Qualifying Free Zone Person since
/// the last claim, in a period starting within five years of it (MD 24/2026 Art. 16(2)), else its ownership continuity
/// failed (Art. 5(1)). Results kept before their start was tell the window by their end.
fn carried_lost(r: &Result, carried: &RdCarry, end: Date) -> Option<String> {
    if let Some(s) = &r.rd {
        return s.carried_lost.clone();
    }
    rd_event(r, carried, end)
}

fn rd_event(r: &Result, carried: &RdCarry, end: Date) -> Option<String> {
    let last = carried.last_claim.as_ref();
    let window = last.is_some_and(|c| r.start.unwrap_or(end) <= rd_clawback_until(c.end));
    let event = !r.taxable_person || r.sbr_applied || (r.qualifying_free_zone && last.is_some_and(|c| !c.qfzp));
    if event && window { Some("clawback".into()) } else { r.continuity_failed.then(|| "continuity".into()) }
}

/// The R&D credits a filed Tax Period ending `end` carries out when what it carried in (`carried`) changed after it
/// was filed: it used what its return used, oldest first as `settle_available` takes them (`rd_before_use`).
// Credit the filed return used that is no longer there is flagged on the disclosure (`rd_shortfall`).
pub(crate) fn rd_through(r: &Result, carried: &RdCarry, end: Date) -> RdCarry {
    let mut c = rd_before_use(r, carried, end);
    let used = r.rd.as_ref().map_or(Decimal::ZERO, |s| s.used);
    let mut left = used;
    for b in &mut c.credits {
        let take = b.amount.min(left);
        (b.amount, left) = (b.amount - take, left - take);
    }
    c.credits.retain(|b| b.amount > Decimal::ZERO);
    c.used += used;
    c
}

/// R&D credit a filed return used beyond what it now has (`rd_before_use`): that return needs its own disclosure.
pub(crate) fn rd_shortfall(r: &Result, carried: &RdCarry, end: Date) -> Decimal {
    let Some(s) = &r.rd else { return Decimal::ZERO };
    let available: Decimal = rd_before_use(r, carried, end).credits.iter().map(|b| b.amount).sum();
    round2((s.used - available).max(Decimal::ZERO))
}

/// Only a change of regime reopens the filed clawback decision.
pub(crate) fn rd_reconsider(r: &mut Result, carried: &RdCarry, end: Date) {
    let event = rd_event(r, carried, end);
    if let Some(s) = &mut r.rd {
        s.carried_lost = event;
        s.clawback = Decimal::ZERO;
        // Only a claim actually allowed on filing has computed tiers. Keep
        // those amounts through a reversal without creating a new claim.
        if !s.tiers.is_empty() {
            if r.sbr_applied {
                s.blockers.push("small_business_relief".into());
                s.credit = round2(Decimal::ZERO);
            } else {
                s.blockers.retain(|b| b != "small_business_relief");
                s.credit = round2(s.tiers.iter().map(|t| t.credit).sum());
                r.rd_after.last_claim = Some(RdLastClaim { end, qfzp: r.qualifying_free_zone });
            }
        }
    }
    rd_rebase(r, carried, end);
    r.warnings.retain(|w| !matches!(w.as_str(), "rd_clawback" | "rd_forfeited_clawback" | "rd_forfeited_continuity"));
    if let Some(s) = &r.rd {
        if s.clawback > Decimal::ZERO {
            r.warnings.push("rd_clawback".into());
        }
        if s.forfeited > Decimal::ZERO {
            r.warnings.push(
                if s.carried_lost.as_deref() == Some("clawback") {
                    "rd_forfeited_clawback"
                } else {
                    "rd_forfeited_continuity"
                }
                .into(),
            );
        }
    }
}

/// A filed Tax Period's R&D Tax Credit set again on what now reaches it (`carried`, a disclosure of an earlier period
/// changed it), for `resettle` to use it again.
pub(crate) fn rd_rebase(r: &mut Result, carried: &RdCarry, end: Date) {
    let before = rd_before_use(r, carried, end);
    if r.rd.is_none() && carried.is_empty() {
        return;
    }
    let lost = carried_lost(r, carried, end);
    let cut: Decimal = carried.credits.iter().filter(|b| !r.passes(b.origin_end)).map(|b| b.amount).sum();
    let s = r.rd.get_or_insert_with(|| RdSchedule { carried_lost: lost, ..Default::default() });
    s.brought_forward = round2(carried.credits.iter().map(|b| b.amount).sum());
    match s.carried_lost.as_deref() {
        Some("clawback") => (s.forfeited, s.clawback) = (s.brought_forward, round2(carried.used)),
        Some(_) => s.forfeited = s.brought_forward,
        None => s.forfeited = round2(cut),
    }
    (s.used, s.used_from) = (Decimal::ZERO, Vec::new());
    r.rd_brought_in = carried.clone();
    r.rd_after = before;
}

/// Art. 30(4). A filed year keeps the deduction it took, from the oldest surviving
/// blocks. A shortfall needs a correction of that year and never creates a negative pool.
pub(crate) fn interest_through(r: &Result, carried: &[InterestBlock], end: Date) -> (Vec<InterestBlock>, bool) {
    let mut used = r.interest.as_ref().map_or(Decimal::ZERO, |c| c.brought_forward_used);
    let mut pool = Vec::new();
    for b in carried.iter().filter(|b| b.periods_left > 0) {
        let take = used.min(b.amount);
        used -= take;
        if take < b.amount {
            pool.push(InterestBlock { amount: b.amount - take, periods_left: b.periods_left - 1, ..b.clone() });
        }
    }
    pool.extend(r.interest_after.iter().filter(|b| b.origin_end == end).cloned());
    (pool, used.is_zero())
}

/// For approvals from before the inputs were saved, recover the components from Schedule 19.
/// A consumed block's original date cannot be inferred. Its date is immaterial while the
/// same amount stays consumed, as it does until the correction lowers the limit.
fn filed_interest(r: &Result, end: Date) -> Option<InterestInputs> {
    let c = r.interest.as_ref()?;
    let brought_in = r
        .interest_after
        .iter()
        .filter(|b| b.origin_end != end)
        .map(|b| InterestBlock { periods_left: b.periods_left.saturating_add(1), ..b.clone() })
        .collect();
    let current = c.expense - c.income;
    let depreciation = (c.ebitda - (r.income_before_losses - c.adjustment) - current).max(Decimal::ZERO);
    let de_minimis =
        if c.limit > round2(c.ebitda * Decimal::new(30, 2)) { c.limit } else { Decimal::from(INTEREST_DE_MINIMIS) };
    Some(InterestInputs {
        expense: c.expense,
        income: c.income,
        current,
        excluded_income: Decimal::ZERO,
        depreciation,
        de_minimis,
        brought_in,
        undated_used: c.brought_forward_used,
    })
}

/// The disallowed interest a filed result ending `end` brought in: what it used of blocks without a date as the oldest.
pub(crate) fn interest_brought_in(r: &Result, end: Date) -> Vec<InterestBlock> {
    let Some(f) = r.interest_inputs.clone().or_else(|| filed_interest(r, end)) else { return Vec::new() };
    let undated = InterestBlock { origin_end: sbr_window().0, amount: f.undated_used, periods_left: 1 };
    (!undated.amount.is_zero()).then_some(undated).into_iter().chain(f.brought_in).collect()
}

/// A correction cannot restore consumed blocks of a legacy approval with no record of
/// when those blocks expire. A clipped EBITDA also needs the underlying depreciation.
pub(crate) fn missing_interest_inputs(r: &Result, change: Decimal) -> bool {
    let Some(c) = &r.interest else { return false };
    let undated = r.interest_inputs.as_ref().map_or(c.brought_forward_used, |f| f.undated_used);
    (change < Decimal::ZERO
        && undated > Decimal::ZERO
        && c.applies
        && c.limit == round2(c.ebitda * Decimal::new(30, 2)))
        || (r.interest_inputs.is_none() && c.ebitda.is_zero() && change > Decimal::ZERO && c.applies)
}

/// A disclosure changes income before the general interest limitation. Rebuild Schedule 19
/// before loss relief (MD 126/2023 Arts. 8–10), retaining the original filed basis for the
/// next correction of this return. The returned delta includes the change in the limitation.
pub(crate) fn interest_again(
    r: &mut Result,
    change: Decimal,
    carried: Option<Vec<InterestBlock>>,
    end: Date,
) -> Decimal {
    let Some(mut basis) = r.interest_inputs.clone().or_else(|| filed_interest(r, end)) else {
        return change;
    };
    if let Some(blocks) = carried {
        basis.brought_in = blocks;
        basis.undated_used = Decimal::ZERO;
    }
    let old = r.interest.as_ref().map_or(Decimal::ZERO, |c| c.adjustment);
    let (cap, after) = interest_cap(&basis, r.income_before_losses - old + change, end);
    r.warnings.retain(|w| w != "interest_limitation_applies");
    if cap.applies {
        r.warnings.push("interest_limitation_applies".into());
    }
    if r.sbr_applied {
        r.interest = None;
        r.interest_after = basis
            .brought_in
            .iter()
            .filter(|b| b.periods_left > 0)
            .map(|b| InterestBlock { periods_left: b.periods_left - 1, ..b.clone() })
            .collect();
        r.interest_inputs = Some(basis);
        return change - old;
    }
    r.interest_inputs = Some(basis);
    let adjusted = change + cap.adjustment - old;
    r.interest_after = after;
    r.interest = (cap.applies || !cap.brought_forward.is_zero() || !cap.expired.is_zero()).then_some(cap);
    adjusted
}

/// The pool a filed Tax Period ending `end` brought in, by the period each loss arose in: as recorded, or for a result
/// that did not keep it, what it still carries out (its own loss aside) and the rest dated from the start of Corporate
/// Tax, the strictest continuity test.
pub(crate) fn brought_in(r: &Result, end: Date) -> Vec<LossBlock> {
    if !r.losses_brought_in.is_empty() || r.losses_available.is_zero() {
        return r.losses_brought_in.clone();
    }
    let mut pool: Vec<LossBlock> = r.losses_after.iter().filter(|b| b.origin_end != end).cloned().collect();
    let gone = r.losses_available - pool.iter().map(|b| b.amount).sum::<Decimal>();
    if gone > Decimal::ZERO {
        pool.push(LossBlock { origin_end: sbr_window().0, amount: gone });
    }
    pool
}

/// MD 73/2023 Art. 2. A change to sales is independent of the change to profit.
/// Preserve the original election when a second disclosure corrects the first.
/// `prior_high`: `Some(true)` adds `earlier_period_above_limit`, `Some(false)` clears a stale blocker from an
/// authoritative replay, and `None` leaves the filed blocker unchanged.
pub(crate) fn correct_revenue(r: &mut Result, amount: Decimal, prior_high: Option<bool>) {
    if !r.taxable_person || (amount.is_zero() && prior_high.is_none()) {
        return;
    }
    let elected = r.sbr_applied || r.warnings.iter().any(|w| w == "sbr_elected_but_not_eligible");
    r.revenue = round2(r.revenue + amount);
    r.turnover = r.turnover.map(|t| round2(t + amount));
    r.sbr_blockers.retain(|b| b != "revenue_above_limit");
    if r.relief_revenue() > Decimal::from(SMALL_BUSINESS_LIMIT) {
        r.sbr_blockers.push("revenue_above_limit".into());
    }
    match prior_high {
        Some(true) => {
            if !r.sbr_blockers.iter().any(|b| b == "earlier_period_above_limit") {
                r.sbr_blockers.push("earlier_period_above_limit".into());
            }
        }
        Some(false) => r.sbr_blockers.retain(|b| b != "earlier_period_above_limit"),
        None => {}
    }
    r.sbr_eligible = r.sbr_blockers.is_empty();
    let applied = elected && r.sbr_eligible;
    r.warnings.retain(|w| !w.starts_with("sbr_"));
    if elected && !applied {
        r.warnings.push("sbr_elected_but_not_eligible".into());
    }
    if applied != r.sbr_applied {
        // Give relieve_again the same pre-loss income under the new regime.
        let zero = round2(Decimal::ZERO);
        r.taxable_income = if applied { zero } else { r.income_before_losses };
        r.losses_used = zero;
        r.pre_grouping_used = zero;
        r.loss_created = zero;
        r.tax_without_sbr = None;
        r.sbr_applied = applied;
    }
}

/// A filed Tax Period's loss relief worked out again with its taxable income before losses changed by `change` (a
/// voluntary disclosure, `disclosures::corrected`), as `compute` does it, from the losses brought in (`pool`: its own,
/// `brought_in`, or what a disclosure of an earlier period left it) and a Tax Group's members' pre-grouping losses
/// usable (`pre_grouping`): the losses received and transferred stay; the loss of the period, the losses used within 75%
/// (Art. 37(2), (4)) and those carried out follow. Under Small Business Relief taxable income stays nil and no loss is
/// used or created (Art. 21(2)(d)). The tax is the caller's.
pub(crate) fn relieve_again(
    r: &Result,
    change: Decimal,
    end: Date,
    pool: Vec<LossBlock>,
    pre_grouping: Decimal,
) -> Result {
    let mut out = r.clone();
    if !r.taxable_person {
        return out;
    }
    // Disclosures before this one changed taxable income alone (income before losses stayed as filed): rebuilt from
    // taxable income and the losses that made it.
    let before = if r.sbr_applied {
        r.income_before_losses + r.taxable_income
    } else {
        r.taxable_income + r.losses_used + r.losses_received - r.loss_created
    };
    let before = round2(before + change);
    let received = r.losses_received + r.losses_received_unused;
    let continuity = !r.lost_all();
    // Each loss meets the period's ownership test from the period it arose in (`compute`).
    let cut_off = |p: &[LossBlock]| p.iter().filter(|b| !r.passes(b.origin_end)).map(|b| b.amount).sum::<Decimal>();
    let kept: Vec<LossBlock> = pool.iter().filter(|b| r.passes(b.origin_end)).cloned().collect();
    let a = apply_losses(
        kept.clone(),
        continuity,
        (pre_grouping, &r.joined_income),
        received,
        (&r.given(), &[]),
        end,
        before,
    );
    out.income_before_losses = before;
    // What the pool lost to continuity follows the pool; a Tax Group's pre-grouping losses lost are the caller's.
    let lost = if continuity { cut_off(&r.losses_brought_in) } else { r.losses_available };
    out.losses_forfeited = round2(r.losses_forfeited - lost + a.forfeited + cut_off(&pool));
    out.losses_available = round2(pool.iter().map(|b| b.amount).sum());
    out.losses_brought_in = pool;
    if r.sbr_applied {
        // Deemed nil (MD 73/2023 Art. 4): an older disclosure's taxable income is in `before` now.
        out.taxable_income = round2(Decimal::ZERO);
        out.tax_without_sbr = Some(round2((a.taxable - r.zero_rate_band).max(Decimal::ZERO) * RATE));
        // No loss received is used either; less received than nothing is none (Art. 38).
        out.losses_received_unused = round2(received.max(Decimal::ZERO));
        if continuity {
            out.losses_after = kept;
        }
    } else {
        (out.taxable_income, out.losses_used, out.pre_grouping_used, out.loss_created) =
            (a.taxable, a.used, a.pre, a.created);
        out.losses_transferred = total_given(&a.transferred);
        (out.losses_after, out.losses_received, out.losses_received_unused, out.transfers) =
            (a.after, a.received, a.received_unused, a.transferred);
    }
    out
}

/// What of the losses `from` is no longer in `to`, by the period each arose in.
pub(crate) fn losses_taken(from: &[LossBlock], to: &[LossBlock]) -> Vec<LossBlock> {
    let mut left = to.to_vec();
    let mut taken = Vec::new();
    for b in from {
        let mut gone = b.amount;
        for x in left.iter_mut().filter(|x| x.origin_end == b.origin_end) {
            let kept = gone.min(x.amount);
            (gone, x.amount) = (gone - kept, x.amount - kept);
        }
        if gone > Decimal::ZERO {
            taken.push(LossBlock { amount: gone, ..b.clone() });
        }
    }
    taken
}

/// The losses a filed Tax Period ending `end` carries out when what it carried in (`carried`) changed after it was
/// filed (a disclosure of an earlier period): it used and transferred what its return did, oldest first, and adds its
/// own loss (Art. 37(4), 38(2)(c)); when its continuity failed nothing carried in passes it, even with nothing lost then
/// (Art. 39). `false` when its return no longer
/// adds up: it used or transferred more than is now there, or used less than the 75% it now had to (Art. 37(2), (4));
/// that return needs its own disclosure.
pub(crate) fn losses_through(r: &Result, carried: &[LossBlock], end: Date) -> (Vec<LossBlock>, bool) {
    if r.lost_all() {
        return (r.handed_on(), true);
    }
    let mut pool: Vec<LossBlock> = carried.iter().filter(|b| r.passes(b.origin_end)).cloned().collect();
    pool.sort_by_key(|b| b.origin_end);
    let used = r.losses_used - r.pre_grouping_used;
    let room = round2(r.income_before_losses * Decimal::new(75, 2)) - r.pre_grouping_used;
    let after_pre = r.income_before_losses - r.pre_grouping_used;
    let allowed = take_losses(&mut pool.clone(), room, after_pre, &r.joined_income);
    let mut short = used - take_losses(&mut pool, used, after_pre, &r.joined_income);
    if r.loss_created > Decimal::ZERO {
        pool.push(LossBlock { origin_end: end, amount: r.loss_created });
    }
    short += r.losses_transferred - total_given(&give_losses(&mut pool, &r.given(), &[]));
    pool.extend(r.losses_settled.iter().cloned());
    let too_little = !r.sbr_applied && used < allowed;
    (pool, short.is_zero() && !too_little)
}

/// Like [`losses_through`], for what a Parent takes out when a Tax Group ends (Art. 42(7)(a)): uses the period's
/// effective pre-grouping losses used (`effective_pre_grouping_used`) against the shared 75% ceiling so restored
/// pre-grouping losses go first and group-level losses consume only the remaining room (Art. 37(2), MD 301/2024 Art. 7).
pub(crate) fn losses_through_exit(
    r: &Result,
    carried: &[LossBlock],
    end: Date,
    effective_pre_grouping_used: Decimal,
) -> (Vec<LossBlock>, bool) {
    if r.lost_all() {
        return (r.losses_after.clone(), true);
    }
    let mut pool: Vec<LossBlock> = carried.iter().filter(|b| r.passes(b.origin_end)).cloned().collect();
    pool.sort_by_key(|b| b.origin_end);
    let used = r.losses_used - r.pre_grouping_used;
    let room = (round2(r.income_before_losses * Decimal::new(75, 2)) - effective_pre_grouping_used).max(Decimal::ZERO);
    let after_pre = (r.income_before_losses - effective_pre_grouping_used).max(Decimal::ZERO);
    let allowed = if r.sbr_applied || r.income_before_losses <= Decimal::ZERO {
        Decimal::ZERO
    } else {
        take_losses(&mut pool.clone(), room, after_pre, &r.joined_income)
    };
    let mut short = if r.sbr_applied {
        used
    } else {
        take_losses(&mut pool, allowed, after_pre, &r.joined_income);
        (used - allowed).abs()
    };
    if r.loss_created > Decimal::ZERO {
        pool.push(LossBlock { origin_end: end, amount: r.loss_created });
    }
    short += r.losses_transferred - total_given(&give_losses(&mut pool, &r.given(), &[]));
    (pool, short.is_zero())
}

/// CT Law Arts. 44 and 47, CD 215/2025 Art. 6 and MD 24/2026 Art. 2(2).
fn settle_available(out: &mut Result, sources: &[ForeignSource]) {
    (out.foreign_tax_credit, out.foreign_credits) = foreign_tax_credit(sources, out.tax, out.taxable_income);
    out.payable = out.tax - out.foreign_tax_credit;
    out.rd_tax_credit = Decimal::ZERO;
    let Some(s) = &mut out.rd else { return };
    let credits = &mut out.rd_after.credits;
    credits.sort_by_key(|b| b.origin_end);
    for b in credits.iter_mut() {
        let take = b.amount.min(out.payable);
        if take > Decimal::ZERO {
            s.used_from.push(RdBlock { origin_end: b.origin_end, amount: take });
            b.amount -= take;
            out.payable -= take;
            out.rd_tax_credit += take;
        }
    }
    credits.retain(|b| b.amount > Decimal::ZERO);
    s.used = round2(out.rd_tax_credit);
    s.carried_forward = round2(credits.iter().map(|b| b.amount).sum());
    out.rd_after.used += out.rd_tax_credit;
}

/// The Foreign Tax Credit (Art. 47(2)-(3)): per source, the foreign tax paid up to the UAE tax due on that income, taken
/// as the period's tax at its average rate (`tax` x income / taxable income, the income at most the taxable income); a
/// source without an income given is limited by the whole tax (the single amount of returns before sources). The
/// total never exceeds the tax, and what a source cannot use is lost, never carried forward or back (Art. 47(3)).
/// CTGDTI1 §4.9.2 applies the weighted average rate to the net income from each foreign source.
pub fn foreign_tax_credit(
    sources: &[ForeignSource],
    tax: Decimal,
    taxable_income: Decimal,
) -> (Decimal, Vec<ForeignCredit>) {
    let zero = round2(Decimal::ZERO);
    let mut total = Decimal::ZERO;
    let mut lines = Vec::new();
    for s in sources {
        let paid = round2(s.tax_paid.max(Decimal::ZERO));
        let attributable = match s.income {
            None => tax,
            Some(_) if taxable_income <= Decimal::ZERO => zero,
            Some(i) => round2(tax * i.max(Decimal::ZERO).min(taxable_income) / taxable_income),
        };
        let credit = paid.min(attributable);
        total += credit;
        if let Some(i) = s.income {
            lines.push(ForeignCredit {
                country: s.country.clone(),
                income: round2(i),
                tax_paid: paid,
                attributable,
                credit,
                unused: None,
            });
        }
    }
    let applied = round2(total.min(tax).max(Decimal::ZERO));
    // Allocate an aggregate restriction pro rata. Round cumulative shares so the last fils reconciles.
    let (mut potential, mut assigned) = (Decimal::ZERO, zero);
    for line in &mut lines {
        if total > applied {
            potential += line.credit;
            let share = round2(applied * (potential / total));
            line.credit = share - assigned;
            assigned = share;
        }
        line.unused = Some(round2(line.tax_paid - line.credit));
    }
    (applied, lines)
}

/// The interest limitation of one period (Art. 30; MD 126/2023 Art. 8-9; CTGTXR1 §19), from taxable income before it
/// and losses (`before`), with the interest carried in. Net interest deducted is the higher of the de minimis and 30%
/// of EBITDA once the period's net interest, with what was brought forward, exceeds the de minimis; what is left stays
/// on the newest amounts, as the oldest are deducted first (Art. 30(4); CTGIDL1 example 21). Returns the schedule and
/// the blocks to carry forward.
fn interest_cap(f: &InterestInputs, before: Decimal, end: Date) -> (InterestCap, Vec<InterestBlock>) {
    let de_minimis = f.de_minimis;
    let zero = round2(Decimal::ZERO);
    let (live, gone): (Vec<InterestBlock>, Vec<InterestBlock>) =
        f.brought_in.iter().cloned().partition(|b| b.periods_left > 0);
    let brought = live.iter().map(|b| b.amount).sum::<Decimal>() + f.undated_used;
    let current = f.current;
    let net = (current + brought).max(Decimal::ZERO);
    let ebitda = round2((before - f.excluded_income + current + f.depreciation).max(Decimal::ZERO));
    let limit = round2(de_minimis).max(round2(ebitda * Decimal::new(30, 2)));
    let applies = net > de_minimis;
    let deductible = if applies { net.min(limit) } else { net };
    // The newest first: this period's own amount, then the blocks brought forward from the latest.
    let mut left = net - deductible;
    let mut own = zero;
    if current > Decimal::ZERO {
        own = current.min(left);
        left -= own;
    }
    let mut after = Vec::new();
    for b in live.iter().rev() {
        let keep = b.amount.min(left);
        left -= keep;
        if keep > Decimal::ZERO {
            after.push(InterestBlock { amount: keep, periods_left: b.periods_left - 1, ..b.clone() });
        }
    }
    after.reverse();
    let kept: Decimal = after.iter().map(|b| b.amount).sum();
    if own > Decimal::ZERO {
        after.push(InterestBlock { origin_end: end, amount: own, periods_left: INTEREST_CARRY_PERIODS });
    }
    let cap = InterestCap {
        expense: f.expense,
        income: f.income,
        brought_forward: round2(brought),
        net: round2(net),
        ebitda,
        limit,
        applies,
        deductible: round2(deductible),
        disallowed: round2(own),
        brought_forward_used: round2(brought - kept),
        expired: round2(gone.iter().map(|b| b.amount).sum()),
        carried_forward: round2(kept + own),
        adjustment: round2(own - (brought - kept)),
    };
    (cap, after)
}

/// What `apply_losses` decided.
struct Applied {
    taxable: Decimal,
    /// Own and pre-grouping losses used.
    used: Decimal,
    created: Decimal,
    forfeited: Decimal,
    after: Vec<LossBlock>,
    pre: Decimal,
    /// Losses received from another company: used, and beyond what this period could take (lost: CTGTXR1 17.3.4).
    received: Decimal,
    received_unused: Decimal,
    transferred: Vec<Given>,
}

/// CT Law Art. 42(4), MD 301/2024 Art. 7 and CTGTGR1 section 10.3. Losses
/// predating a subsidiary's admission cannot shelter its income. Each later
/// cohort relaxes the restriction only for losses arising after it joined.
/// The 75% limit for a restricted block is cumulative, after pre-grouping relief.
fn take_losses(pool: &mut Vec<LossBlock>, limit: Decimal, after_pre: Decimal, joined: &[(Date, Decimal)]) -> Decimal {
    let mut used = Decimal::ZERO;
    for block in pool.iter_mut() {
        if used >= limit {
            break;
        }
        let later = joined.iter().filter(|(on, _)| *on > block.origin_end).map(|(_, amount)| *amount);
        let cap = match later.reduce(|a, b| a + b) {
            Some(net) => limit.min(round2((after_pre - net) * Decimal::new(75, 2))),
            None => limit,
        };
        let take = block.amount.min((cap - used).max(Decimal::ZERO));
        block.amount -= take;
        used += take;
    }
    pool.retain(|l| l.amount > Decimal::ZERO);
    used
}

/// Art. 38(1)(d), (2)(c). Takes each transfer out of the losses it may be made of, the oldest of them first (`pool`: oldest
/// first); the older ones stay, and those whose period is not known (`Input::undated`). Returns what each took.
fn give_losses(pool: &mut Vec<LossBlock>, transfers: &[Given], undated: &[Date]) -> Vec<Given> {
    let mut take = |t: &Given| {
        let kept = |b: &LossBlock| t.from.is_some_and(|from| b.origin_end < from || undated.contains(&b.origin_end));
        let (mut stay, mut held): (Vec<_>, Vec<_>) = std::mem::take(pool).into_iter().partition(kept);
        let amount = take_losses(&mut held, round2(t.amount.max(Decimal::ZERO)), Decimal::ZERO, &[]);
        stay.append(&mut held);
        stay.sort_by_key(|b| b.origin_end);
        *pool = stay;
        Given { amount, ..t.clone() }
    };
    transfers.iter().map(&mut take).collect()
}

fn total_given(transfers: &[Given]) -> Decimal {
    transfers.iter().map(|t| t.amount).sum()
}

/// Art. 37-39: a loss joins the pool; otherwise the pool must be used (oldest first) up to 75% of taxable income,
/// provided continuity holds (natural persons are not tested). A Tax Group's pre-grouping losses go first (MD 301/2024
/// Art. 7(2)). Losses received from another company come after the company's own, within what is left of the 75%
/// (Art. 37(4), 38(2)(b)); losses transferred away leave the pool after its own use (Art. 38(2)(c); `give_losses`).
fn apply_losses(
    mut pool: Vec<LossBlock>,
    continuity: bool,
    (pre_grouping, joined): (Decimal, &[(Date, Decimal)]),
    received: Decimal,
    (transferred, undated): (&[Given], &[Date]),
    end: Date,
    before: Decimal,
) -> Applied {
    let zero = round2(Decimal::ZERO);
    pool.sort_by_key(|l| l.origin_end);
    let forfeited = if continuity { zero } else { round2(pool.iter().map(|l| l.amount).sum()) };
    if !continuity {
        pool.clear();
    }
    let received = round2(received.max(Decimal::ZERO));
    let mut out = Applied {
        taxable: zero,
        used: zero,
        created: zero,
        forfeited,
        after: Vec::new(),
        pre: zero,
        received: zero,
        received_unused: received,
        transferred: Vec::new(),
    };
    if before <= Decimal::ZERO {
        out.created = round2(-before);
        if out.created > Decimal::ZERO {
            pool.push(LossBlock { origin_end: end, amount: out.created });
        }
    } else {
        let mut room = round2(before * Decimal::new(75, 2));
        // The member's own continuity test already limited pre-grouping
        // relief. Only the group pool is subject to the group test.
        let pre = round2(pre_grouping.max(Decimal::ZERO).min(room));
        room -= pre;
        let ordinary = take_losses(&mut pool, room, before - pre, joined);
        let used = pre + ordinary;
        room -= ordinary;
        out.received = received.min(room);
        out.received_unused = received - out.received;
        (out.taxable, out.used, out.pre) = (round2(before - used - out.received), round2(used), pre);
    }
    out.transferred = give_losses(&mut pool, transferred, undated);
    out.after = pool;
    out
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
    /// Shares listed on a Recognised Stock Exchange: the ownership continuity tests for losses and R&D credits do not
    /// apply (Art. 39(3); MD 24/2026 Art. 5(2)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub listed: bool,
    /// Subject to the regulatory oversight of a competent authority in the State (Art. 36(6)(b)), as the user judges it;
    /// a bank or insurer is.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub regulated: bool,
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
    /// A Qualifying Free Zone Person's Qualifying Activities (`qfzp::ACTIVITIES`; return field 12.1.18).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub qfzp_activities: Vec<String>,
    /// Consolidated revenue of the multinational group the company is a member of, AED, for the master file and local
    /// file test (MD 97/2023 Art. 2(1)(a)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mne_group_revenue: Option<Decimal>,
    /// The election to take gains and losses into account on a realisation basis (Art. 20(3); MD 134/2023 Art. 8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realisation: Option<Realisation>,
    /// Earlier elections superseded prospectively with FTA approval. Maintained by the server.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub realisation_history: Vec<Realisation>,
    /// Holdings in other juridical persons (`participations`; own endpoint).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub participations: Vec<participations::Participation>,
}

/// The realisation basis election (Art. 20(3); MD 134/2023 Art. 2(3)-(4), 8): made in the first Tax Period, irrevocable
/// except with the FTA's approval. Unrealised gains and losses in its scope are taken out of taxable income; the
/// realisation books the whole gain or loss, which is taxed then.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Realisation {
    /// `REALISATION_OPTIONS`: "fair_value" (Art. 20(3)(a): assets and liabilities at fair value or subject to
    /// impairment accounting) or "capital_account" ((b): those held on capital account; revenue account items stay
    /// taxed as booked).
    pub option: String,
    /// First day of the Tax Period the election applies from.
    pub from: String,
    /// Accounts holding unrealised gains and losses in its scope, reversed when realised (docs/CORPORATE-TAX.md), besides
    /// the unrealised exchange differences of the revaluation runs (7310), which "fair_value" covers.
    pub accounts: Vec<String>,
    /// Reference of the FTA's exceptional approval under MD 134/2023 Art. 8(3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_ref: Option<String>,
}

pub const REALISATION_OPTIONS: [&str; 3] = ["fair_value", "capital_account", "withdrawn"];

impl Profile {
    pub(crate) fn realisation_on(&self, start: Date) -> Option<&Realisation> {
        self.realisation_history
            .iter()
            .chain(self.realisation.as_ref())
            .rev()
            .find(|e| crate::validate::parse_date(&e.from).is_some_and(|d| d <= start))
            .filter(|e| e.option == "capital_account" || (!self.bank_or_insurer && e.option == "fair_value"))
    }
}

impl Profile {
    /// Art. 36(6)(a)-(b): Clause 1, which limits what is paid to a Connected Person to its Market Value, does not apply to
    /// a person whose shares are traded on a Recognised Stock Exchange or one under the regulatory oversight of a
    /// competent authority in the State (a bank or insurer is). No Cabinet Decision under (c) was found.
    pub fn connected_limit_exempt(&self) -> bool {
        self.listed || self.regulated || self.bank_or_insurer
    }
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
            listed: false,
            regulated: false,
            interest_accounts: vec![],
            basis: Basis::Accrual,
            opening_losses: vec![],
            history: vec![],
            related_parties: vec![],
            qfzp_rules: vec![],
            qfzp_activities: vec![],
            mne_group_revenue: None,
            realisation: None,
            realisation_history: Vec::new(),
            participations: vec![],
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
    /// The FTA approved the voluntary change to accrual (Art. 20(6)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub basis_change_approved: bool,
    /// Art. 39 continuity; assumed true unless the user says otherwise.
    pub loss_continuity: Option<bool>,
    /// Natural persons: business turnover of the calendar year.
    pub turnover: Option<Decimal>,
    /// CD 44/2020 Art. 1 uses the preceding fiscal year, MD 97/2023 uses the current period.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mne_prior_revenue: Option<Decimal>,
    /// A Qualifying Free Zone Person's answers for this Tax Period (`qfzp::CONDITIONS` → met); one not answered is
    /// taken as met and reported (`ct_qfzp_conditions_unanswered`), as before the question existed.
    pub qfzp_conditions: BTreeMap<String, bool>,
    // Fields below are left out while empty: returns approved before they existed keep comparing equal.
    /// Foreign net income and tax paid per source (Art. 47). Only historical snapshots can have
    /// a single credit without source income.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub foreign_tax: Vec<ForeignSource>,
    /// Income from the participations of the profile in this period (Art. 22-23).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub participation_income: Vec<participations::Income>,
    /// A Qualifying Free Zone Person's Qualifying Intellectual Property (MD 229/2025 Art. 4; return schedule 12.2).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ip_assets: Vec<qfzp::IpAsset>,
    /// The period's financial statements were audited (return; MD 84/2025), with the opinion (`AUDIT_OPINIONS`) and
    /// the auditor. A Qualifying Free Zone Person's `audited_accounts` condition follows it when not answered itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audited: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audit_opinion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auditor: Option<String>,
    /// A Qualifying Free Zone Person's operating and capital expenditure in deriving Qualifying Income (return fields
    /// 12.1.23-24) as the adviser allocates it; `None`: the qualifying share of revenue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qfzp_opex: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qfzp_capex: Option<Decimal>,
    /// Tax Losses transferred with another company of the group (Art. 38): written by the group endpoint only, kept
    /// when the return is saved.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub loss_transfers: Vec<LossTransfer>,
    /// The R&D Tax Credit claimed for the period (CD 215/2025 Art. 9).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rd: Option<RdClaim>,
}

pub const AUDIT_OPINIONS: [&str; 4] = ["unmodified", "qualified", "adverse", "disclaimer"];

/// Manual adjustments a CT return accepts (AED). `qfzp_non_qualifying_income` is the signed
/// result of the taxable operations before the general interest limitation and losses;
/// `connected_excess_purchases` how much of `connected_excess` is about purchases;
/// `interest_specific` the interest on Related Party loans Art. 31 disallows (return field 9.2.6);
/// `exempt_income_costs` what earning exempt income cost (Art. 28(2)(b)).
pub const ADJUSTMENTS: [&str; 12] = [
    "exempt_income",
    "other_addbacks",
    "other_deductions",
    "connected_excess",
    "connected_excess_purchases",
    "pension_excess",
    "qfzp_non_qualifying_income",
    "qfzp_interest_expense",
    "qfzp_interest_income",
    "qfzp_depreciation",
    "interest_specific",
    "exempt_income_costs",
];

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "ct_profiles.data",
    aad: "ct-profiles",
    select: "SELECT company_id AS id, data FROM ct_profiles WHERE company_id = $1",
    update: "UPDATE ct_profiles SET data = $2, updated_at = now() WHERE company_id = $1",
}];

pub async fn load_profile(st: &AppState, ctx: &CompanyCtx) -> AppResult<Profile> {
    profile_on(&st.db, ctx).await
}

pub(crate) async fn profile_on<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    ctx: &CompanyCtx,
) -> AppResult<Profile> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM ct_profiles WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(db)
        .await?;
    data.map(|d| open_doc(&ctx.dek, "ct-profiles", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/ct-profile", get(get_profile).put(put_profile))
        .route("/api/companies/{cid}/ct-profile/related-parties", put(put_related_parties))
        .route("/api/companies/{cid}/ct-profile/qfzp-rules", put(put_qfzp_rules))
        .route("/api/companies/{cid}/ct-profile/participations", put(put_participations))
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
        if !pl_code(c) {
            e.add(format!("interest_accounts.{i}"), "invalid");
        }
    }
    p.qfzp_activities.sort();
    p.qfzp_activities.dedup();
    if p.qfzp_activities.iter().any(|a| !qfzp::ACTIVITIES.contains(&a.as_str())) {
        e.add("qfzp_activities", "invalid");
    }
    if let Some(r) = p.mne_group_revenue {
        e.decimal("mne_group_revenue", r, Decimal::ZERO, Decimal::from(10_000_000_000_000i64), 2);
    }
    validate_election(&mut p.realisation, p.bank_or_insurer, &mut e);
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
    // The election is made once (MD 134/2023 Art. 8(3)): no change reaches a Tax Period whose return is approved or filed.
    // Its accounts may change: they map the assets and liabilities it covers, which a later acquisition adds to, and
    // an approved return keeps its snapshot.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    if p.entity == Entity::NaturalPerson {
        crate::filings::check_natural_calendar(&mut tx, &ctx).await?;
    }
    if !p.opening_losses.is_empty() {
        let (_, first, _) = crate::filings::calendar_in(&mut tx, ctx.id).await?;
        for (i, block) in p.opening_losses.iter().enumerate() {
            if !valid_loss_origin(p.entity, first, block.origin_end) {
                return Err(AppError::field(format!("opening_losses.{i}.origin_end"), "out_of_range"));
            }
        }
    }
    let old = profile_on(&mut *tx, &ctx).await?;
    check_election(&mut tx, &ctx, &old, &mut p).await?;
    // The tags, classification rules and participations have their own endpoints (and role).
    let p = update_profile(tx, &ctx, |old| {
        (p.related_parties, p.qfzp_rules, p.participations) = (
            std::mem::take(&mut old.related_parties),
            std::mem::take(&mut old.qfzp_rules),
            std::mem::take(&mut old.participations),
        );
        *old = p;
    })
    .await?;
    ctx.audit(&st.db, "tax.ct_profile_updated", json!({})).await;
    Ok(Json(p))
}

/// MD 134/2023 Art. 8. Not electing in the first Tax Period is itself a decision.
/// An exceptional approval can only take effect in an open period, never in a snapshot.
async fn check_election(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    old: &Profile,
    next: &mut Profile,
) -> AppResult<()> {
    let (earliest, closed): (Option<Date>, Option<Date>) = sqlx::query_as(
        "SELECT min(period_start), max(period_end) FILTER (WHERE status IN ('approved','submitted','filed'))
         FROM filings WHERE company_id=$1 AND kind='ct'",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let mut prior = false;
    if let Some(election) = next.realisation.as_ref() {
        let from = crate::validate::parse_date(&election.from).expect("validated");
        if next.basis == Basis::Cash && election.option != "withdrawn" {
            return Err(AppError::field("realisation.option", "accrual_required"));
        }
        let first = crate::filings::election_period(tx, ctx.id, from).await?;
        prior = first.is_some_and(|d| d < from)
            || earliest.is_some_and(|d| d < from)
            || old.history.iter().chain(&next.history).any(|p| p.start < from)
            || old.opening_losses.iter().chain(&next.opening_losses).any(|b| b.origin_end < from);
    }
    record_election(
        old.realisation.as_ref(),
        &old.realisation_history,
        &mut next.realisation,
        &mut next.realisation_history,
        prior,
        closed,
    )
}

pub(crate) fn validate_election(election: &mut Option<Realisation>, bank: bool, e: &mut Errors) {
    if let Some(r) = election {
        if !REALISATION_OPTIONS.contains(&r.option.as_str()) {
            e.add("realisation.option", "invalid");
        }
        if bank && r.option == "fair_value" {
            e.add("realisation.option", "bank_capital_only");
        }
        if crate::validate::parse_date(&r.from).is_none() {
            e.add("realisation.from", "invalid_date");
        }
        r.approved_ref = r.approved_ref.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        e.opt_text("realisation.approved_ref", &r.approved_ref, 100);
        if r.option == "withdrawn" {
            r.accounts.clear();
            if r.approved_ref.is_none() {
                e.add("realisation.approved_ref", "required");
            }
        }
        r.accounts.sort();
        r.accounts.dedup();
        if r.accounts.len() > 50 {
            e.add("realisation.accounts", "too_many");
        }
        for (i, c) in r.accounts.iter().enumerate() {
            if !pl_code(c) {
                e.add(format!("realisation.accounts.{i}"), "invalid");
            }
        }
    }
}

/// MD 134/2023 Art. 8. Companies and Tax Groups each have their own first
/// election and approved, prospective changes. Never accept history from a request.
pub(crate) fn record_election(
    previous: Option<&Realisation>,
    history: &[Realisation],
    next: &mut Option<Realisation>,
    saved: &mut Vec<Realisation>,
    prior: bool,
    closed: Option<Date>,
) -> AppResult<()> {
    let choice = |r: &Realisation| (r.option.clone(), r.from.clone(), r.approved_ref.clone());
    *saved = history.to_vec();
    if previous.map(choice) == next.as_ref().map(choice) {
        return Ok(());
    }
    let fail = || {
        AppError::conflict(
            "election_irrevocable",
            "Elect in the first Tax Period. Later changes require an FTA approval reference and an open effective period.",
        )
    };
    let previous_start = previous.and_then(|r| crate::validate::parse_date(&r.from));
    let committed = previous_start.is_some_and(|d| closed.is_some_and(|last| d <= last));
    let Some(election) = next.as_ref() else {
        if committed {
            return Err(fail());
        }
        *next = saved.pop();
        return Ok(());
    };
    let from = crate::validate::parse_date(&election.from).expect("validated");
    if closed.is_some_and(|d| from <= d)
        || ((prior || committed || !saved.is_empty()) && election.approved_ref.is_none())
        || (election.option == "withdrawn" && previous.is_none())
        || saved.last().is_some_and(|r| r.from >= election.from)
    {
        return Err(fail());
    }
    if let Some(before) =
        previous.filter(|_| committed || (election.approved_ref.is_some() && previous_start.is_some_and(|d| d < from)))
    {
        saved.push(before.clone());
    }
    Ok(())
}

/// An income (4xxx) or cost (5xxx-9xxx) account code.
fn pl_code(c: &str) -> bool {
    c.len() == 4 && c.bytes().all(|b| b.is_ascii_digit()) && (c.starts_with('4') || c >= "5000")
}

/// Changes the profile under the company row's lock (also when there is no profile yet): the profile, the
/// related parties and the QFZP rules are saved on separate routes, and none may overwrite a change another
/// made meanwhile.
async fn update_profile(
    mut tx: crate::db::Tx,
    ctx: &CompanyCtx,
    change: impl FnOnce(&mut Profile),
) -> AppResult<Profile> {
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let mut p = profile_on(&mut *tx, ctx).await?;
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
    let p = update_profile(ctx.begin(&st.db).await?, &ctx, |p| p.related_parties = req.parties).await?;
    ctx.audit(&st.db, "tax.related_parties_updated", json!({ "count": p.related_parties.len() })).await;
    Ok(Json(p))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RulesIn {
    rules: Vec<qfzp::Rule>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ParticipationsIn {
    participations: Vec<participations::Participation>,
}

/// The register of participations is bookkeeping, like the related-party tags: accountants may keep it.
async fn put_participations(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Body(mut req): Body<ParticipationsIn>,
) -> AppResult<Json<Profile>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    participations::validate(&mut req.participations, &mut e);
    e.finish()?;
    let p = update_profile(ctx.begin(&st.db).await?, &ctx, |p| p.participations = req.participations).await?;
    ctx.audit(&st.db, "tax.participations_updated", json!({ "count": p.participations.len() })).await;
    Ok(Json(p))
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
    let p = update_profile(ctx.begin(&st.db).await?, &ctx, |p| p.qfzp_rules = req.rules).await?;
    ctx.audit(&st.db, "tax.qfzp_rules_updated", json!({ "count": p.qfzp_rules.len() })).await;
    Ok(Json(p))
}

/// Add-backs derived from the expense tags in the P&L and the market values recorded (`TaxSummary::market`), plus the
/// manual ones.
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
        exempt_income_costs: manual("exempt_income_costs"),
        interest_specific: manual("interest_specific"),
        other: manual("other_addbacks"),
        prior_period_errors: manual("prior_period_errors"),
        transfer_pricing: tax.market.up,
    }
}

/// Of the depreciation `booked` in the P&L, what Taxable Income deducts: without the part its tag, private use or a price
/// above market value adds back (MD 126/2023 Art. 9(1)(b) counts only what is taken into account in Taxable Income).
pub fn deducted_depreciation(booked: Decimal, tax: &ledger::TaxSummary) -> Decimal {
    let (by_deductibility, added) = tax.depreciation.clone();
    let tagged = ledger::TaxSummary { by_deductibility, ..Default::default() };
    booked - round2(added + add_backs(&tagged, &BTreeMap::new()).unrounded())
}

/// Whether an account holds interest (Art. 30(2)): kept for an interest role (`ledger::ROLE_ACCOUNTS` 4150, 7150 and
/// 7160, at the company's codes of them), named in the profile (`tagged`), or of sub-type interest income or finance
/// cost (B114; docs/LEDGER.md "Account sub-types").
pub fn is_interest(a: &ledger::Account, tagged: &[String]) -> bool {
    use ledger::acct::{INTEREST_EXPENSE, INTEREST_INCOME};
    matches!(a.role, Some(INTEREST_INCOME | INTEREST_EXPENSE | "7160"))
        || tagged.contains(&a.code)
        || matches!(a.subtype, "interest" | "finance_cost")
}

/// Interest expenditure and income in the P&L, `(expense, income)` (return field 9.2.1; Art. 30(2)), on the accounts
/// `is_interest` names.
pub fn interest(books: &ledger::Books, pl: &ProfitAndLoss, tagged: &[String]) -> (Decimal, Decimal) {
    pl.lines.iter().fold((Decimal::ZERO, Decimal::ZERO), |(expense, income), l| {
        let a = books.account(&l.code);
        if !is_interest(&a, tagged) {
            return (expense, income);
        }
        match a.kind {
            ledger::AccountType::Expense => (expense + l.amount, income),
            ledger::AccountType::Income => (expense, income + l.amount),
            _ => (expense, income),
        }
    })
}

/// Unrealised gains less losses in the P&L that the realisation basis election in force for a period starting `start`
/// takes out (Art. 20(3); MD 134/2023 Art. 2(3)-(4)): the accounts it names and, for "fair_value", the revaluation runs'
/// unrealised exchange differences (7310). Those runs are reversed the next day, so a settlement books the whole
/// difference as realised (7300) and it is taxed then; the accounts named must be kept the same way.
pub fn unrealised(books: &ledger::Books, pl: &ProfitAndLoss, r: Option<&Realisation>, start: Date) -> Decimal {
    let Some(r) = r.filter(|r| crate::validate::parse_date(&r.from).is_some_and(|from| from <= start)) else {
        return Decimal::ZERO;
    };
    let covered = pl.lines.iter().map(|l| (books.account(&l.code), l.amount)).filter(|(a, _)| covers(r, a));
    covered.map(|(a, amount)| if a.kind == ledger::AccountType::Income { amount } else { -amount }).sum()
}

/// The election's scope holds the account.
fn covers(r: &Realisation, a: &ledger::Account) -> bool {
    r.accounts.contains(&a.code) || (r.option == "fair_value" && a.role == Some(ledger::acct::FX_UNREALISED))
}

/// The period's income from participations, tested (`participations::lines_with_holdings`), with the impairments
/// `deducted` before them taken back (`participations::recapture`), and what the realisation basis would take out of the
/// exempt ones a second time: a loss or gain leaves Taxable Income once, an exempt one under Art. 23(5), any other as
/// unrealised (Art. 20(3)). A row is on the election's accounts when they hold its amount: one entry of the period, or
/// all of an account (several rows together too).
pub(crate) fn participation_lines(
    books: &ledger::Books,
    profile: &Profile,
    other_holdings: &[&participations::Participation],
    (start, end): (Date, Date),
    income: &[participations::Income],
    deducted: &participations::Deducted,
) -> (Vec<participations::Line>, Decimal) {
    let mut lines = participations::lines_with_holdings(&profile.participations, income, start, end, other_holdings);
    if let Some(r) = profile.realisation_on(start).filter(|_| !lines.is_empty()) {
        // Account → its result in the period and the entries that make it, gains positive.
        let mut held: BTreeMap<String, (Decimal, Vec<Entry>)> = BTreeMap::new();
        for p in books.postings(ledger::Basis::Accrual).iter().filter(|p| (start..=end).contains(&p.date)) {
            for l in p.lines.iter().filter(|l| covers(r, &books.account(&l.account))) {
                let account = held.entry(l.account.clone()).or_default();
                account.0 += l.credit - l.debit;
                account.1.push((p.source_id.map(|id| books.reverses(id).unwrap_or(id)), l.credit - l.debit));
            }
        }
        mark_elected(&mut lines, held.into_values().collect());
    }
    let both = lines.iter().filter(|l| l.exempt && l.election).map(|l| l.exempt_portion.unwrap_or(l.amount)).sum();
    participations::recapture(&mut lines, &mut deducted.clone(), false);
    (lines, both)
}

/// The document or journal an entry is of, for a reversal the one it reverses, and its amount.
type Entry = (Option<uuid::Uuid>, Decimal);

/// Marks the impairments and exchange differences the accounts `held` (result and entries of each) hold too, each amount
/// once: an entry of that amount, whatever else the account nets it with, or all that is left of an account. Those that
/// other entries may hold are `unmatched`.
fn mark_elected(lines: &mut [participations::Line], mut held: Vec<(Decimal, Vec<Entry>)>) {
    let same_sign = |a: Decimal, b: Decimal| !b.is_zero() && a.is_sign_negative() == b.is_sign_negative();
    let counted = |l: &participations::Line| {
        !l.election
            && !l.amount.is_zero()
            && matches!(l.kind.as_str(), "impairment" | "fx")
            && l.reason != "outside_period"
    };
    // Gains and losses the accounts hold, before anything is matched.
    let of_sign = |sign: Decimal| -> Decimal {
        held.iter().flat_map(|(_, entries)| entries).map(|x| x.1).filter(|x| same_sign(sign, *x)).sum()
    };
    let (mut gains, mut losses) = (of_sign(Decimal::ONE), of_sign(Decimal::NEGATIVE_ONE));
    // An entry reversed in the period leaves nothing to take out. Another of the same amount is no reversal.
    for (_, entries) in &mut held {
        let mut kept: Vec<Entry> = Vec::new();
        for x in entries.drain(..) {
            match kept.iter().position(|y| x.0.is_some() && *y == (x.0, -x.1)) {
                Some(i) => drop(kept.swap_remove(i)),
                None => kept.push(x),
            }
        }
        *entries = kept;
    }
    for whole in [false, true] {
        for l in lines.iter_mut().filter(|l| counted(l)) {
            let on =
                held.iter_mut().find(
                    |(left, entries)| if whole { *left == l.amount } else { entries.iter().any(|x| x.1 == l.amount) },
                );
            if let Some((left, entries)) = on {
                *left -= l.amount;
                if let Some(i) = entries.iter().position(|x| x.1 == l.amount) {
                    entries.remove(i);
                }
                l.election = true;
            }
        }
    }
    for (left, _) in held.into_iter().filter(|(left, _)| !left.is_zero()) {
        let same = |l: &participations::Line| counted(l) && same_sign(left, l.amount) && left.abs() >= l.amount.abs();
        if lines.iter().filter(|l| same(l)).map(|l| l.amount).sum::<Decimal>() == left {
            lines.iter_mut().filter(|l| same(l)).for_each(|l| l.election = true);
        }
    }
    for l in lines.iter().filter(|l| l.election) {
        *(if l.amount.is_sign_negative() { &mut losses } else { &mut gains }) -= l.amount;
    }
    for l in lines.iter_mut().filter(|l| counted(l)) {
        l.unmatched = (if l.amount.is_sign_negative() { losses } else { gains }).abs() >= l.amount.abs();
    }
}

/// The period's figures on one basis, from the ledger, with its interest `(expense, income)`, depreciation and the gains the
/// realisation basis takes out besides those of the participations (`elected`): the user's own `exempt_income` cannot take
/// them out again.
pub fn basis_figures(
    pl: &ProfitAndLoss,
    adj: &BTreeMap<String, Decimal>,
    interest: (Decimal, Decimal),
    depreciation: Decimal,
    participation: &[participations::Line],
    elected: Decimal,
) -> BasisFigures {
    let revenue = match pl.basis {
        ledger::Basis::Cash => pl.income_cash_basis,
        ledger::Basis::Accrual => pl.income_accrual_basis,
    } + pl.disposal_proceeds
        + pl.tax.market.revenue;
    let add_backs = add_backs(&pl.tax, adj);
    // Art. 22. Dividends may be included in revenue or other income. A loss
    // on a different account does not reduce a dividend included in the P&L.
    let income: Decimal = pl
        .lines
        .iter()
        .filter(|l| matches!(l.group, "revenue" | "other_income") && l.amount > Decimal::ZERO)
        .map(|l| l.amount)
        .sum();
    let domestic: Decimal = participation.iter().filter(|l| l.reason == "art_22_1").map(|l| l.amount).sum();
    let claimed: Decimal = participation
        .iter()
        .filter(|l| l.exempt || matches!(l.reason.as_str(), "issuer_deduction" | "impairment_deducted"))
        .filter(|l| l.amount > Decimal::ZERO)
        .map(|l| l.amount)
        .sum();
    BasisFigures {
        revenue,
        accounting_income: pl.profit_before_tax,
        participation: participations::exempt(participation) - domestic,
        exempt_income: domestic
            + adj
                .get("exempt_income")
                .copied()
                .unwrap_or_default()
                .clamp(Decimal::ZERO, (income - claimed - elected).max(Decimal::ZERO)),
        other_deductions: adj.get("other_deductions").copied().unwrap_or_default(),
        interest_expense: interest.0,
        interest_income: interest.1,
        net_interest: interest.0 - add_backs.interest_specific - interest.1,
        depreciation,
        tp_downward: pl.tax.market.down,
        tp_revenue: pl.tax.market.revenue,
        add_backs,
        ..Default::default()
    }
}

/// Everything the computation needs for one period. `adj` holds the return's adjustments and what `filings` adds
/// (prior-period errors); `gaps` the market values recorded in this return and the earlier ones; `deducted` the
/// impairments of participations deducted before it (Art. 23(6)(b)); `interest` the disallowed Net Interest Expenditure
/// carried in.
#[allow(clippy::too_many_arguments)]
pub fn period_input(
    books: &ledger::Books,
    profile: &Profile,
    other_holdings: &[&participations::Participation],
    start: Date,
    end: Date,
    first_period: bool,
    period: &PeriodInputs,
    adj: &BTreeMap<String, Decimal>,
    mut gaps: transfer_pricing::Gaps,
    deducted: &participations::Deducted,
    sbr_elected: bool,
    losses: Vec<LossBlock>,
    prior_periods: Vec<PriorPeriod>,
    interest_carried: Vec<InterestBlock>,
) -> (Input, ProfitAndLoss) {
    let basis = period.basis.unwrap_or(profile.basis);
    // The details count only while the profile says Exempt Person; without them it is pending.
    let exemption = profile.exempt.then(|| profile.exemption.clone().unwrap_or_default());
    let exemption = exemption.as_ref();
    if !gaps.whole
        && let Some(typed) = adj.get("connected_excess")
    {
        gaps.typed_excess = adj.get("connected_excess_purchases").copied().unwrap_or_default().min(*typed);
        gaps.connected = transfer_pricing::connected_purchases(&profile.related_parties, books.expenses());
        gaps.connected.retain(|id| !gaps.internal.contains(id));
    }
    let market = |basis| {
        let mut pl = books.profit_and_loss_at_market(start, end, basis, &gaps);
        if start.year() < 2026 {
            pl.tax.market.revenue = Decimal::ZERO; // Directive 9/2026: Tax Periods from 2026
        }
        pl
    };
    let (accrual, cash) = (market(ledger::Basis::Accrual), market(ledger::Basis::Cash));
    let codes = books.depreciation_codes();
    let depreciation = |pl: &ProfitAndLoss| {
        let booked = pl.lines.iter().filter(|l| codes.contains(&l.code)).map(|l| l.amount).sum();
        deducted_depreciation(booked, &pl.tax)
    };
    let (participation, both) =
        participation_lines(books, profile, other_holdings, (start, end), &period.participation_income, deducted);
    let figures = |pl: &ProfitAndLoss, elected: Decimal| {
        let interest = interest(books, pl, &profile.interest_accounts);
        basis_figures(pl, adj, interest, depreciation(pl), &participation, elected)
    };
    // The election is for financial statements on the accrual basis only (Art. 20(3)).
    let election = profile.realisation_on(start);
    let gains: Decimal = accrual
        .lines
        .iter()
        .filter(|l| matches!(l.group, "revenue" | "other_income") && l.amount > Decimal::ZERO)
        .filter(|l| election.is_some_and(|r| covers(r, &books.account(&l.code))))
        .map(|l| l.amount)
        .sum();
    let exempt = participation.iter().filter(|l| l.election && l.exempt && l.amount > Decimal::ZERO);
    let elected = (gains - exempt.map(|l| l.amount).sum::<Decimal>()).max(Decimal::ZERO);
    let accrual_figures = BasisFigures {
        unrealised: unrealised(books, &accrual, election, start) - both,
        unrealised_exempt: both,
        unclear: participation.iter().filter(|l| l.unclear()).map(|l| l.participation).collect(),
        ..figures(&accrual, elected)
    };
    // CTGDTI1 §4.9.2. Only a historical approval can retain a single uncategorised claim.
    let foreign_tax = period.foreign_tax.clone();
    let transfers = |direction: &'static str| period.loss_transfers.iter().filter(move |t| t.direction == direction);
    let since = |t: &LossTransfer| t.held_since.as_deref().and_then(crate::validate::parse_date);
    let input = Input {
        start,
        end,
        entity: profile.entity,
        first_period,
        resident: profile.resident,
        qualifying_free_zone: profile.qualifying_free_zone,
        // MD 73 Art. 3: establish the preceding-year test before offering relief.
        mne_member: profile.mne_member
            && period.mne_prior_revenue.is_none_or(|v| v >= Decimal::from(transfer_pricing::MNE_GROUP_REVENUE)),
        turnover: period.turnover,
        basis,
        cash_basis_approved: period.cash_basis_approved,
        basis_change: None,
        accrual: accrual_figures,
        cash: Some(figures(&cash, Decimal::ZERO)),
        sbr_elected,
        prior_periods,
        losses,
        loss_continuity: period.loss_continuity.unwrap_or(true),
        listed: profile.listed,
        foreign_tax,
        interest_carried,
        losses_received: transfers("in").map(|t| t.amount).sum(),
        losses_transferred: transfers("out").map(|t| Given { from: since(t), amount: t.amount }).collect(),
        interest_excluded: profile.bank_or_insurer,
        pre_grouping: Decimal::ZERO,
        joined_income: Vec::new(),
        exempt_from: exemption.and_then(|x| x.effective_from.as_deref()).and_then(crate::validate::parse_date),
        exemption_pending: exemption.is_some_and(|x| x.effective_from.is_none()),
        // The caller keeps only the company's pre-approved projects and brings the credits in.
        rd: period.rd.clone(),
        rd_carried: RdCarry::default(),
        continuity_cut: None,
        rd_late: false,
        undated: Vec::new(),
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
            basis_change: None,
            accrual: BasisFigures { revenue: d(revenue), accounting_income: d(accrual_profit), ..Default::default() },
            cash: None,
            sbr_elected: false,
            prior_periods: vec![],
            losses: vec![],
            loss_continuity: true,
            foreign_tax: vec![],
            interest_carried: vec![],
            losses_received: Decimal::ZERO,
            losses_transferred: vec![],
            interest_excluded: false,
            pre_grouping: Decimal::ZERO,
            joined_income: Vec::new(),
            exempt_from: None,
            exemption_pending: false,
            rd: None,
            rd_carried: RdCarry::default(),
            continuity_cut: None,
            listed: false,
            rd_late: false,
            undated: Vec::new(),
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
        for (sales, due) in [("2999999.99", "0"), ("3000000", "0"), ("3000000.01", "20250")] {
            i.accrual.revenue = d(sales);
            assert_eq!(compute(&i).tax, d(due));
        }
        i.accrual.revenue = d("2900000");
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

    /// A person with two licences keeps one here (revenue 1,200,000, profit 600,000): the turnover declared for both
    /// decides (Art. 21(1)(a)), also in a disclosure and for later periods. 9% of 600,000 - 375,000 is 20,250.
    #[test]
    fn a_natural_persons_turnover_decides_the_relief() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "600000", "1200000");
        (i.entity, i.sbr_elected) = (Entity::NaturalPerson, true);
        for (turnover, applied, tax) in [("3000000", true, "0.00"), ("3000000.01", false, "20250.00")] {
            i.turnover = Some(d(turnover));
            let r = compute(&i);
            assert_eq!((r.sbr_applied, r.tax, r.relief_revenue()), (applied, d(tax), d(turnover)), "{turnover}");
            assert_eq!(r.revenue, d("1200000.00"), "the return's revenue is the books'");
        }
        i.turnover = Some(d("2999999.99"));
        let mut r = compute(&i);
        correct_revenue(&mut r, d("0.02"), None);
        assert_eq!((r.sbr_applied, r.sbr_blockers.as_slice()), (false, &["revenue_above_limit".to_string()][..]));
        // Of a company the field says nothing.
        (i.entity, i.turnover) = (Entity::Juridical, Some(d("5000000")));
        assert!(compute(&i).sbr_applied);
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

    /// Shares listed on a Recognised Stock Exchange: the losses and R&D credits carried in survive any change of
    /// ownership (Art. 39(3); MD 24/2026 Art. 5(2)); unlisted, both are lost.
    #[test]
    fn a_listed_company_keeps_its_losses_and_credits_whoever_owns_it() {
        let (s, e) = year(2027);
        let mut i = input(s, e, "1000000", "5000000");
        i.losses = vec![LossBlock { origin_end: date(2025, Month::December, 31), amount: d("400000") }];
        i.rd_carried.credits = vec![RdBlock { origin_end: date(2026, Month::December, 31), amount: d("10000") }];
        i.loss_continuity = false;
        let r = compute(&i);
        assert_eq!((r.losses_forfeited, r.rd_tax_credit), (d("400000.00"), Decimal::ZERO));
        assert!(r.warnings.contains(&"rd_forfeited_continuity".to_string()));
        i.listed = true;
        let r = compute(&i);
        // 1,000,000 less the 400,000 loss (within 75%): 9% of 225,000 above the band is 20,250, 10,000 by the credit.
        assert_eq!((r.losses_forfeited, r.losses_used, r.tax), (d("0.00"), d("400000.00"), d("20250.00")));
        assert_eq!((r.rd_tax_credit, r.payable), (d("10000.00"), d("10250.00")));
        assert!(!r.warnings.iter().any(|w| w.contains("continuity")), "{:?}", r.warnings);
    }

    #[test]
    fn who_and_when_is_taxable() {
        let r = compute(&input(date(2023, Month::January, 1), date(2023, Month::December, 31), "900000", "1"));
        assert!(!r.taxable_person && r.warnings == ["period_before_ct"]);
        let mut np = input(date(2026, Month::January, 1), date(2026, Month::December, 31), "900000", "900000");
        np.entity = Entity::NaturalPerson;
        np.turnover = Some(d("999999.99"));
        assert!(!compute(&np).taxable_person);
        np.turnover = Some(d("1000000"));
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
        i.foreign_tax = vec![ForeignSource { tax_paid: d("50000"), ..Default::default() }];
        let r = compute(&i);
        assert_eq!((r.tax, r.foreign_tax_credit, r.payable), (d("9000.00"), d("9000.00"), d("0.00")));
        assert!(r.foreign_credits.is_empty(), "a single amount without its income lists no source");
    }

    /// Taxable income 575,000 (tax 9% x 200,000 = 18,000) with two foreign sources of 100,000 each: source A paid
    /// 20,000, B nothing. A's credit is the UAE tax on its income at the average rate, 18,000 x 100,000 / 575,000 =
    /// 3,130.43, not 18,000; B's share is not used by A's excess, and nothing is carried (Art. 47(2)-(3)).
    #[test]
    fn foreign_tax_credit_per_source() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "575000", "5000000");
        let src = |c: &str, income: &str, paid: &str| ForeignSource {
            country: c.into(),
            income: Some(d(income)),
            tax_paid: d(paid),
            evidence: None,
        };
        i.foreign_tax = vec![src("GB", "100000", "20000"), src("IN", "100000", "0")];
        let r = compute(&i);
        assert_eq!((r.tax, r.foreign_tax_credit, r.payable), (d("18000.00"), d("3130.43"), d("14869.57")));
        assert_eq!(
            r.foreign_credits.iter().map(|c| (c.attributable, c.credit)).collect::<Vec<_>>(),
            [(d("3130.43"), d("3130.43")), (d("3130.43"), d("0.00"))]
        );
        let sources = [src("GB", "1000000", "100000"), src("IN", "1000000", "100000")];
        let (total, rows) = foreign_tax_credit(&sources, d("56250"), d("1000000"));
        assert_eq!(total, d("56250"));
        for row in rows {
            assert_eq!((row.attributable, row.credit, row.unused), (d("56250"), d("28125"), Some(d("71875"))));
        }
        let (_, rows) = foreign_tax_credit(&sources, d("0.01"), d("1"));
        assert_eq!(rows[0].credit + rows[1].credit, d("0.01"));
        // Paying less than the attributable tax: the tax paid is the credit.
        i.foreign_tax[0].tax_paid = d("3130.42");
        assert_eq!(compute(&i).foreign_tax_credit, d("3130.42"));
        // Income above the taxable income counts only up to it; a loss period has no tax to credit.
        let (total, lines) = foreign_tax_credit(&[src("GB", "900000", "90000")], d("18000.00"), d("575000"));
        assert_eq!((total, lines[0].attributable), (d("18000.00"), d("18000.00")));
        assert_eq!(foreign_tax_credit(&[src("GB", "1000", "90")], d("0.00"), d("0")).0, d("0.00"));
    }

    fn with_interest(start: Date, end: Date, profit: &str, net: &str) -> Input {
        let mut i = input(start, end, profit, "50000000");
        i.accrual.net_interest = d(net);
        i.accrual.interest_expense = d(net);
        i
    }

    /// MD 126/2023 Art. 8(2): above AED 12m, net interest is deductible up to the higher of 12m and 30% of EBITDA.
    /// Net interest of 12,000,001 with EBITDA of 10,000,000: one dirham is disallowed and carried; 12,000,000: nothing.
    /// Under Small Business Relief the interest limitation does not apply (Art. 21(2)): interest carried in is neither
    /// deducted nor lost, and return lines 1-18 still add up to line 19.
    #[test]
    fn relief_year_leaves_interest_carried_out_of_line_19() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "90000", "2000000");
        (i.sbr_elected, i.accrual.net_interest) = (true, d("1000"));
        i.interest_carried =
            vec![InterestBlock { origin_end: date(2025, Month::December, 31), amount: d("5000"), periods_left: 9 }];
        let r = compute(&i);
        assert!(r.sbr_applied);
        assert_eq!((r.income_before_losses, r.taxable_income), (d("90000.00"), d("0.00")));
        assert_eq!(r.interest_after[0].periods_left, 8);
        let lines = crate::ct_schedule::summary(&r, &i.accrual.add_backs);
        assert_eq!(lines[..18].iter().map(|l| l.amount).sum::<Decimal>(), lines[18].amount);
    }

    #[test]
    fn interest_cap_at_the_de_minimis() {
        let (s, e) = year(2026);
        // EBITDA = income before interest and losses + net interest + depreciation = -2,000,001 + 12,000,001.
        let r = compute(&with_interest(s, e, "-2000001", "12000001"));
        let c = r.interest.clone().unwrap();
        assert_eq!(
            (c.ebitda, c.limit, c.deductible, c.disallowed),
            (d("10000000.00"), d("12000000.00"), d("12000000.00"), d("1.00"))
        );
        assert_eq!((c.adjustment, r.income_before_losses), (d("1.00"), d("-2000000.00")));
        assert_eq!(r.interest_after, [InterestBlock { origin_end: e, amount: d("1.00"), periods_left: 10 }]);
        assert!(r.warnings.contains(&"interest_limitation_applies".to_string()));
        let r = compute(&with_interest(s, e, "-2000000", "12000000"));
        assert!(r.interest.is_none() && r.interest_after.is_empty(), "exactly AED 12m: the rule does not apply");
        assert_eq!(r.income_before_losses, d("-2000000.00"));
    }

    /// MD 126/2023 Art. 9(1)(b): profit of 24m after 20m of interest and 6m of depreciation that a price above market value
    /// adds back whole. Taxable income is 30m, EBITDA 50m and its 30% 15m: 5m of interest is disallowed.
    #[test]
    fn depreciation_added_back_does_not_raise_the_interest_ceiling() {
        let (s, e) = year(2026);
        let mut i = with_interest(s, e, "24000000", "20000000");
        let tax = ledger::TaxSummary { depreciation: (BTreeMap::new(), d("6000000")), ..Default::default() };
        i.accrual.add_backs.transfer_pricing = d("6000000");
        i.accrual.depreciation = deducted_depreciation(d("6000000"), &tax);
        let r = compute(&i);
        let c = r.interest.unwrap();
        assert_eq!((c.ebitda, c.limit, c.disallowed), (d("50000000.00"), d("15000000.00"), d("5000000.00")));
        // (35,000,000 - 375,000) x 9%.
        assert_eq!((r.taxable_income, r.tax), (d("35000000.00"), d("3116250.00")));
    }

    /// Net interest of 20m with EBITDA of 40m: 12m deductible, 8m carried; the next year 2m with EBITDA of 100m is
    /// within the de minimis even with the 8m brought forward, so all 10m are deducted.
    #[test]
    fn interest_carried_forward_and_deducted() {
        let (s, e) = year(2026);
        // EBITDA 40m = 20m of accounting income after interest + 20m net interest; 30% of it is the 12m.
        let r = compute(&with_interest(s, e, "20000000", "20000000"));
        let c = r.interest.unwrap();
        assert_eq!(
            (c.ebitda, c.deductible, c.disallowed, c.adjustment),
            (d("40000000.00"), d("12000000.00"), d("8000000.00"), d("8000000.00"))
        );
        assert_eq!(r.income_before_losses, d("28000000.00"));
        let (s2, e2) = year(2027);
        let mut next = with_interest(s2, e2, "98000000", "2000000");
        next.interest_carried = r.interest_after.clone();
        let r2 = compute(&next);
        let c = r2.interest.unwrap();
        assert!(!c.applies);
        assert_eq!(
            (c.brought_forward_used, c.adjustment, c.carried_forward),
            (d("8000000.00"), d("-8000000.00"), d("0.00"))
        );
        assert_eq!(r2.income_before_losses, d("90000000.00"));
        assert!(r2.interest_after.is_empty());
    }

    /// The FTA's example 21 (CTGIDL1): 22.6m brought forward and 19m of the year's own, EBITDA 77m: 23.1m deductible,
    /// the oldest first, so 18.5m of the year's own is carried and the brought-forward is used up.
    #[test]
    fn interest_oldest_first() {
        let (s, e) = year(2026);
        // EBITDA 77m = 52m + 19m + 6m depreciation.
        let mut i = with_interest(s, e, "52000000", "19000000");
        i.accrual.depreciation = d("6000000");
        i.interest_carried = vec![InterestBlock {
            origin_end: date(2025, Month::December, 31),
            amount: d("22600000"),
            periods_left: 10,
        }];
        let r = compute(&i);
        let c = r.interest.unwrap();
        assert_eq!((c.ebitda, c.limit, c.net), (d("77000000.00"), d("23100000.00"), d("41600000.00")));
        assert_eq!(
            (c.brought_forward_used, c.disallowed, c.adjustment),
            (d("22600000.00"), d("18500000.00"), d("-4100000.00"))
        );
        assert_eq!(r.interest_after, [InterestBlock { origin_end: e, amount: d("18500000.00"), periods_left: 10 }]);
    }

    /// A disallowed amount is deducted in the next ten Tax Periods at most; unused in the tenth, it expires (Art. 30(4)).
    /// A six-month period has the 12m in proportion; natural persons and banks are outside the rule.
    #[test]
    fn interest_expires_after_ten_periods_and_exclusions() {
        // 200m brought forward, no EBITDA: 12m a year is deducted (the de minimis) for ten years, 80m is left.
        let block =
            InterestBlock { origin_end: date(2025, Month::December, 31), amount: d("200000000"), periods_left: 10 };
        let mut carried = vec![block];
        for y in 2026..=2035 {
            let (s, e) = year(y);
            let mut i = with_interest(s, e, "0", "0");
            i.interest_carried = carried.clone();
            let r = compute(&i);
            let c = r.interest.as_ref().unwrap();
            assert_eq!(
                (c.brought_forward_used, c.expired, r.income_before_losses),
                (d("12000000.00"), d("0.00"), d("-12000000.00")),
                "{y}"
            );
            carried = r.interest_after;
        }
        assert_eq!((carried[0].amount, carried[0].periods_left), (d("80000000.00"), 0));
        let (s, e) = year(2036);
        let mut i = with_interest(s, e, "0", "0");
        i.interest_carried = carried;
        let r = compute(&i);
        assert_eq!((r.interest.as_ref().unwrap().expired, r.income_before_losses), (d("80000000.00"), d("0.00")));
        assert!(r.interest_after.is_empty());

        let mut half =
            with_interest(date(2026, Month::July, 1), date(2026, Month::December, 31), "-6049315", "6049315.07");
        half.first_period = true;
        let c = compute(&half).interest.unwrap();
        assert_eq!((c.limit, c.disallowed), (d("6049315.07"), d("0.00")), "12m x 184 / 365 = 6,049,315.07");
        let (s, e) = year(2026);
        let mut np = with_interest(s, e, "0", "20000000");
        (np.entity, np.turnover) = (Entity::NaturalPerson, Some(d("5000000")));
        let mut bank = with_interest(s, e, "0", "20000000");
        bank.interest_excluded = true;
        assert!(compute(&np).interest.is_none() && compute(&bank).interest.is_none());
        assert_eq!(compute(&bank).income_before_losses, d("0.00"));
    }

    /// Art. 38: A has 1,000,000 of losses and B 800,000 of taxable income: 600,000 (75%) can move. A's pool falls by
    /// 600,000 after its own use; B uses its own losses first and the received ones within what is left of the cap.
    #[test]
    fn losses_transferred_between_companies() {
        let (s, e) = year(2026);
        let mut a = input(s, e, "0", "5000000");
        a.losses = vec![LossBlock { origin_end: date(2025, Month::December, 31), amount: d("1000000") }];
        a.losses_transferred = vec![Given { from: None, amount: d("600000") }];
        let r = compute(&a);
        assert_eq!((r.losses_transferred, r.losses_after[0].amount), (d("600000.00"), d("400000.00")));
        let mut b = input(s, e, "800000", "5000000");
        b.losses_received = d("600000");
        let r = compute(&b);
        assert_eq!((r.losses_received, r.taxable_income, r.tax), (d("600000.00"), d("200000.00"), d("0.00")));
        // Own losses of 500,000 first: 100,000 of the 600,000 cap is left, the other 500,000 received are lost.
        b.losses = vec![LossBlock { origin_end: date(2025, Month::December, 31), amount: d("500000") }];
        let r = compute(&b);
        assert_eq!(
            (r.losses_used, r.losses_received, r.losses_received_unused),
            (d("500000.00"), d("100000.00"), d("500000.00"))
        );
        assert!(r.warnings.contains(&"loss_transfer_unused".to_string()));
        // More than A has: only what is there leaves, and the return says so.
        a.losses_transferred = vec![Given { from: None, amount: d("1000000.01") }];
        let r = compute(&a);
        assert_eq!((r.losses_transferred, r.losses_after.len()), (d("1000000.00"), 0));
        assert!(r.warnings.contains(&"loss_transfer_exceeds_available".to_string()));
    }

    /// Losses of 500,000 (2024) and 700,000 (2025) under an ownership held since 1 January 2025 (Art. 38(1)(d)): the
    /// 700,000 can move and the older ones stay; one fils more cannot. 300,000 more income in 2025 leaves 400,000 to move,
    /// whatever an undated transfer takes of the older loss, and a filed return takes the same from a changed pool.
    #[test]
    fn a_transfer_is_made_of_losses_since_the_ownership() {
        let ((s, e), old) = (year(2025), date(2024, Month::December, 31));
        let block = |origin_end, amount| LossBlock { origin_end, amount: d(amount) };
        let since = |amount| Given { from: Some(s), amount: d(amount) };
        let mut i = input(s, e, "-700000", "5000000");
        i.losses = vec![block(old, "500000")];
        for (asked, over) in [("700000", false), ("700000.01", true)] {
            i.losses_transferred = vec![since(asked)];
            let r = compute(&i);
            assert_eq!((r.losses_transferred, &r.losses_after), (d("700000.00"), &i.losses), "{asked}");
            assert_eq!(r.warnings.contains(&"loss_transfer_exceeds_available".to_string()), over, "{asked}");
        }
        i.losses_transferred = vec![since("700000"), Given { from: None, amount: d("200000") }];
        let filed = compute(&i);
        assert_eq!((filed.losses_transferred, &filed.losses_after), (d("900000.00"), &vec![block(old, "300000.00")]));
        let again = relieve_again(&filed, d("300000"), e, brought_in(&filed, e), Decimal::ZERO);
        assert_eq!(again.transfers, [since("400000.00"), Given { from: None, amount: d("200000.00") }]);
        assert_eq!(again.losses_after, [block(old, "300000.00")]);
        assert_eq!(losses_through(&filed, &[block(old, "600000")], e), (vec![block(old, "400000.00")], true));
        assert_eq!(losses_through(&filed, &[block(old, "100000")], e), (vec![], false), "100,000 short");
    }

    /// Participation income, unrealised gains under the realisation basis and downward transfer pricing
    /// adjustments come out of taxable income; upward adjustments go in.
    #[test]
    fn other_adjustments_before_losses() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "1000000", "5000000");
        i.accrual.participation = d("100000");
        i.accrual.unrealised = d("-3000");
        i.accrual.add_backs.transfer_pricing = d("20000");
        i.accrual.tp_downward = d("5000");
        let r = compute(&i);
        // 1,000,000 + 20,000 - 100,000 + 3,000 - 5,000
        assert_eq!(r.income_before_losses, d("918000.00"));
        assert_eq!(
            (r.participation_exempt, r.unrealised_excluded, r.tp_adjustment),
            (d("100000.00"), d("-3000.00"), d("15000.00"))
        );
    }

    fn rd_project(staff: &str, consumables: &str) -> RdSpend {
        RdSpend { project_id: Uuid::nil(), staff_costs: d(staff), consumables: d(consumables), ..Default::default() }
    }

    fn rd_claim(staff: &str, projects: Vec<RdSpend>) -> Option<RdClaim> {
        Some(RdClaim { staff: d(staff), projects, qfzp_taxed: false, ..Default::default() })
    }

    /// MD 24/2026 Art. 2(1), (7): 15% on the first AED 1m (2 R&D Staff), 35% on the next 1m (6), 50% up to 5m (14);
    /// fewer staff take a slice at the highest rate they reach, fewer than 2 earn nothing, nothing above 5m (AED 2m at
    /// most).
    #[test]
    fn rd_tiers_at_their_boundaries() {
        let credit = |qre: &str, staff: &str| rd_tiers(d(qre), d(staff)).iter().map(|t| t.credit).sum::<Decimal>();
        assert_eq!(credit("1000000", "2"), d("150000.00"));
        // One fils above the first slice: 0.35 x 0.10 = 0.035, to the fils away from zero.
        assert_eq!(
            rd_tiers(d("1000000.10"), d("6")),
            [
                RdTier { portion: d("1000000.00"), rate: d("0.15"), credit: d("150000.00") },
                RdTier { portion: d("0.10"), rate: d("0.35"), credit: d("0.04") }
            ]
        );
        assert_eq!(credit("5000000", "14"), d("2000000.00"));
        assert_eq!(credit("9000000", "14"), d("2000000.00"), "nothing above AED 5m");
        assert!(rd_tiers(d("3000000"), d("1.99")).is_empty());
        assert_eq!(credit("3000000", "2"), d("450000.00"));
        assert_eq!(credit("3000000", "5.99"), d("450000.00"));
        assert_eq!(credit("3000000", "6"), d("850000.00"));
        assert_eq!(credit("3000000", "13.99"), d("850000.00"));
        assert_eq!(credit("3000000", "14"), d("1000000.00"));
    }

    /// An approved project with AED 600,000 of qualifying spend: 15% = 90,000 off the tax left after the foreign tax
    /// credit (Art. 44); staff costs count at 130% (MD 24/2026 Art. 8(3)).
    #[test]
    fn rd_credit_after_the_foreign_tax_credit() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "2000000", "5000000");
        i.foreign_tax = vec![ForeignSource {
            country: "GB".into(),
            income: Some(d("200000")),
            tax_paid: d("10000"),
            evidence: None,
        }];
        i.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let r = compute(&i);
        assert_eq!(
            (r.tax, r.foreign_tax_credit, r.rd_tax_credit, r.payable),
            (d("146250.00"), d("10000.00"), d("90000.00"), d("46250.00"))
        );
        let rd = r.rd.as_ref().unwrap();
        assert_eq!((rd.expenditure, rd.credit, rd.carried_forward), (d("600000.00"), d("90000.00"), d("0.00")));
        assert_eq!(r.rd_after.last_claim, Some(RdLastClaim { end: e, qfzp: false }));
        assert_eq!(r.rd_after.used, d("90000.00"));
        // 400,000 of staff costs: 520,000 with the uplift, plus 100,000 of consumables.
        i.rd = rd_claim("2", vec![rd_project("400000", "100000")]);
        let r = compute(&i);
        let rd = r.rd.as_ref().unwrap();
        assert_eq!(
            (rd.lines[0].spend_total, rd.lines[0].uplift, rd.expenditure),
            (d("500000.00"), d("120000.00"), d("620000.00"))
        );
        assert_eq!(r.rd_tax_credit, d("93000.00"));
        // Nothing to report: no schedule, as before.
        i.rd = None;
        let r = compute(&i);
        assert!(r.rd.is_none() && r.rd_after.is_empty() && r.rd_tax_credit.is_zero());
    }

    #[test]
    fn corrected_credit_settlement_restores_origins_and_relimits_foreign_tax() {
        let (start, end) = year(2027);
        let mut i = input(start, end, "2000000", "5000000");
        i.foreign_tax = vec![ForeignSource { income: Some(d("200000")), tax_paid: d("10000"), ..Default::default() }];
        i.rd_carried.credits.push(RdBlock { origin_end: year(2026).1, amount: d("8000") });
        i.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let mut r = compute(&i);
        assert!(r.rd_after.credits.is_empty());
        r.taxable_income = d("500000");
        r.tax = d("11250");
        resettle(&mut r, vec![]);
        assert_eq!((r.foreign_tax_credit, r.rd_tax_credit, r.payable), (d("4500"), d("6750"), d("0")));
        assert_eq!(
            r.rd_after.credits,
            [RdBlock { origin_end: year(2026).1, amount: d("1250") }, RdBlock { origin_end: end, amount: d("90000") },]
        );
        let previous = r.clone();
        resettle(&mut r, vec![]);
        assert_eq!(r, previous);
    }

    /// AED 500,000 per project and period, without the uplift (CD 215/2025 Art. 5(3)(b)).
    #[test]
    fn rd_project_below_the_minimum_earns_nothing() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "2000000", "5000000");
        i.rd = rd_claim("2", vec![rd_project("0", "499999.99")]);
        let r = compute(&i);
        let rd = r.rd.as_ref().unwrap();
        assert_eq!(
            (rd.credit, r.rd_tax_credit, rd.blockers.clone()),
            (d("0.00"), Decimal::ZERO, vec!["no_project_at_minimum".to_string()])
        );
        assert_eq!(r.payable, d("146250.00"));
        // The uplift does not lift a project over the minimum.
        i.rd = rd_claim("2", vec![rd_project("400000", "99999.99")]);
        assert!(compute(&i).rd_tax_credit.is_zero());
        i.rd = rd_claim("2", vec![rd_project("0", "500000")]);
        assert_eq!(compute(&i).rd_tax_credit, d("75000.00"));
        // A project below the minimum adds nothing to one above it.
        i.rd = rd_claim("2", vec![rd_project("0", "500000"), rd_project("0", "499999.99")]);
        assert_eq!(compute(&i).rd.unwrap().expenditure, d("500000.00"));
    }

    /// No credit with Small Business Relief (CD 215/2025 Art. 4(2)), for a natural person (Art. 1), in a period
    /// starting before 2026 (Art. 13), for a Qualifying Free Zone Person whose R&D income is not taxed at 9% (Art. 3(2)),
    /// or with fewer than 2 R&D Staff (MD 24/2026 Art. 2(1)).
    #[test]
    fn rd_blocked_with_relief_and_before_2026() {
        let blockers = |i: &Input| compute(i).rd.unwrap().blockers;
        let (s, e) = year(2026);
        let mut i = input(s, e, "900000", "2000000");
        i.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let r = compute(&i);
        assert_eq!(
            (r.rd_tax_credit, r.payable, r.rd_after.credits[0].amount),
            (d("47250.00"), d("0.00"), d("42750.00"))
        );
        i.sbr_elected = true;
        let r = compute(&i);
        assert_eq!(
            (r.sbr_applied, r.rd_tax_credit, r.rd.unwrap().blockers),
            (true, Decimal::ZERO, vec!["small_business_relief".to_string()])
        );
        let mut np = input(s, e, "2000000", "5000000");
        (np.entity, np.turnover, np.rd) =
            (Entity::NaturalPerson, Some(d("5000000")), rd_claim("2", vec![rd_project("0", "600000")]));
        assert_eq!(blockers(&np), ["natural_person"]);
        // A period starting the day before 2026, and one starting on 1 January 2026.
        let mut early = input(date(2025, Month::December, 31), date(2026, Month::December, 30), "2000000", "5000000");
        early.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        assert_eq!(blockers(&early), ["period_before_2026"]);
        early.start = date(2026, Month::January, 1);
        assert!(blockers(&early).is_empty());
        let mut fz = input(s, e, "2000000", "5000000");
        (fz.qualifying_free_zone, fz.rd) = (true, rd_claim("2", vec![rd_project("0", "600000")]));
        assert_eq!(blockers(&fz), ["qualifying_free_zone_person"]);
        fz.rd.as_mut().unwrap().qfzp_taxed = true;
        assert_eq!(compute(&fz).rd_tax_credit, d("90000.00"));
        fz.rd.as_mut().unwrap().staff = d("1.99");
        assert_eq!(blockers(&fz), ["staff_below_minimum"]);
    }

    /// A disclosure's loss relief (`relieve_again`) is the return's (`compute`) on the corrected income: a loss created,
    /// a loss reduced, losses brought in used up or given back, with transfers both ways, under the continuity rule and
    /// under Small Business Relief (nothing used or created, Art. 21(2)(d)). Only the dates of losses given back differ.
    #[test]
    fn a_corrected_period_relieves_its_losses_as_its_return_would() {
        let (s27, e27) = year(2027);
        let figures = |r: &Result| {
            let carried: Decimal = r.losses_after.iter().map(|b| b.amount).sum();
            let a = (r.income_before_losses, r.taxable_income, r.losses_used, r.loss_created, r.losses_forfeited);
            (a, (carried, r.losses_received, r.losses_received_unused, r.losses_transferred, r.tax_without_sbr))
        };
        let pool = vec![
            LossBlock { origin_end: date(2025, Month::December, 31), amount: d("300000") },
            LossBlock { origin_end: date(2026, Month::December, 31), amount: d("500000") },
        ];
        type Setup = fn(&mut Input);
        let cases: [(&str, Setup); 6] = [
            ("1000000", |_| {}),
            ("-200000", |_| {}),
            ("400000", |i| i.losses_received = d("200000")),
            ("400000", |i| i.losses_transferred = vec![Given { from: None, amount: d("100000") }]),
            ("900000", |i| i.loss_continuity = false),
            ("100000", |i| (i.sbr_elected, i.accrual.revenue) = (true, d("2000000"))),
        ];
        for (income, setup) in cases {
            let mut i = input(s27, e27, income, "5000000");
            i.losses = pool.clone();
            setup(&mut i);
            let filed = compute(&i);
            for change in ["-3000000", "-800000", "-100000", "0", "250000", "4000000"] {
                let mut j = i.clone();
                j.accrual.accounting_income += d(change);
                let again = relieve_again(&filed, d(change), e27, brought_in(&filed, e27), Decimal::ZERO);
                let want = compute(&j);
                assert_eq!(figures(&again), figures(&want), "{income} {change}");
                assert_eq!(again.losses_after, want.losses_after, "the losses given back keep their dates");
                let back = relieve_again(&again, -d(change), e27, brought_in(&again, e27), Decimal::ZERO);
                assert_eq!(back.taxable_income, filed.taxable_income);
            }
        }
        // 1,000,000 filed used 750,000 of the 800,000; -900,000 gives back 675,000 of it: 225,000 of 2025 (75,000 used
        // now) and the 450,000 of 2026, with their dates. A result that did not record its pool dates them from CT's start.
        let mut i = input(s27, e27, "1000000", "5000000");
        i.losses = pool.clone();
        let filed = compute(&i);
        let block = |y: i32, a: &str| LossBlock { origin_end: date(y, Month::December, 31), amount: d(a) };
        let again = relieve_again(&filed, d("-900000"), e27, brought_in(&filed, e27), Decimal::ZERO);
        assert_eq!(again.losses_after, [block(2025, "225000.00"), block(2026, "500000")]);
        let old = Result { losses_brought_in: vec![], ..filed };
        let again = relieve_again(&old, d("-900000"), e27, brought_in(&old, e27), Decimal::ZERO);
        let given_back = LossBlock { origin_end: sbr_window().0, amount: d("675000.00") };
        assert_eq!(again.losses_after, [given_back, block(2026, "50000")]);
        // The pool a disclosure of an earlier period left it: 500,000 of 2026 instead of the 800,000 filed.
        let again = relieve_again(&old, Decimal::ZERO, e27, vec![block(2026, "500000")], Decimal::ZERO);
        assert_eq!(
            (again.losses_available, again.losses_used, again.taxable_income, again.losses_after),
            (d("500000.00"), d("500000.00"), d("500000.00"), vec![])
        );
    }

    /// A filed period keeps the losses it used; what was carried into it since passes through (Art. 37(4)), and it is
    /// flagged when it used more than is there or, held back by its pool, less than it now had to.
    #[test]
    fn losses_pass_through_a_filed_period() {
        let (s27, e27) = year(2027);
        let e26 = date(2026, Month::December, 31);
        let block = |amount: &str| vec![LossBlock { origin_end: e26, amount: d(amount) }];
        let mut i = input(s27, e27, "1000000", "5000000");
        i.losses = block("800000");
        let capped = compute(&i);
        assert_eq!(losses_through(&capped, &i.losses, e27), (capped.losses_after.clone(), true));
        assert_eq!(losses_through(&capped, &block("1000000"), e27), (block("250000.00"), true), "75% still binds");
        assert_eq!(losses_through(&capped, &block("500000"), e27), (vec![], false), "750,000 used, 500,000 there");
        i.losses = block("300000");
        let short = compute(&i);
        assert_eq!(losses_through(&short, &block("500000"), e27), (block("200000"), false), "had to use 500,000");
        // A loss period adds its own; continuity failed: nothing carried in survives.
        let mut l = input(s27, e27, "-100000", "5000000");
        l.losses = block("300000");
        let own = LossBlock { origin_end: e27, amount: d("100000.00") };
        assert_eq!(
            losses_through(&compute(&l), &block("400000"), e27),
            ([block("400000"), vec![own.clone()]].concat(), true)
        );
        l.loss_continuity = false;
        assert_eq!(losses_through(&compute(&l), &block("400000"), e27), (vec![own.clone()], true));
        // Continuity failed with nothing carried in: a loss restored since does not pass either (Art. 39).
        l.losses = vec![];
        assert_eq!(losses_through(&compute(&l), &block("400000"), e27), (vec![own], true));
    }

    /// Unused credit is carried and used the next year, the oldest first, before the year's own (CD 215/2025 Art. 6).
    #[test]
    fn rd_unused_credit_used_next_year_oldest_first() {
        let (s26, e26) = year(2026);
        let mut a = input(s26, e26, "500000", "5000000");
        a.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let r26 = compute(&a);
        // Tax 11,250 takes that much of the 90,000; 78,750 is carried.
        assert_eq!((r26.rd_tax_credit, r26.payable), (d("11250.00"), d("0.00")));
        assert_eq!(r26.rd_after.credits, [RdBlock { origin_end: e26, amount: d("78750.00") }]);
        let (s27, e27) = year(2027);
        let mut b = input(s27, e27, "1375000", "5000000");
        b.rd = rd_claim("2", vec![rd_project("0", "500000")]);
        b.rd_carried = r26.rd_after.clone();
        let r27 = compute(&b);
        // Tax 90,000: the 78,750 of 2026, then 11,250 of 2027's 75,000.
        assert_eq!((r27.rd_tax_credit, r27.payable), (d("90000.00"), d("0.00")));
        assert_eq!(r27.rd_after.credits, [RdBlock { origin_end: e27, amount: d("63750.00") }]);
        // Filed as it is, 2027 hands on what it carries; 5,000 of 2026's restored since (a disclosure) goes first in
        // the 90,000 it used, so 5,000 more of 2027's own is left.
        assert_eq!(rd_through(&r27, &b.rd_carried, e27), r27.rd_after);
        let mut restored = b.rd_carried.clone();
        restored.credits[0].amount += d("5000");
        assert_eq!(rd_through(&r27, &restored, e27).credits, [RdBlock { origin_end: e27, amount: d("68750.00") }]);
        assert_eq!((r27.rd_after.used, r27.rd.unwrap().brought_forward), (d("101250.00"), d("78750.00")));
        // No claim in 2028: the carried credit alone, and it does not lapse.
        let (s28, e28) = year(2028);
        let mut c = input(s28, e28, "400000", "5000000");
        c.rd_carried = r27.rd_after.clone();
        let r28 = compute(&c);
        assert_eq!((r28.rd_tax_credit, r28.rd_after.credits[0].amount), (d("2250.00"), d("61500.00")));
        assert_eq!(r28.rd_after.last_claim, Some(RdLastClaim { end: e27, qfzp: false }), "the last claim stays 2027's");
        // Ownership changed and the business did not carry on: the credits carried in are lost (MD 24/2026 Art. 5(1)).
        c.loss_continuity = false;
        let r = compute(&c);
        assert_eq!((r.rd_tax_credit, r.rd.as_ref().unwrap().forfeited), (Decimal::ZERO, d("63750.00")));
        assert!(r.rd_after.credits.is_empty() && r.warnings.contains(&"rd_forfeited_continuity".to_string()));
    }

    /// MD 24/2026 Art. 16(2): within five years of the end of the last claim's period, Small Business Relief, becoming a
    /// Qualifying Free Zone Person or ceasing to be a Taxable Person repays the credits used and loses the rest.
    #[test]
    fn disclosure_reverses_sbr_clawback() {
        let (s, e) = year(2026);
        let mut a = input(s, e, "500000", "2000000");
        a.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let (s, e) = year(2027);
        let mut b = input(s, e, "500000", "2900000");
        b.rd_carried = compute(&a).rd_after;
        b.sbr_elected = true;
        let filed = compute(&b);
        assert_eq!(filed.rd.as_ref().unwrap().clawback, d("11250"));
        let figures = serde_json::json!({"taxable_income":"0.00", "ct_result": filed});
        let corrected = crate::disclosures::ct_corrected(&figures, (d("200000"), &[], d("200000")), e, None, None);
        let r = crate::filings::ct_result(&corrected).unwrap();
        assert_eq!((r.tax, r.rd_tax_credit, r.payable), (d("29250"), d("29250"), d("0")));
        let schedule = r.rd.unwrap();
        assert_eq!((schedule.forfeited, schedule.clawback, schedule.carried_forward), (d("0"), d("0"), d("49500")));
        assert!(!r.warnings.iter().any(|w| w.contains("clawback")));

        // Conversely, restoring relief suspends that year's own claim.
        a.sbr_elected = true;
        a.accrual.revenue = d("3100000");
        let mut r = compute(&a);
        assert_eq!(r.rd.as_ref().unwrap().credit, d("90000"));
        for (change, credit) in [("-200000", "0"), ("200000", "90000")] {
            correct_revenue(&mut r, d(change), None);
            rd_reconsider(&mut r, &RdCarry::default(), a.end);
            assert_eq!(r.rd.as_ref().unwrap().credit, d(credit));
            assert_eq!(r.rd_after.credits.iter().map(|b| b.amount).sum::<Decimal>(), d(credit));
        }
    }

    #[test]
    fn rd_clawback_within_five_years() {
        assert_eq!(rd_clawback_until(date(2026, Month::December, 31)), date(2031, Month::December, 31));
        assert_eq!(rd_clawback_until(date(2028, Month::February, 29)), date(2033, Month::February, 28));
        let carried = RdCarry {
            credits: vec![RdBlock { origin_end: date(2026, Month::December, 31), amount: d("10000") }],
            used: d("50000"),
            last_claim: Some(RdLastClaim { end: date(2026, Month::December, 31), qfzp: false }),
        };
        let with = |y: i32, profit: &str, revenue: &str| {
            let (s, e) = year(y);
            let mut i = input(s, e, profit, revenue);
            i.rd_carried = carried.clone();
            i
        };
        let mut fz = with(2031, "2000000", "5000000");
        fz.qualifying_free_zone = true;
        let r = compute(&fz);
        let rd = r.rd.as_ref().unwrap();
        assert_eq!((rd.clawback, rd.forfeited, r.rd_tax_credit), (d("50000.00"), d("10000.00"), Decimal::ZERO));
        assert!(r.rd_after.is_empty() && r.warnings.contains(&"rd_clawback".to_string()));
        // From 2032 the window has closed: the credit carried is used as any other.
        let mut later = with(2032, "2000000", "5000000");
        later.qualifying_free_zone = true;
        let r = compute(&later);
        assert_eq!((r.rd.as_ref().unwrap().clawback, r.rd_tax_credit), (d("0.00"), d("10000.00")));
        // A claim made as a Qualifying Free Zone Person stays when it still is one.
        let mut still = with(2027, "2000000", "5000000");
        (still.qualifying_free_zone, still.rd_carried.last_claim.as_mut().unwrap().qfzp) = (true, true);
        assert!(compute(&still).rd.unwrap().clawback.is_zero());
        // Small Business Relief in 2027.
        let mut sbr = with(2027, "600000", "2000000");
        sbr.sbr_elected = true;
        assert_eq!(compute(&sbr).rd.unwrap().clawback, d("50000.00"));
        // An Exempt Person from 2027.
        let mut exempt = with(2027, "2000000", "5000000");
        exempt.exempt_from = Some(date(2027, Month::January, 1));
        exempt.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let r = compute(&exempt);
        assert_eq!((r.taxable_person, r.rd_after.is_empty()), (false, true));
        let rd = r.rd.unwrap();
        assert_eq!((rd.clawback, rd.credit, rd.blockers), (d("50000.00"), d("0.00"), vec!["not_taxable".to_string()]));
        // Nothing used yet: there is nothing to repay, only the credit carried is lost.
        let mut unused = with(2027, "600000", "2000000");
        (unused.sbr_elected, unused.rd_carried.used) = (true, Decimal::ZERO);
        let r = compute(&unused);
        assert_eq!((r.rd.as_ref().unwrap().clawback, r.rd.as_ref().unwrap().forfeited), (d("0.00"), d("10000.00")));
        assert!(r.warnings.contains(&"rd_forfeited_clawback".to_string()));
        assert!(!r.warnings.contains(&"rd_clawback".to_string()), "{:?}", r.warnings);
    }

    /// A filed period that lost the credits carried in (ownership, MD 24/2026 Art. 5(1); a claw-back, Art. 16(2)) loses a
    /// credit a disclosure of an earlier period restores since too, even when nothing was carried in when it was filed;
    /// the credit used before it keeps counting for a later claw-back, and it is short of nothing it never had.
    #[test]
    fn rd_through_a_period_that_lost_what_it_carried() {
        let (s26, e26) = year(2026);
        let (s27, e27) = year(2027);
        let block = |amount: &str| RdBlock { origin_end: e26, amount: d(amount) };
        let last = Some(RdLastClaim { end: e26, qfzp: false });
        // 2026 used all of its 90,000; in 2027 ownership changed and the business did not carry on, nothing carried in.
        let mut a = input(s26, e26, "2000000", "5000000");
        a.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        let r26 = compute(&a);
        assert_eq!((r26.rd_after.credits.len(), r26.rd_after.used), (0, d("90000.00")));
        let mut b = input(s27, e27, "2000000", "5000000");
        (b.rd_carried, b.loss_continuity) = (r26.rd_after.clone(), false);
        let r27 = compute(&b);
        let rd = r27.rd.as_ref().unwrap();
        assert_eq!((rd.forfeited, rd.carried_lost.as_deref()), (d("0.00"), Some("continuity")));
        // A 2026 disclosure gives 52,750 back: it does not pass 2027, and 37,250 stays used.
        let restored = RdCarry { credits: vec![block("52750")], used: d("37250"), last_claim: last.clone() };
        let out = rd_through(&r27, &restored, e27);
        assert_eq!((out.credits, out.used, out.last_claim), (vec![], d("37250"), last.clone()));
        // 2026 carried 78,750 that 2027 lost; a disclosure raising 2026's use to 71,250 counts in what was used.
        let mut c = input(s26, e26, "500000", "5000000");
        c.rd = a.rd.clone();
        let mut b = input(s27, e27, "2000000", "5000000");
        (b.rd_carried, b.loss_continuity) = (compute(&c).rd_after, false);
        let r27 = compute(&b);
        assert_eq!((r27.rd.as_ref().unwrap().forfeited, r27.rd_after.used), (d("78750.00"), d("11250.00")));
        let more = RdCarry { credits: vec![block("18750")], used: d("71250"), last_claim: last.clone() };
        assert_eq!(
            rd_through(&r27, &more, e27),
            RdCarry { credits: vec![], used: d("71250"), last_claim: last.clone() }
        );
        assert_eq!(rd_shortfall(&r27, &more, e27), Decimal::ZERO);
        // Continuity held: what is carried in passes, and the return is short of what it used beyond it.
        b.loss_continuity = true;
        let held = compute(&b);
        assert_eq!(held.rd.as_ref().unwrap().carried_lost, None);
        assert_eq!(rd_through(&held, &more, e27).used, d("150000.00"));
        assert_eq!(rd_shortfall(&held, &more, e27), d("60000.00"));
        // 2027 applies Small Business Relief with nothing used nor carried: the claw-back starts afresh, so neither the
        // credit nor the use a disclosure restores since passes it.
        let mut sbr = input(s27, e27, "600000", "2000000");
        (sbr.sbr_elected, sbr.rd_carried) = (true, RdCarry { credits: vec![], used: Decimal::ZERO, last_claim: last });
        let r = compute(&sbr);
        let rd = r.rd.as_ref().unwrap();
        assert_eq!((rd.clawback, rd.forfeited, rd.carried_lost.as_deref()), (d("0.00"), d("0.00"), Some("clawback")));
        assert_eq!(rd_through(&r, &more, e27), RdCarry::default());
    }

    /// Small Business Relief deems taxable income nil (MD 73/2023 Art. 4): a disclosure kept before it was worked out in
    /// income before losses holds its change in taxable income, which counts once.
    #[test]
    fn relieved_again_under_small_business_relief_counts_an_older_change_once() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "400000", "2000000");
        i.sbr_elected = true;
        let filed = compute(&i);
        let older = Result { taxable_income: d("50000.00"), ..filed };
        let once = relieve_again(&older, d("10000"), e, vec![], Decimal::ZERO);
        assert_eq!((once.income_before_losses, once.taxable_income), (d("460000.00"), d("0.00")));
        let twice = relieve_again(&once, d("10000"), e, vec![], Decimal::ZERO);
        assert_eq!((twice.income_before_losses, twice.taxable_income), (d("470000.00"), d("0.00")));
        // Less received than nothing is none (Art. 38).
        let less = Result { losses_received_unused: d("-50000"), ..once };
        assert_eq!(relieve_again(&less, Decimal::ZERO, e, vec![], Decimal::ZERO).losses_received_unused, d("0.00"));
    }

    /// A filed period whose result has no R&D schedule (nothing carried in nor claimed when it was filed) meets a credit a
    /// change before it brings since: its disclosure uses it (`rd_rebase`, CD 215/2025 Art. 6(2)); under Small Business
    /// Relief within five years of that credit's claim nothing passes it (MD 24/2026 Art. 16(2)). A period without a claim
    /// of its own hands on the last claim that reaches it now, not the one it was filed with.
    #[test]
    fn rd_reaching_a_period_filed_without_a_schedule() {
        let (s27, e27) = year(2027);
        let (s28, e28) = year(2028);
        let e26 = year(2026).1;
        let claim = |end: Date| Some(RdLastClaim { end, qfzp: false });
        let carried = RdCarry {
            credits: vec![RdBlock { origin_end: e26, amount: d("50000") }],
            used: d("25000"),
            last_claim: claim(e26),
        };
        let r27 = compute(&input(s27, e27, "1375000", "5000000"));
        assert!(r27.rd.is_none());
        let mut r = r27.clone();
        rd_rebase(&mut r, &carried, e27);
        resettle(&mut r, vec![]);
        assert_eq!((r.rd_tax_credit, r.payable), (d("50000.00"), d("40000.00")));
        assert_eq!((r.rd_after.credits.len(), r.rd_after.used), (0, d("75000.00")));
        assert_eq!(r.rd.as_ref().map(|s| s.brought_forward), Some(d("50000.00")));
        let mut sbr = input(s27, e27, "600000", "2000000");
        sbr.sbr_elected = true;
        let r = compute(&sbr);
        assert!(r.rd.is_none() && r.sbr_applied);
        assert_eq!(rd_through(&r, &carried, e27), RdCarry::default());
        // A Qualifying Free Zone Person since the claim, and a period starting within the five years though ending after
        // them (a changed financial year), claw back too.
        let mut fz = input(s27, e27, "1375000", "5000000");
        fz.qualifying_free_zone = true;
        let r = compute(&fz);
        assert!(r.rd.is_none() && r.qualifying_free_zone);
        assert_eq!(rd_through(&r, &carried, e27), RdCarry::default());
        // The last claim's period ended 30 June 2026: the five years end on 30 June 2031.
        let late = RdCarry { last_claim: claim(date(2026, Month::June, 30)), ..carried.clone() };
        let (s31, e31) = year(2031);
        let mut r = compute(&sbr);
        r.start = Some(s31);
        assert_eq!(rd_through(&r, &late, e31), RdCarry::default(), "starts within the five years");
        r.start = Some(date(2031, Month::July, 1));
        assert_eq!(rd_through(&r, &late, e31).credits.len(), 1, "starts after them");
        r.start = None; // kept before its start was: by its end
        assert_eq!(rd_through(&r, &late, e31).credits.len(), 1);
        // 2028 was filed with 2026's credit carried in; a 2027 claim worked out since is the last one now.
        let mut c = input(s28, e28, "400000", "5000000");
        c.rd_carried = carried.clone();
        let filed = compute(&c);
        let now = RdCarry { last_claim: claim(e27), ..carried };
        assert_eq!(rd_through(&filed, &now, e28).last_claim, claim(e27));
    }

    /// CD 215/2025 Art. 9(3): a claim in a return submitted after its due date is not considered unless the FTA accepts
    /// it in exceptional circumstances.
    #[test]
    fn rd_claim_after_the_due_date_needs_the_ftas_acceptance() {
        let (s, e) = year(2026);
        let mut i = input(s, e, "900000", "2000000");
        i.rd = rd_claim("2", vec![rd_project("0", "600000")]);
        assert_eq!(compute(&i).rd_tax_credit, d("47250.00"));
        i.rd_late = true;
        let r = compute(&i);
        assert_eq!((r.rd_tax_credit, r.rd.unwrap().blockers), (Decimal::ZERO, vec!["claimed_after_due_date".into()]));
        i.rd.as_mut().unwrap().accepted_late = true;
        assert_eq!(compute(&i).rd_tax_credit, d("47250.00"));
    }

    /// Each loss and R&D credit carried in meets the ownership test from the start of the period it arose in (Art.
    /// 39(1)(a); MD 24/2026 Art. 5(1)(a)): the register failing from 2025 (`continuity_cut` 2025-12-31), 2027 loses the
    /// 2024 loss and the 2025 credit and keeps the 2026 ones. Filed so, a loss or credit of those periods a disclosure
    /// gives back since stops there on every path through it: passed on, short of, rebased, relieved again.
    #[test]
    fn each_loss_and_credit_is_tested_from_its_own_period() {
        let (s27, e27) = year(2027);
        let (e24, e25, e26) = (year(2024).1, year(2025).1, year(2026).1);
        let loss = |origin_end, amount: &str| LossBlock { origin_end, amount: d(amount) };
        let credit = |origin_end, amount: &str| RdBlock { origin_end, amount: d(amount) };
        let mut i = input(s27, e27, "1000000", "5000000");
        i.losses = vec![loss(e24, "100000"), loss(e26, "200000")];
        let last_claim = Some(RdLastClaim { end: e26, qfzp: false });
        i.rd_carried = RdCarry { credits: vec![credit(e25, "10000"), credit(e26, "20000")], used: d("0"), last_claim };
        i.continuity_cut = Some(e25);
        let r = compute(&i);
        // 200,000 used of the 750,000 allowed; 800,000 taxed 38,250, 20,000 of it paid by the credit.
        let rd = r.rd.as_ref().unwrap();
        assert_eq!(
            (r.losses_used, r.losses_forfeited, r.taxable_income),
            (d("200000.00"), d("100000.00"), d("800000.00"))
        );
        assert_eq!((rd.forfeited, rd.used, rd.carried_lost.as_deref()), (d("10000.00"), d("20000.00"), None));
        assert_eq!((r.payable, r.continuity_failed, r.continuity_cut), (d("18250.00"), false, Some(e25)));
        assert!(
            ["losses_forfeited_continuity", "rd_forfeited_continuity"]
                .iter()
                .all(|w| r.warnings.contains(&w.to_string()))
        );
        let pool = vec![loss(e24, "50000"), loss(e26, "200000")];
        assert_eq!(losses_through(&r, &pool, e27), (vec![], true));
        let carried = RdCarry { credits: vec![credit(e25, "5000"), credit(e26, "20000")], ..i.rd_carried.clone() };
        assert_eq!(rd_through(&r, &carried, e27).credits, vec![]);
        let only_old = RdCarry { credits: vec![credit(e25, "30000")], ..i.rd_carried.clone() };
        assert_eq!(rd_shortfall(&r, &only_old, e27), d("20000.00"));
        let mut rebased = r.clone();
        rd_rebase(&mut rebased, &carried, e27);
        resettle(&mut rebased, vec![]);
        assert_eq!((rebased.rd.as_ref().unwrap().forfeited, rebased.payable), (d("5000.00"), d("18250.00")));
        let again = relieve_again(&r, d("400000"), e27, pool, Decimal::ZERO);
        assert_eq!(
            (again.losses_used, again.losses_forfeited, again.taxable_income),
            (d("200000.00"), d("50000.00"), d("1200000.00"))
        );
        // Not tested: a listed company (Art. 39(3); MD Art. 5(2)) and a natural person's losses; the return's answer
        // that the business did not carry on loses all of them.
        let natural = |i: &mut Input| (i.entity, i.turnover) = (Entity::NaturalPerson, Some(d("5000000")));
        type Case = (fn(&mut Input), &'static str, &'static str);
        let cases: [Case; 3] = [
            (|i| i.listed = true, "0.00", "0.00"),
            (natural, "0.00", "0.00"),
            (|i| i.loss_continuity = false, "300000.00", "30000.00"),
        ];
        for (set, losses, credits) in cases {
            let mut x = i.clone();
            set(&mut x);
            let r = compute(&x);
            assert_eq!((r.losses_forfeited, r.rd.unwrap().forfeited), (d(losses), d(credits)));
            assert_eq!(r.continuity_cut, None);
        }
    }

    /// An impairment of 100,000 on an account of the realisation basis is found by its entry, also where a gain of 40,000 on
    /// another investment nets the account to 60,000. Reversed in full, or booked in other parts, the user is asked; an
    /// account that does not hold as much is no question.
    #[test]
    fn an_impairment_is_matched_before_its_account_is_netted() {
        let line = || participations::Line {
            participation: uuid::Uuid::nil(),
            name: "Gulf Logistics SA".into(),
            kind: "impairment".into(),
            date: "2026-12-31".into(),
            amount: d("-100000"),
            exempt: true,
            exempt_portion: None,
            reason: "art_23".into(),
            recaptured: None,
            election: false,
            unmatched: false,
        };
        // Of documents 1, 2, 3; `R` before the amount: the reversal of document 1.
        let marked = |entries: &[&str], rows: usize| {
            let entry = |(k, x): (usize, &&str)| match x.strip_prefix('R') {
                Some(x) => (Some(uuid::Uuid::from_u128(1)), d(x)),
                None => (Some(uuid::Uuid::from_u128(k as u128 + 1)), d(x)),
            };
            let entries: Vec<Entry> = entries.iter().enumerate().map(entry).collect();
            let mut lines = vec![line(); rows];
            mark_elected(&mut lines, vec![(entries.iter().map(|x| x.1).sum(), entries)]);
            lines.iter().map(|l| (l.election, l.unmatched)).collect::<Vec<_>>()
        };
        assert_eq!(marked(&["-100000", "40000"], 1), [(true, false)]);
        assert_eq!(marked(&["-100000", "R100000", "-100000"], 1), [(true, false)], "entered again");
        assert_eq!(marked(&["-60000", "-40000"], 1), [(true, false)], "all of the account");
        assert_eq!(marked(&["-100000", "R100000"], 1), [(false, true)]);
        assert_eq!(
            marked(&["-100000", "100000"], 1),
            [(true, false)],
            "a gain of the same amount on another investment"
        );
        assert_eq!(marked(&["-60000", "-60000", "40000"], 1), [(false, true)]);
        assert_eq!(marked(&["-50000"], 1), [(false, false)]);
        assert_eq!(marked(&["-100000", "40000"], 2), [(true, false), (false, false)], "each amount once");
    }
}
