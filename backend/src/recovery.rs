//! Input tax apportionment for a company that makes exempt supplies too ("partial exemption"); docs/TAX-FILING.md
//! "Partial exemption". Texts checked on 12 December 2026 against the consolidated versions the Ministry of Finance
//! and the FTA publish (the Arabic text prevails):
//!
//! - Federal Decree-Law No. 8 of 2017 (as amended up to Decree-Law No. 16 of 2025), Art. 54(1): input tax on goods
//!   and services used for taxable supplies (or for supplies outside the UAE that would be taxable here) is
//!   recoverable; Art. 58: the Executive Regulation sets how input tax used for both is apportioned.
//! - Executive Regulation, Cabinet Decision No. 52 of 2017, Art. 55 (replaced by Cabinet Decision No. 100 of 2024,
//!   amended by No. 149 of 2026):
//!   - (1)-(3) the tax year: quarterly periods ending 31 January, end of February or 31 March and quarterly after
//!     that end the tax year then; monthly periods make up the calendar year;
//!   - (6) input tax wholly used for taxable supplies is recovered in full, input tax wholly used for exempt supplies
//!     (and input tax blocked by Art. 53) not at all, residual input tax by the percentage of (7);
//!   - (7) in force: recoverable input tax ÷ all input tax of the period, rounded to the nearest whole number, times
//!     the residual input tax. From the first tax year commencing after 1 October 2027 (Cabinet Decision No. 149 of
//!     2026, footnote 39): taxable supplies ÷ all supplies, leaving out supplies of capital assets and reverse-charge
//!     receipts, rounded the same way;
//!   - (4)-(5) the tax year also ends on deregistration, on joining or leaving a tax group, or when the FTA says so
//!     (and Art. 58(13): on a transfer of the business): `Settings.year_ends`;
//!   - (8) every tax period; (9)-(10) the wash-up over the tax year just ended, in the first period of the next one;
//!   - (11)-(12) the actual-use adjustment: when the year's recovery at its actual use (measured with one of the
//!     special methods, VATGIT1 2.4) differs from the wash-up result by more than AED 250,000 (in proportion for a
//!     shorter year), the difference, in the same period: `Settings.actual_use`;
//!   - (13)-(18) an FTA-approved alternative method (13-14), or a specified percentage based on the preceding tax
//!     year (16), which is "without prejudice to Clauses 9, 10 and 11": its wash-up still uses the standard method.
//! - Executive Regulation Art. 57-58 (Art. 57(1) replaced by Cabinet Decision No. 149 of 2026, Art. 58 by No. 100 of
//!   2024), the capital assets scheme: a business asset costing AED 5,000,000 or more excluding tax, with a useful
//!   life of 10 years or more (buildings) or 5 (other assets), is adjusted over 10 or 5 tax years from its first use:
//!   each year from Year 2, (Q - X) × W / 10 or / 5, in the period of Art. 55(9); after a disposal the remaining
//!   years count as the disposal's use, in the disposal's period (58(12), (15)). `capital_adjustments`.
//! - FTA guide VATGIT1 "Input Tax Apportionment" (June 2023): the percentage is a / (a + b) × 100 with a = wholly
//!   recoverable and b = wholly non-recoverable input tax, blocked input tax left out; 61.50 rounds to 62; the
//!   wash-up goes in "the adjustments' column in its first VAT return of the following tax year". The FTA "VAT User
//!   Guide | Returns" (2021) lists "end of year adjustments to the recoverable Tax" for the expenses' adjustment
//!   column ("end of year adjustments to the recoverable Tax and/or adjustments under the Capital Assets Scheme") and
//!   under box 9 asks to "include any required adjustments to the Recoverable Tax under the Adjustment column".
use std::collections::{BTreeMap, BTreeSet};

use axum::extract::State;
use axum::{Json, Router, routing::get};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Date, Month};

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::StoredExpense;
use crate::filings::{self, Settings as Calendar};
use crate::invoices::Stored;
use crate::ledger::{PostLine, Posting, acct};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use uuid::Uuid;

/// The day after which a tax year starts on the supplies-based percentage (Cabinet Decision No. 149 of 2026).
fn supplies_basis_after() -> Date {
    Date::from_calendar_date(2027, Month::October, 1).expect("valid date")
}

/// The company's choices, sealed with its key (`companies.vat_recovery_enc`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// The company makes exempt supplies too: the purchase form asks what each purchase is used for.
    pub exempt_supplies: bool,
    pub ecommerce: Vec<Ecommerce>,
    /// The company's VAT group membership as year ends (`vat_group::Group::boundaries`): the day before it joined and
    /// its last day. Its tax years in between are the group's: the group's return washes their purchases up, not the
    /// company's own (Art. 12(1)(g), 55(4)(b)-(c); `group_year`).
    #[serde(skip)]
    pub membership: Vec<YearEnd>,
    /// Seen as the VAT group (the representative's settings over every member's documents, `filings::group_inputs`):
    /// its tax years are its own, and its last one ends with the group, whose final return washes it up (the group is
    /// deregistered: Art. 11(1)(d), 55(4)(a)).
    #[serde(skip)]
    pub as_group: bool,
    /// Tax years that ended before this day keep the calendar their returns were approved with
    /// (`ledger::Rules::credited`; `over_year_end`).
    #[serde(skip)]
    pub rules_from: Option<Date>,
    /// An FTA approval to recover residual input tax at another percentage: the latest.
    pub special: Option<Special>,
    /// The approvals before it, each with the days it held (`keep_approvals`): the returns of those days keep them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_special: Option<Vec<Special>>,
    /// Tax years that end early (Art. 55(4)-(5), 58(13)).
    pub year_ends: Vec<YearEnd>,
    /// The actual use measured for a tax year (Art. 55(11)).
    pub actual_use: Vec<ActualUse>,
}

/// Recorded questionnaire answers, one per calendar year (ER Art. 72).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Ecommerce {
    pub exceeded_on: String,
    pub taxable: Decimal,
    pub qualifying: bool,
}

impl Ecommerce {
    pub fn applies(&self, cal: &Calendar, date: Date) -> bool {
        let Some(d) = v::parse_date(&self.exceeded_on) else { return false };
        if !self.qualifying || self.taxable <= Decimal::from(100_000_000) || d.year() < 2022 {
            return false;
        }
        let (target, months) = if d.year() == 2022 { (2023 * 12 + 6, 18) } else { ((d.year() + 1) * 12, 24) };
        let mut start = filings::first_of(target);
        if cal.vat_first_end.is_some() {
            start = start.max(cal.vat_anchor)
        }
        let p = filings::vat_period(cal, start);
        if p.start < start {
            start = p.end.next_day().unwrap_or(start)
        }
        let end = filings::first_of(start.year() * 12 + start.month() as i32 - 1 + months);
        date >= start && date < end.replace_day(start.day()).unwrap_or(end)
    }
}

/// Why a tax year ends early: Art. 55(4)(a)-(c), 58(13) and 55(5).
const YEAR_END_REASONS: [&str; 5] =
    ["deregistration", "tax_group_joined", "tax_group_left", "business_transfer", "fta"];
/// The special methods that measure actual use (VATGIT1 chapter 3; the guide requires one of them).
const ACTUAL_USE_METHODS: [&str; 4] = ["outputs", "transaction_count", "floorspace", "sectoral"];
/// Art. 55(11).
const ACTUAL_USE_THRESHOLD: Decimal = Decimal::from_parts(250_000, 0, 0, false, 0);

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct YearEnd {
    /// The last day of the shortened tax year: the end of a VAT period.
    pub date: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ActualUse {
    /// The last day of the tax year measured.
    pub year_end: String,
    pub method: String,
    /// The share of residual input tax actual use recovers, a whole number; `None` with "outputs": taxable supplies
    /// over all supplies of the year, as the return reports them.
    pub percent: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Special {
    /// "specified": a fixed percentage based on the preceding tax year (Art. 55(16)), the yearly wash-up still runs;
    /// "alternative": the percentage another approved method gives (Art. 55(13)-(14)), used for the whole year.
    pub kind: String,
    /// The FTA notification approving it (Art. 55(18)).
    pub reference: String,
    /// The approved percentage, a whole number like every recovery percentage (Art. 55(7)(b)).
    pub percent: Decimal,
    /// The approval applies to VAT periods starting on or after `from` and, when set, on or before `until`.
    pub from: String,
    pub until: Option<String>,
}

const KINDS: [&str; 2] = ["specified", "alternative"];

impl Special {
    fn covers(&self, period_start: Date) -> bool {
        v::parse_date(&self.from).is_some_and(|f| f <= period_start)
            && self.until.as_deref().and_then(v::parse_date).is_none_or(|u| period_start <= u)
    }
}

impl Settings {
    fn normalize(&mut self) {
        if let Some(s) = &mut self.special {
            s.reference = s.reference.trim().to_string();
            s.until = s.until.take().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
            s.from = s.from.trim().to_string();
        }
    }

    fn validate(&self, cal: Option<&Calendar>) -> AppResult<()> {
        let mut e = Errors::default();
        if self.year_ends.len() > 50 || self.actual_use.len() > 50 {
            e.add(if self.year_ends.len() > 50 { "year_ends" } else { "actual_use" }, "too_many");
        }
        let mut years = BTreeSet::new();
        if self.ecommerce.len() > 50 {
            e.add("ecommerce", "too_many")
        }
        for x in &self.ecommerce {
            if v::parse_date(&x.exceeded_on).is_none_or(|d| d.year() < 2022 || !years.insert(d.year())) {
                e.add("ecommerce.exceeded_on", "invalid_date")
            }
            e.decimal("ecommerce.taxable", x.taxable, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
            if x.qualifying && x.taxable <= Decimal::from(100_000_000) {
                e.add("ecommerce.taxable", "out_of_range")
            }
        }
        let mut seen = BTreeSet::new();
        for (i, y) in self.year_ends.iter().enumerate() {
            match v::parse_date(&y.date) {
                None => e.add(format!("year_ends.{i}.date"), "invalid_date"),
                // A tax year is made of whole VAT periods.
                Some(d) if cal.is_some_and(|c| filings::vat_period(c, d).end != d) => {
                    e.add(format!("year_ends.{i}.date"), "not_period_end")
                }
                Some(d) if !seen.insert(d) => e.add(format!("year_ends.{i}.date"), "duplicate"),
                _ => {}
            }
            if !YEAR_END_REASONS.contains(&y.reason.as_str()) {
                e.add(format!("year_ends.{i}.reason"), "invalid");
            }
        }
        let mut seen = BTreeSet::new();
        for (i, a) in self.actual_use.iter().enumerate() {
            match v::parse_date(&a.year_end) {
                None => e.add(format!("actual_use.{i}.year_end"), "invalid_date"),
                Some(d) if cal.is_some_and(|c| tax_year(self, c, d).1 != d) => {
                    e.add(format!("actual_use.{i}.year_end"), "not_year_end")
                }
                Some(d) if !seen.insert(d) => e.add(format!("actual_use.{i}.year_end"), "duplicate"),
                _ => {}
            }
            if !ACTUAL_USE_METHODS.contains(&a.method.as_str()) {
                e.add(format!("actual_use.{i}.method"), "invalid");
            }
            match a.percent {
                Some(p) => e.decimal(&format!("actual_use.{i}.percent"), p, Decimal::ZERO, Decimal::ONE_HUNDRED, 0),
                None if a.method != "outputs" => e.add(format!("actual_use.{i}.percent"), "required"),
                None => {}
            }
        }
        let earlier = self.earlier_special.iter().flatten();
        if earlier.clone().count() > 50 {
            e.add("earlier_special", "too_many");
        }
        // Each with the day it ends, before the next one starts.
        let mut next = self.special.as_ref().and_then(|s| v::parse_date(&s.from));
        let rows = earlier.enumerate().map(|(i, s)| (format!("earlier_special.{i}"), s));
        for (at, s) in self.special.iter().map(|s| ("special".to_string(), s)).chain(rows) {
            let field = |name: &str| format!("{at}.{name}");
            if !KINDS.contains(&s.kind.as_str()) {
                e.add(field("kind"), "invalid");
            }
            e.text(&field("reference"), &s.reference, 1, 100);
            e.decimal(&field("percent"), s.percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 0);
            let from = v::parse_date(&s.from);
            match from {
                None => e.add(field("from"), if s.from.is_empty() { "required" } else { "invalid_date" }),
                Some(d) if d.day() != 1 => e.add(field("from"), "invalid"), // VAT periods start on the 1st
                _ => {}
            }
            match (s.until.as_deref().map(v::parse_date), from) {
                (Some(None), _) => e.add(field("until"), "invalid_date"),
                (Some(Some(u)), Some(f)) if u < f => e.add(field("until"), "out_of_range"),
                (None, _) if at != "special" => e.add(field("until"), "required"),
                (Some(Some(u)), _) if at != "special" && next.is_some_and(|n| n <= u) => {
                    e.add(field("until"), "out_of_range")
                }
                _ => {}
            }
            next = from.or(next);
        }
        e.finish()
    }

    /// The special method that applies to the VAT period starting on `start`, if any.
    fn special_for(&self, start: Date) -> Option<&Special> {
        self.special.iter().chain(self.earlier_special.iter().flatten()).find(|s| s.covers(start))
    }

    /// Keeps the approval `before` had for the days until the new one starts, the latest first: a renewal for later periods
    /// leaves the returns of the old one alone. One that starts on or before it replaces it. The earlier ones stay as they
    /// were unless sent.
    fn keep_approvals(&mut self, before: &Settings) {
        let mut kept = self.earlier_special.take().or_else(|| before.earlier_special.clone()).unwrap_or_default();
        if let Some(from) = self.special.as_ref().and_then(|s| v::parse_date(&s.from))
            && let Some(last) = from.previous_day()
        {
            kept.extend(before.special.clone().filter(|old| !kept.iter().any(|k| k.from == old.from)));
            kept.retain(|k| v::parse_date(&k.from).is_none_or(|d| d < from));
            for k in &mut kept {
                if k.until.as_deref().and_then(v::parse_date).is_none_or(|u| u > last) {
                    k.until = Some(last.to_string());
                }
            }
        }
        kept.sort_by(|a, b| b.from.cmp(&a.from));
        self.earlier_special = Some(kept).filter(|k| !k.is_empty());
    }

    /// The tax year ending on `d` ends with deregistration: there is no next one. A VAT group's ends with the group.
    // shortcut: a share of a group's last wash-up still deferred until verified on its last day has no later group
    // return to report its release (the members' own returns leave the group's years out); recovered by a voluntary
    // disclosure by hand (docs/TAX-FILING.md), until a group that ended needs more.
    fn deregistered_on(&self, d: Date) -> bool {
        self.year_ends.iter().any(|y| y.reason == "deregistration" && v::parse_date(&y.date) == Some(d))
            || (self.as_group && self.membership_cut(d, "tax_group_left"))
    }

    /// `membership` cuts a tax year on `d` for `reason`.
    fn membership_cut(&self, d: Date, reason: &str) -> bool {
        self.membership.iter().any(|y| y.reason == reason && v::parse_date(&y.date) == Some(d))
    }

    /// Tax year `y` was the company's VAT group's (its days in the group, `membership`): the group's returns report its
    /// wash-up and the shares of it released later, not the company's own. Never seen as the group (`as_group`).
    fn group_year(&self, y: (Date, Date)) -> bool {
        !self.as_group && self.in_group_on(y.0)
    }

    /// `d` is one of its days in a VAT group: the last `membership` year end before it is the day before it joined.
    fn in_group_on(&self, d: Date) -> bool {
        let cuts = self.membership.iter().filter_map(|y| Some((v::parse_date(&y.date)?, y.reason.as_str())));
        cuts.filter(|(cut, _)| *cut < d).max().is_some_and(|(_, reason)| reason == "tax_group_joined")
    }

    /// The first day whose figures or entries differ between `self` and `other`, with the field that moves it.
    fn first_change(&self, other: &Settings, cal: Option<&Calendar>) -> Option<(Date, &'static str)> {
        let mut out: Vec<(Date, &'static str)> =
            self.special_change(other).map(|d| (d, "special.from")).into_iter().collect();
        let Some(cal) = cal else { return out.into_iter().min() };
        let both = [(self, other), (other, self)];
        // A year end moves the tax years after it; one changed by deregistration reports in its own, final, period.
        for (s, o) in both {
            for d in s.year_ends.iter().filter(|y| !o.year_ends.contains(y)).filter_map(|y| v::parse_date(&y.date)) {
                out.push((filings::vat_period(cal, reported_on(s, cal, d)).start, "year_ends"));
            }
        }
        for (s, o) in both {
            for d in
                s.actual_use.iter().filter(|a| !o.actual_use.contains(a)).filter_map(|a| v::parse_date(&a.year_end))
            {
                out.push((filings::vat_period(cal, reported_on(s, cal, d)).start, "actual_use"));
            }
        }
        out.into_iter().min()
    }

    /// The first VAT period start whose figures differ between the approvals of two settings.
    fn special_change(&self, other: &Settings) -> Option<Date> {
        let key = |s: &Settings, d: Date| s.special_for(d).map(|x| (x.kind.clone(), x.percent));
        let approvals =
            [self, other].into_iter().flat_map(|s| s.special.iter().chain(s.earlier_special.iter().flatten()));
        // An approval starts to count, and stops, on these days only.
        let days = approvals.flat_map(|x| {
            [v::parse_date(&x.from), x.until.as_deref().and_then(v::parse_date).and_then(Date::next_day)]
        });
        days.flatten().filter(|d| key(self, *d) != key(other, *d)).min()
    }
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let (data, rules_from): (Option<Vec<u8>>, Option<Date>) =
        sqlx::query_as("SELECT vat_recovery_enc, ledger_rules2_from FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    let mut s = match data {
        Some(d) => open_doc(&ctx.dek, "vat_recovery", ctx.id, &d)?,
        None => Settings::default(),
    };
    s.membership = crate::vat_group::Membership::load(st, ctx).await?.year_ends();
    s.rules_from = rules_from;
    Ok(s)
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "companies.vat_group_enc",
        aad: "vat_group",
        select: "SELECT id, vat_group_enc AS data FROM companies WHERE id = $1 AND vat_group_enc IS NOT NULL",
        update: "UPDATE companies SET vat_group_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.vat_group_shares_enc",
        aad: "vat_group_shares",
        select: "SELECT id, vat_group_shares_enc AS data FROM companies WHERE id = $1 AND vat_group_shares_enc IS NOT NULL",
        update: "UPDATE companies SET vat_group_shares_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.vat_recovery_enc",
        aad: "vat_recovery",
        select: "SELECT id, vat_recovery_enc AS data FROM companies WHERE id = $1 AND vat_recovery_enc IS NOT NULL",
        update: "UPDATE companies SET vat_recovery_enc = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    // Under tax-settings: the Tax area, and PUT needs an API token's full scope like the calendar.
    Router::new().route("/api/companies/{cid}/tax-settings/recovery", get(get_settings).put(put_settings))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    Ok(Json(load(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    s.normalize();
    let cal = filings::settings(&st.db, ctx.id).await?;
    if cal.is_none() && !(s.year_ends.is_empty() && s.actual_use.is_empty()) {
        return Err(AppError::conflict("not_configured", "Set up the tax calendar first"));
    }
    let before = load(&st, &ctx).await?;
    s.keep_approvals(&before);
    s.membership = before.membership.clone();
    s.rules_from = before.rules_from;
    s.validate(cal.as_ref())?;
    // Filed periods and closed books keep the figures they were filed with.
    if let (Some((changed, field)), Some(locked)) =
        (s.first_change(&before, cal.as_ref()), filings::locked_until(&st.db, ctx.id).await?)
    {
        if changed <= locked {
            return Err(AppError::field(field, "period_locked"));
        }
    }
    let mut tx = ctx.begin(&st.db).await?;
    let (old, new) = (json!({ "recovery": before }), json!({ "recovery": s }));
    crate::revisions::record(&mut tx, &ctx, "tax_settings", ctx.id, Some(&old), &new).await?;
    sqlx::query("UPDATE companies SET vat_recovery_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "vat_recovery", ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    let special = s.special.as_ref().map(|x| x.kind.as_str());
    let details = json!({ "exempt_supplies": s.exempt_supplies, "special": special, "year_ends": s.year_ends.len(),
                          "actual_use": s.actual_use.len() });
    ctx.audit_tx(&mut tx, "tax.recovery_updated", details).await?;
    tx.commit().await?;
    Ok(Json(s))
}

// ---------------------------------------------------------------------------
// The calculation (pure)
// ---------------------------------------------------------------------------

/// Rounds a recovery percentage to the nearest whole number, halves up (Art. 55(7)(b); VATGIT1: 61.50 → 62).
/// `None` when there is nothing to divide by.
pub fn whole_percent(part: Decimal, whole: Decimal) -> Option<Decimal> {
    if whole <= Decimal::ZERO {
        return None;
    }
    let p = (part * Decimal::ONE_HUNDRED / whole).round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    Some(p.clamp(Decimal::ZERO, Decimal::ONE_HUNDRED))
}

/// The percentage of the tax year holding `d` divides supplies, not input tax (`period`).
pub(crate) fn on_supplies_basis(s: &Settings, cal: &Calendar, d: Date) -> bool {
    tax_year(s, cal, d).0 > supplies_basis_after()
}

/// The odd first one of the monthly periods in force on `d` (15 November to 31 January) when it runs over 31 December. A
/// tax year is made of whole periods (Art. 55(3), (10)): this one belongs to the year it ends in, which it starts.
fn over_year_end(s: &Settings, cal: &Calendar, d: Date) -> Option<(Date, Date)> {
    let (start, months, first_end) = cal.vat_grid(d);
    let next = cal.vat_changes.iter().find(|c| start < c.start).and_then(|c| c.start.previous_day());
    let end = [next, cal.vat_final].into_iter().flatten().filter(|x| start <= *x).fold(first_end?, Date::min);
    let ended = filings::last_of(start.year() * 12 + 11);
    (months == 1 && ended < end && s.rules_from.is_none_or(|from| from <= ended)).then_some((start, end))
}

/// The year of Art. 55(1)-(3) holding `d` under the VAT calendar in force on it.
fn year_days(s: &Settings, cal: &Calendar, d: Date) -> (Date, Date) {
    let (anchor, months, first_end) = cal.vat_grid(d);
    let end_month = match months {
        1 => 12,
        12 => first_end.map_or_else(|| (anchor.month() as i32 + 10) % 12 + 1, |e| e.month() as i32),
        _ => first_end.map_or_else(|| (anchor.month() as i32 + 1) % 3 + 1, |e| (e.month() as i32 - 1) % 3 + 1),
    };
    let year = |d: Date| {
        let index = filings::month_index(d);
        let end = index + (end_month - 1 - index).rem_euclid(12);
        (filings::first_of(end - 11), filings::last_of(end))
    };
    match over_year_end(s, cal, d) {
        Some((odd, _)) if d < odd => (year(d).0, year(d).1.min(odd.previous_day().unwrap_or(d))),
        Some((odd, end)) if year(d.max(end)) == year(end) => (odd, year(end).1),
        _ => year(d),
    }
}

/// `year_days` across the changes of the VAT calendar (`filings::VatChange`). No text says where the year under way
/// ends when the FTA changes the periods (Art. 55(5): the FTA specifies it): it runs on to the first year end of the new
/// periods (Art. 55(1), (3): the periods "making up" the year), or ends with the old periods when that would be more than
/// 12 months. A year end the FTA names is entered by hand (`year_ends`).
fn calendar_year(s: &Settings, cal: &Calendar, d: Date) -> (Date, Date) {
    let (mut start, mut end) = year_days(s, cal, d);
    if let Some(c) = cal.vat_changes.iter().rfind(|c| start < c.start && c.start <= d)
        && let Some(before) = c.start.previous_day()
    {
        let y = calendar_year(s, cal, before);
        if d <= y.1 {
            return y;
        }
        start = y.1.next_day().unwrap_or(d);
    }
    for c in cal.vat_changes.iter().filter(|c| d < c.start) {
        if end < c.start {
            break;
        }
        let next = year_days(s, cal, c.start).1;
        let within = filings::month_index(next) <= filings::month_index(start) + 11;
        end = if within { next } else { c.start.previous_day().unwrap_or(end) };
    }
    (start, end)
}

/// The VAT tax year holding `d` (Art. 55(1)-(3)): for monthly periods the calendar year, ending with the last one that
/// ends by 31 December (`over_year_end`); for quarterly ones the year ending with the quarter that ends in January,
/// February or March. A year end of Art. 55(4)-(5) or 58(13) cuts it: the year ends that day and the next one starts the
/// day after.
pub fn tax_year(s: &Settings, cal: &Calendar, d: Date) -> (Date, Date) {
    let (mut start, mut end) = calendar_year(s, cal, d);
    if cal.vat_first_end.is_some() && d >= cal.vat_anchor {
        start = start.max(cal.vat_anchor)
    }
    for cut in s.year_ends.iter().chain(&s.membership).filter_map(|y| v::parse_date(&y.date)).chain(cal.vat_final) {
        if start <= cut && cut < d {
            start = cut.next_day().unwrap_or(cut);
        } else if d <= cut && cut < end {
            end = cut;
        }
    }
    (start, end)
}

/// The days of the VAT period holding `d` on its side of the company's VAT group membership (`membership`): a period it
/// joined or left within (a day the FTA set, Executive Regulation Art. 11(2)(b)) is reported in two returns, the group's
/// and its own, each part apportioned at its own figures.
pub(crate) fn period_part(s: &Settings, cal: &Calendar, d: Date) -> filings::Period {
    let mut p = filings::vat_period(cal, d);
    for cut in s.membership.iter().filter_map(|y| v::parse_date(&y.date)) {
        if p.start <= cut && cut < d {
            p.start = cut.next_day().unwrap_or(cut);
        } else if d <= cut && cut < p.end {
            p.end = cut;
        }
    }
    p
}

/// The day the adjustments of the tax year ending `year_end` are reported and booked on: the first day of the next tax
/// year, whose first VAT period carries them (Art. 55(9), 58(16)); after deregistration there is no next year, so the
/// year's last day, in the final return.
fn reported_on(s: &Settings, cal: &Calendar, year_end: Date) -> Date {
    if cal.vat_final == Some(year_end) || s.deregistered_on(year_end) {
        year_end
    } else {
        year_end.next_day().unwrap_or(year_end)
    }
}

/// Art. 55(12): count whole months and the fraction of each partial calendar month.
fn threshold(start: Date, end: Date) -> Decimal {
    let count = (end.year() - start.year()) * 12 + end.month() as i32 - start.month() as i32 + 1;
    let missed = Decimal::from(start.day() - 1) / Decimal::from(start.month().length(start.year()));
    let left =
        Decimal::from(end.month().length(end.year()) - end.day()) / Decimal::from(end.month().length(end.year()));
    round2(ACTUAL_USE_THRESHOLD * (Decimal::from(count) - missed - left).min(Decimal::from(12)) / Decimal::from(12))
}

/// Input tax of a range, by what it is used for.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct InputTax {
    /// Used only for taxable supplies, recovered in full ("a" of VATGIT1).
    pub taxable: Decimal,
    /// Used only for exempt supplies, not recovered ("b"). Blocked input tax (Art. 53) is in neither.
    pub exempt: Decimal,
    /// Residual input tax and the net values behind it, all of it and the part reported in box 10 (reverse charge
    /// and imported goods; the rest is in box 9).
    pub residual: Decimal,
    pub residual_box10: Decimal,
    #[serde(skip)]
    pub net: Decimal,
    #[serde(skip)]
    pub net_box10: Decimal,
}

impl std::ops::AddAssign for InputTax {
    fn add_assign(&mut self, o: Self) {
        self.taxable += o.taxable;
        self.exempt += o.exempt;
        self.residual += o.residual;
        self.residual_box10 += o.residual_box10;
        self.net += o.net;
        self.net_box10 += o.net_box10;
    }
}

/// Supplies of a range for the supplies-based percentage (tax years commencing after 1 October 2027).
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Supplies {
    /// Standard-rated (profit margin scheme ones too), zero-rated and domestic reverse-charge supplies, less capital
    /// assets sold.
    pub taxable: Decimal,
    /// The taxable ones and exempt supplies.
    pub total: Decimal,
    /// Proceeds of capital assets sold (fixed asset register), left out of both.
    pub capital_assets: Decimal,
}

impl std::ops::AddAssign for Supplies {
    fn add_assign(&mut self, o: Self) {
        self.taxable += o.taxable;
        self.total += o.total;
        self.capital_assets += o.capital_assets;
    }
}

/// The documents a calculation reads: issued invoices and booked expenses (documents brought over from another app are
/// skipped, as in the return), capital assets sold as `(date, proceeds)`, and the assets under the capital assets
/// scheme. A return passes the expenses of the tax years it computes only (`filings::vat_inputs`).
pub struct Docs<'a> {
    /// Allocations of original returns, including frozen percentages and pooled purchases.
    pub(crate) assigned: Option<&'a Residual>,
    pub invoices: Vec<&'a Stored>,
    pub expenses: &'a [StoredExpense],
    pub disposals: &'a [(Date, Decimal)],
    pub capital: &'a [CapitalAsset],
    /// Income booked straight from bank lines (`bank::income`).
    pub income: &'a [crate::bank::Income],
}

/// A fixed asset under the capital assets scheme (Art. 57-58), as the register stores it (`ledger::AssetData`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CapitalScheme {
    /// A building or part of one: adjusted over 10 tax years, other assets over 5 (Art. 58(1)).
    pub building: bool,
    /// Year 1 follows first use for internally developed or pre-registration assets (Art. 58(14),(17)).
    /// An absent marker on a stored scheme preserves its first-use calendar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_use_year: Option<bool>,
    /// A purchase scheme dates acquisition from supply. Unmarked schemes retain the posting date.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) supply_acquisition: bool,
    /// Day monitoring begins (Art. 58(1)).
    /// Default: the acquisition date.
    pub first_use: Option<String>,
    /// W, the input tax on the asset (Art. 58(4)). Default: the capitalised purchase's, blocked tax left out.
    pub input_tax: Option<Decimal>,
    /// X, the percentage recovered in Year 1 after its wash-up (Art. 58(5)), recorded in the register. Default for a
    /// purchase used only for taxable (100) or exempt (0) supplies; one used for both records Year 1's percentage, so
    /// no return has to read Year 1's purchases again.
    pub initial_percent: Option<Decimal>,
    /// What the asset is used for from a year of the scheme on (2 to 10); other years keep the year before's use.
    pub uses: Vec<CapitalUse>,
    /// Required once it is disposed of: "taxable", "exempt" or "non_business", what the years left count as
    /// (Art. 58(12)); not when it went with a transfer of the business (`transferred`).
    pub disposal: Option<String>,
    /// The day the asset went with a transfer of the business or part of it (Decree-Law Art. 7(2)): the tax year ends
    /// that day and the next starts with the new owner (Art. 58(13)). The interval ending with it is still this
    /// company's, in that day's return (58(15)); the new owner adjusts the rest, so nothing is deemed. Joining a tax
    /// group passes every asset so, from the `tax_group_joined` year end, until a `tax_group_left` one.
    pub transferred: Option<String>,
    /// Received with a business: the interval (2 to 10) that the tax year holding `first_use` is for this owner; W
    /// and X are the previous owner's (Art. 58(4)-(5), (13)), never this purchase's.
    pub continues: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CapitalUse {
    pub year: u32,
    /// `expenses::ATTRIBUTIONS`.
    pub attribution: String,
}

const DISPOSALS: [&str; 3] = ["taxable", "exempt", "non_business"];

impl CapitalScheme {
    pub fn intervals(&self) -> u32 {
        if self.building { 10 } else { 5 }
    }

    /// Field errors under `capital_scheme.*`; W and X are required without a purchase to take them from (`purchase`:
    /// its use), X also for a purchase used for both.
    pub fn validate(&self, e: &mut Errors, acquired: Option<Date>, purchase: Option<&str>, disposed: Option<&str>) {
        let disposed_on = disposed.and_then(v::parse_date);
        match (self.transferred.as_deref().map(v::parse_date), acquired) {
            (Some(None), _) => e.add("capital_scheme.transferred", "invalid_date"),
            // Transferred after a sale: nothing was left to transfer.
            (Some(Some(t)), Some(a)) if t < a || disposed_on.is_some_and(|d| t > d) => {
                e.add("capital_scheme.transferred", "out_of_range")
            }
            _ => {}
        }
        if self.continues.is_some_and(|k| !(2..=self.intervals()).contains(&k)) {
            e.add("capital_scheme.continues", "out_of_range");
        }
        // A transfer of a business is not a supply: a received asset takes W and X from the previous owner.
        let purchase = purchase.filter(|_| self.continues.is_none());
        if let Some(f) = &self.first_use {
            match (v::parse_date(f), acquired) {
                (None, _) => e.add("capital_scheme.first_use", "invalid_date"),
                (Some(f), Some(a)) if f < a => e.add("capital_scheme.first_use", "out_of_range"),
                // First used after it was disposed of: every year of the scheme would count as after the disposal.
                (Some(f), _) if disposed.and_then(v::parse_date).is_some_and(|d| f > d) => {
                    e.add("capital_scheme.first_use", "out_of_range")
                }
                _ => {}
            }
        }
        let max = Decimal::from(1_000_000_000_000_i64);
        match self.input_tax {
            Some(w) => e.decimal("capital_scheme.input_tax", w, Decimal::ZERO, max, 2),
            None if purchase.is_none() => e.add("capital_scheme.input_tax", "required"),
            None => {}
        }
        match self.initial_percent {
            Some(x) => e.decimal("capital_scheme.initial_percent", x, Decimal::ZERO, Decimal::ONE_HUNDRED, 0),
            None if !matches!(purchase, Some("taxable" | "exempt" | "mixed")) => {
                e.add("capital_scheme.initial_percent", "required")
            }
            None => {}
        }
        let mut years = BTreeSet::new();
        for (i, u) in self.uses.iter().enumerate() {
            if !(2..=self.intervals()).contains(&u.year) || !years.insert(u.year) {
                e.add(format!("capital_scheme.uses.{i}.year"), "out_of_range");
            }
            if !crate::expenses::ATTRIBUTIONS.contains(&u.attribution.as_str()) {
                e.add(format!("capital_scheme.uses.{i}.attribution"), "invalid");
            }
        }
        match self.disposal.as_deref() {
            None if disposed.is_some() && self.transferred.is_none() => e.add("capital_scheme.disposal", "required"),
            Some(d) if !DISPOSALS.contains(&d) => e.add("capital_scheme.disposal", "invalid"),
            _ => {}
        }
    }
}

/// An asset under the scheme with what the calculation needs (`ledger::capital`).
#[derive(Clone, Debug)]
pub struct CapitalAsset {
    pub id: Uuid,
    pub name: String,
    pub scheme: CapitalScheme,
    pub acquired: Date,
    pub first_use: Date,
    /// W for an asset added by hand or transferred from another owner.
    pub input_tax: Decimal,
    /// The register also needs purchases outside the current return's reporting window.
    pub(crate) purchase: Option<Box<crate::expenses::ExpenseData>>,
    /// The capitalised purchase's use (`ATTRIBUTIONS`), for an asset from one.
    pub attribution: Option<String>,
    pub disposed: Option<Date>,
    /// Sold on an invoice that a credit note took back in full: `(sold, back, treatment)`. The years its sale settled
    /// stay in the sale's return; their reversal is reported on the day it came back, and from then the years are
    /// adjusted as they end, as if it had stayed (Art. 58(12), (15); Decree-Law Art. 61-62).
    pub returned: Option<(Date, Date, String)>,
    /// In a VAT group's return (`filings::group_inputs`): its owner's joining and leaving (`vat_group::Group::boundaries`).
    /// The group holds it between them (Art. 58(13)): its tax years end on those days, and the group adjusts those in
    /// between and passes it back on leaving, in that day's return; the owner's own returns the rest (`membership`).
    pub in_group: Option<Vec<YearEnd>>,
}

fn in_range(d: Option<Date>, start: Date, end: Date) -> bool {
    d.is_some_and(|d| start <= d && d <= end)
}

impl Docs<'_> {
    fn expenses(&self, start: Date, end: Date) -> impl Iterator<Item = &StoredExpense> {
        self.expenses.iter().filter(move |e| e.imported.is_none() && in_range(e.data.tax_point(), start, end))
    }

    pub fn input_tax(&self, start: Date, end: Date) -> InputTax {
        Self::attributed(self.expenses(start, end).flat_map(|e| e.data.parts()))
    }

    fn attributed(parts: impl IntoIterator<Item = crate::expenses::ExpenseData>) -> InputTax {
        let mut out = InputTax::default();
        // Line by line: each line of a bill has its own attribution.
        for d in parts {
            let (d, t) = (&d, d.totals());
            match d.attribution.as_str() {
                "exempt" => out.exempt += d.claimable_vat_aed(),
                // Only residual input tax is apportioned (Art. 55(6)(c)): a purchase without any (zero-rated, out of
                // scope, margin goods) keeps its value out of box 9, as under "taxable".
                "residual" if !t.residual_vat_aed.is_zero() => {
                    let net = d.vat_base_aed();
                    out.residual += t.residual_vat_aed;
                    out.net += net;
                    if d.self_assessed() {
                        out.residual_box10 += t.residual_vat_aed;
                        out.net_box10 += net;
                    }
                }
                _ => out.taxable += t.recoverable_vat_aed,
            }
        }
        out
    }

    /// `rules_from`: `Settings::rules_from`; what ended before it keeps the net of its foreign supplies before document
    /// discounts and charges.
    pub fn supplies(&self, start: Date, end: Date, rules_from: Option<Date>) -> Supplies {
        let mut out = Supplies::default();
        // Art. 55(7) as amended: the supplies of the return (an agent's sales are its principal's, Decree-Law
        // Art. 9(1)), valued as in its boxes.
        for s in self.invoices.iter().filter(|s| s.issued() && filings::in_returns(s)) {
            if !in_range(filings::tax_date(s), start, end) {
                continue;
            }
            let (fx, sign) = (s.doc.fx(), if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE });
            let t = s.doc.totals();
            // Out-of-scope lines are no supplies of the return, except one made outside the UAE that would be taxable
            // had it been made here (Decree-Law Art. 54(1)(b)), which counts as taxable.
            let counted = |l: &crate::invoices::Line| l.tax_category != "O" || l.would_be_taxable;
            let values = match rules_from.is_none_or(|from| from <= end) {
                true => s.doc.line_values_by_category(&t),
                false => t.lines.iter().map(|x| x.net_aed).collect(),
            };
            for (_, value) in s.doc.input.lines.iter().zip(values).filter(|(l, _)| l.tax_category == "O" && counted(l))
            {
                let amount = sign * value;
                (out.taxable, out.total) = (out.taxable + amount, out.total + amount);
            }
            // A line selling a fixed asset is a supply of a capital asset: left out of both (Art. 55(7)(b)).
            for (l, value) in s
                .doc
                .input
                .lines
                .iter()
                .zip(s.doc.line_values_aed(&t))
                .filter(|(l, _)| l.asset_id.is_some() && counted(l))
            {
                let amount = sign * value;
                (out.capital_assets, out.total) = (out.capital_assets + amount, out.total - amount);
                if l.tax_category != "E" {
                    out.taxable -= amount;
                }
            }
            for b in t.breakdown {
                let amount = sign * round2(b.taxable * fx);
                // A margin-scheme sale is a taxable supply (Decree-Law Art. 43): its box 1 value, the price less the
                // VAT on the margin (VATGPM1 section 6.2).
                let amount = if b.category == crate::calc::MARGIN { amount - sign * t.margin_vat_aed } else { amount };
                match b.category.as_str() {
                    "S" | "Z" | "AE" | crate::calc::MARGIN => {
                        (out.taxable, out.total) = (out.taxable + amount, out.total + amount)
                    }
                    "E" => out.total += amount,
                    _ => {}
                }
            }
        }
        // Income from bank lines as its boxes show it: zero-rated is taxable, exempt is not (box 4 or 5).
        for i in self.income.iter().filter(|i| start <= i.date && i.date <= end) {
            match i.treatment.as_str() {
                "zero" => (out.taxable, out.total) = (out.taxable + i.aed, out.total + i.aed),
                "exempt" => out.total += i.aed,
                _ => {}
            }
        }
        // Register-only disposals never entered these sales. Show their excluded value once, including
        // transfers of a business (Decree-Law Art. 7(2)), without deducting it from unrelated supplies.
        out.capital_assets +=
            self.disposals.iter().filter(|(d, _)| start <= *d && *d <= end).map(|x| x.1).sum::<Decimal>();
        out
    }
}

/// The standard-method percentage (Art. 55(7)); `None` when it cannot be computed.
fn standard_percent(supplies_basis: bool, it: &InputTax, sup: &Supplies) -> Option<Decimal> {
    if supplies_basis {
        whole_percent(sup.taxable, sup.total)
    } else {
        whole_percent(it.taxable, it.taxable + it.exempt)
    }
}

/// The residual input tax of one VAT period and the part of it recovered.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Apportionment {
    pub start: String,
    pub end: String,
    /// "standard", "specified" or "alternative".
    pub method: String,
    /// The FTA notification of a special method.
    pub reference: Option<String>,
    /// What the standard percentage divides: "input_tax" (in force) or "supplies" (tax years commencing after
    /// 1 October 2027).
    pub basis: &'static str,
    pub input_tax: InputTax,
    /// Only on the supplies basis.
    pub supplies: Option<Supplies>,
    /// The percentage applied. When it cannot be computed (no directly attributable input tax, no supplies),
    /// nothing is recovered in the period and `computed` is false; the yearly wash-up catches up.
    pub percent: Decimal,
    pub computed: bool,
    /// Recovered residual input tax, all of it and the part in box 10.
    pub recoverable: Decimal,
    pub recoverable_box10: Decimal,
}

impl Apportionment {
    pub fn not_recoverable(&self) -> Decimal {
        self.input_tax.residual - self.recoverable
    }

    /// Box amounts of the recovered residual tax: `(box 9 net, box 9 VAT, box 10 net, box 10 VAT)`. A box that recovers
    /// any of it reports the full net value behind it (FTA VAT Returns User Guide, boxes 9 and 10).
    pub fn boxes(&self) -> (Decimal, Decimal, Decimal, Decimal) {
        let it = &self.input_tax;
        let vat9 = self.recoverable - self.recoverable_box10;
        let net = |x: Decimal, vat: Decimal| if vat.is_zero() { round2(Decimal::ZERO) } else { x };
        (net(it.net - it.net_box10, vat9), vat9, net(it.net_box10, self.recoverable_box10), self.recoverable_box10)
    }
}

/// The apportionment of the VAT period `[start, end]` (Art. 55(6)-(8)).
pub fn period(s: &Settings, cal: &Calendar, docs: &Docs, start: Date, end: Date) -> Apportionment {
    let supplies_basis = on_supplies_basis(s, cal, start);
    let it = docs.input_tax(start, end);
    let sup = supplies_basis.then(|| docs.supplies(start, end, s.rules_from));
    let (method, reference, percent) = match s.special_for(start) {
        Some(x) => (x.kind.clone(), Some(x.reference.clone()), Some(x.percent)),
        None => ("standard".to_string(), None, standard_percent(supplies_basis, &it, &sup.unwrap_or_default())),
    };
    let p = percent.unwrap_or_default();
    let share = |x: Decimal| round2(x * p / Decimal::ONE_HUNDRED);
    Apportionment {
        start: start.to_string(),
        end: end.to_string(),
        method,
        reference,
        basis: if supplies_basis { "supplies" } else { "input_tax" },
        input_tax: it,
        supplies: sup,
        percent: p,
        computed: percent.is_some(),
        recoverable: share(it.residual),
        recoverable_box10: share(it.residual_box10),
    }
}

/// Residual VAT each purchase's own VAT period recovered in boxes 9 and 10, before any later changes
/// (`residual_bills`), and the bills whose later changes leave it out (`filings::residual_bills`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Residual {
    pub recovered: BTreeMap<Uuid, (Decimal, Decimal)>,
    pub legacy: BTreeSet<Uuid>,
    /// Purchases whose `recovered` is a VAT group's return's (`filings::group_inputs`, kept with each member by
    /// `vat_group::keep_shares`): the books move the rest of their period's residual input tax to 7260 at it.
    pub pooled: BTreeSet<Uuid>,
    /// A VAT group's yearly adjustments by the purchase or asset each is for (`group_adjustments`): a member's books
    /// post those of its own purchases and assets instead of its own wash-up reported on the same day and its own
    /// capital assets scheme entries reported in the group's periods `windows`.
    pub adjustments: Vec<GroupAdjustment>,
    pub windows: Vec<(Date, Date)>,
    /// A VAT group's return: every member's purchases by supplier, which its members' checks count
    /// (`verification::Assessor::load_in`).
    pub group_supplies: Vec<crate::verification::GroupSupply>,
}

/// One purchase's share of a VAT group's wash-up and actual-use adjustments of a tax year, or one capital asset's
/// scheme adjustment by the group (`capital`), reported `on`: positive is more input tax.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct GroupAdjustment {
    pub id: Uuid,
    pub on: Date,
    pub capital: bool,
    pub memo: String,
    pub amount: Decimal,
}

impl Residual {
    /// What the later input VAT changes of purchase `id` start from (`StoredExpense::input_vat_changes_with`).
    pub(crate) fn of(&self, id: Uuid) -> (Decimal, Decimal) {
        if self.legacy.contains(&id) {
            Default::default()
        } else {
            self.recovered.get(&id).copied().unwrap_or_default()
        }
    }

    /// What `purchases` (one VAT period's) did not recover of their residual input tax; `None` when one of them has no
    /// allocation here.
    fn not_recovered<'a>(&self, purchases: impl Iterator<Item = &'a StoredExpense>) -> Option<Decimal> {
        let mut lost = Decimal::ZERO;
        for e in purchases.filter(|e| !e.data.totals().residual_vat_aed.is_zero()) {
            let (box9, box10) = self.recovered.get(&e.id)?;
            lost += e.data.totals().residual_vat_aed - box9 - box10;
        }
        Some(lost)
    }
}

/// Allocate each period's actual recovery (Art. 55(7)) over its purchases in a stable order. Round the running totals
/// as `Apportionment::boxes` does, so two one-fils bills at 50% give back one fils between them. A purchase the cash
/// limit took is out of its period's apportionment (`InputTax`); it gets what the period's percentage recovers of it,
/// for when it is paid another way (Art. 54(3); `StoredExpense::input_vat_changes_with`).
pub(crate) fn residual_bills(s: &Settings, cal: &Calendar, docs: &Docs, frozen: &BTreeMap<Date, Decimal>) -> Residual {
    // By the return reporting each: a period joined or left within is two parts (`period_part`); the company's approved
    // return of the period (`frozen`, by its last day) froze its own part's percentage, not the group's.
    let mut periods = BTreeMap::<(Date, Date), Vec<_>>::new();
    for e in docs.expenses.iter().filter(|e| e.imported.is_none()) {
        if let Some(tp) = e.data.tax_point()
            && e.data.residual_by_box() != [Decimal::ZERO; 2]
        {
            let p = period_part(s, cal, tp);
            periods.entry((p.start, p.end)).or_default().push(e);
        }
    }
    let mut out = Residual::default();
    for ((start, end), mut purchases) in periods {
        let whole = filings::vat_period(cal, end);
        let own = (whole.start, whole.end) == (start, end) || !s.in_group_on(start);
        let percent =
            frozen.get(&whole.end).filter(|_| own).copied().unwrap_or_else(|| period(s, cal, docs, start, end).percent);
        let share = |x: Decimal| round2(x * percent / Decimal::ONE_HUNDRED);
        purchases.sort_by_key(|e| e.id);
        let (blocked, purchases): (Vec<_>, Vec<_>) = purchases.into_iter().partition(|e| e.data.cash_blocked());
        for e in blocked {
            let [box9, box10] = e.data.residual_by_box();
            out.recovered.insert(e.id, (share(box9), share(box10)));
        }
        // Box 10 rounds independently. Box 9 gets the difference from the rounded total.
        let amounts: Vec<_> = purchases.iter().map(|e| e.data.residual_by_box()).collect();
        let mut totals = [amounts.iter().map(|v| v[1]).sum(), Decimal::ZERO];
        for (e, vat) in purchases.into_iter().zip(amounts) {
            let mut allocated = [Decimal::ZERO; 2];
            for i in 0..2 {
                let before = share(totals[i]);
                totals[i] += vat[i];
                allocated[i] = share(totals[i]) - before;
            }
            out.recovered.insert(e.id, (allocated[0], allocated[1]));
        }
    }
    out
}

/// The wash-up of a tax year (Art. 55(9)-(10)) and its actual-use adjustment (Art. 55(11)-(12)).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Annual {
    pub year_start: String,
    pub year_end: String,
    pub basis: &'static str,
    pub input_tax: InputTax,
    pub supplies: Option<Supplies>,
    pub percent: Decimal,
    pub computed: bool,
    /// Residual input tax recovered in the year's returns, and what the year's percentage recovers.
    pub recovered: Decimal,
    pub recoverable: Decimal,
    /// `recoverable - recovered`: positive is more input tax, in box 9's adjustment column.
    pub adjustment: Decimal,
    /// Only when an actual use is recorded for the year.
    pub actual_use: Option<ActualUseFigures>,
    /// Of both adjustments: the shares of purchases whose input tax is deferred until verified on the day they are
    /// reported (FTA Decision 13/2026), reported with each one's release instead (`deferred_shares`).
    pub deferred: Decimal,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ActualUseFigures {
    pub method: String,
    /// `None`: "outputs" with no supplies in the year.
    pub percent: Option<Decimal>,
    /// Residual input tax recoverable at that percentage.
    pub recoverable: Decimal,
    /// AED 250,000, in proportion for a tax year shorter than 12 months (Art. 55(12)).
    pub threshold: Decimal,
    /// `recoverable - Annual.recoverable` when it exceeds the threshold either way, else 0.
    pub adjustment: Decimal,
}

impl Annual {
    /// Both adjustments but what waits for verification, in box 9's adjustment column of the first return of the next
    /// tax year.
    pub fn total(&self) -> Decimal {
        self.adjustment + self.actual_use.as_ref().map_or(Decimal::ZERO, |a| a.adjustment) - self.deferred
    }
}

/// The VAT periods of `[start, end]`. Keep any partial first and last days in the requested range.
pub(crate) fn sections(cal: &Calendar, start: Date, end: Date) -> impl Iterator<Item = (Date, Date)> {
    periods(cal, start, end).into_iter().map(move |p| (p.start.max(start), p.end.min(end)))
}

/// Returns have one apportionment. Audit files and packs can cover several returns.
pub(crate) fn for_range(s: &Settings, cal: &Calendar, docs: &Docs, start: Date, end: Date) -> Vec<Figures> {
    sections(cal, start, end).filter_map(|(a, b)| for_return(s, cal, docs, a, b)).collect()
}

fn periods(cal: &Calendar, start: Date, end: Date) -> Vec<filings::Period> {
    let mut out = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let p = filings::vat_period(cal, cursor);
        out.push(p);
        let Some(next) = p.end.next_day().filter(|d| *d > cursor) else { break };
        cursor = next;
    }
    out
}

/// The wash-up of the tax year `[year_start, year_end]`, also when there is nothing to wash up. Periods under an
/// alternative method are left out: the approved method governs their wash-up too (VATGIT1 2.4: a special method "will
/// be applied for each tax period ... as well as for the annual wash-up adjustment"), and with one approved percentage
/// there is nothing to wash up; being based on actual use, it needs no actual-use adjustment either.
fn first_claim(e: &StoredExpense) -> Option<Date> {
    if e.data.cash_blocked() { e.data.cash_released_on() } else { e.data.tax_point() }
}

/// A cash-blocked bill was left out of the original period. Its release is in the
/// adjustment column. Count it once for the wash-up, with the amount actually
/// allocated at the original rate, including where a group filed that return.
fn cash_releases(s: &Settings, cal: &Calendar, docs: &Docs, y: (Date, Date)) -> Vec<(Uuid, InputTax, Decimal)> {
    let mut out = Vec::new();
    for e in docs.expenses.iter().filter(|e| e.imported.is_none()) {
        let Some(day) = e.data.cash_released_on().filter(|d| y.0 <= *d && *d <= y.1) else { continue };
        if e.data.blocked_at(Some(y.1))
            || s.special_for(day).is_some_and(|x| x.kind == "alternative")
            || docs.assigned.is_some_and(|a| a.legacy.contains(&e.id))
        {
            continue;
        }
        let input = Docs::attributed(e.data.parts_at(Some(day)));
        let recovered = if let Some((a, b)) = docs.assigned.and_then(|r| r.recovered.get(&e.id)) {
            *a + *b
        } else if let Some(tp) = e.data.tax_point().filter(|_| !input.residual.is_zero()) {
            let p = filings::vat_period(cal, tp);
            let percent = period(s, cal, docs, p.start, p.end).percent;
            e.data.residual_by_box().into_iter().map(|x| round2(x * percent / Decimal::ONE_HUNDRED)).sum()
        } else {
            Decimal::ZERO
        };
        out.push((e.id, input, recovered));
    }
    out
}

fn year(s: &Settings, cal: &Calendar, docs: &Docs, (year_start, year_end): (Date, Date)) -> Annual {
    let supplies_basis = year_start > supplies_basis_after();
    let (mut it, mut sup, mut recovered) = (InputTax::default(), Supplies::default(), Decimal::ZERO);
    for p in periods(cal, year_start, year_end) {
        // An interval ending with a transfer partway through a period counts only up to it (Art. 58(13)).
        let a = period(s, cal, docs, p.start.max(year_start), p.end.min(year_end));
        if a.method == "alternative" {
            continue;
        }
        it += a.input_tax;
        sup += a.supplies.unwrap_or_default();
        recovered += a.recoverable;
    }
    for (_, input, claimed) in cash_releases(s, cal, docs, (year_start, year_end)) {
        it += input;
        recovered += claimed;
    }
    let percent = standard_percent(supplies_basis, &it, &sup);
    let recoverable = round2(it.residual * percent.unwrap_or_default() / Decimal::ONE_HUNDRED);
    let actual_use = s.actual_use.iter().find(|a| v::parse_date(&a.year_end) == Some(year_end)).map(|a| {
        let percent = a.percent.or_else(|| {
            let x = docs.supplies(year_start, year_end, s.rules_from);
            whole_percent(x.taxable, x.total)
        });
        let actual = round2(it.residual * percent.unwrap_or_default() / Decimal::ONE_HUNDRED);
        let threshold = threshold(year_start, year_end);
        let difference = actual - recoverable;
        ActualUseFigures {
            method: a.method.clone(),
            percent,
            recoverable: actual,
            threshold,
            adjustment: if percent.is_some() && difference.abs() > threshold {
                difference
            } else {
                round2(Decimal::ZERO)
            },
        }
    });
    Annual {
        year_start: year_start.to_string(),
        year_end: year_end.to_string(),
        basis: if supplies_basis { "supplies" } else { "input_tax" },
        input_tax: it,
        supplies: supplies_basis.then_some(sup),
        percent: percent.unwrap_or_default(),
        computed: percent.is_some(),
        recovered,
        recoverable,
        adjustment: recoverable - recovered,
        actual_use,
        deferred: round2(Decimal::ZERO),
    }
}

/// The wash-up of a tax year, when it held residual input tax: Art. 55(9)-(10) compare the year's recovery with the
/// year's percentage, so residual tax that nets to nil (a purchase and its credit note) can still need one.
pub fn annual(s: &Settings, cal: &Calendar, docs: &Docs, y: (Date, Date)) -> Option<Annual> {
    let mut w = Some(year(s, cal, docs, y)).filter(|w| !(w.input_tax.residual.is_zero() && w.recovered.is_zero()))?;
    w.deferred = round2(deferred_shares(s, cal, docs, y, &w).iter().map(|x| x.2).sum());
    Some(w)
}

/// Its input tax deferred until verified on `day` (`filings::deferrals`).
fn held_on(e: &StoredExpense, day: Date) -> bool {
    e.deferral.as_ref().is_some_and(|w| w.from <= day && w.until.is_none_or(|u| day < u))
}

/// Each purchase's share of the wash-up and actual-use adjustment `w` of tax year `y`: its share of what the final
/// percentage recovers less its share of what each period recovered, both on running totals, so they add up to the
/// year's figures to the fils.
fn purchase_shares(s: &Settings, cal: &Calendar, docs: &Docs, y: (Date, Date), w: &Annual) -> BTreeMap<Uuid, Decimal> {
    let allocate = |list: &[(Uuid, Decimal)], percent: Decimal, sign: Decimal, into: &mut BTreeMap<Uuid, Decimal>| {
        let share = |x: Decimal| round2(x * percent / Decimal::ONE_HUNDRED);
        let mut total = Decimal::ZERO;
        for (id, x) in list {
            let before = share(total);
            total += x;
            *into.entry(*id).or_default() += sign * (share(total) - before);
        }
    };
    let (mut shares, mut year) = (BTreeMap::new(), Vec::new());
    for p in periods(cal, y.0, y.1) {
        let (from, to) = (p.start.max(y.0), p.end.min(y.1));
        let a = period(s, cal, docs, from, to);
        if a.method == "alternative" {
            continue;
        }
        let mut list: Vec<(Uuid, Decimal)> = docs.expenses(from, to).map(|e| (e.id, residual_of(e))).collect();
        list.retain(|x| !x.1.is_zero());
        list.sort();
        allocate(&list, a.percent, Decimal::NEGATIVE_ONE, &mut shares);
        year.extend(list);
    }
    for (id, input, claimed) in cash_releases(s, cal, docs, y) {
        if !input.residual.is_zero() {
            year.push((id, input.residual));
            *shares.entry(id).or_default() -= claimed;
        }
    }
    year.sort();
    let percent = match &w.actual_use {
        Some(a) if !a.adjustment.is_zero() => a.percent.unwrap_or_default(),
        _ => w.percent,
    };
    allocate(&year, percent, Decimal::ONE, &mut shares);
    shares
}

/// The shares of the wash-up of tax year `y` (`w`) of the purchases whose input tax is deferred until verified on the
/// day it is reported: a purchase's share of the adjustment is input tax of it, so it waits with the purchase and is
/// reported on its release (FTA Decision 13/2026 Art. 2; Decree-Law Art. 54 (bis)); `None`: not released.
fn deferred_shares(
    s: &Settings,
    cal: &Calendar,
    docs: &Docs,
    y: (Date, Date),
    w: &Annual,
) -> Vec<(Uuid, Option<Date>, Decimal)> {
    let on = reported_on(s, cal, y.1);
    let held: Vec<&StoredExpense> = docs
        .expenses
        .iter()
        .filter(|e| e.imported.is_none() && in_range(first_claim(e), y.0, y.1) && held_on(e, on))
        .collect();
    if held.is_empty() {
        return Vec::new();
    }
    let shares = purchase_shares(s, cal, docs, y, w);
    // Only the input tax the supplier charged waits for its checks: the reverse charge's part of the share is the
    // buyer's own (`verification::Assessment::vat`), as in the purchase's own deferral.
    let supplier = |e: &StoredExpense, share: Decimal| {
        let parts = e.data.parts_at(first_claim(e));
        let standard: Decimal = parts.iter().filter(|d| d.treatment == "standard").map(residual_of_line).sum();
        let all: Decimal = parts.iter().map(residual_of_line).sum();
        if standard == all { share } else { round2(share * standard / all) }
    };
    held.iter()
        .filter_map(|e| Some((e.id, e.deferral.as_ref()?.until, supplier(e, *shares.get(&e.id)?))))
        .filter(|x| !x.2.is_zero())
        .collect()
}

/// The wash-up shares deferred until verified (`deferred_shares`) released in `[start, end]`: by purchase, the day, the
/// share and the end of its tax year.
fn released_shares(
    s: &Settings,
    cal: &Calendar,
    docs: &Docs,
    start: Date,
    end: Date,
) -> Vec<(Uuid, Date, Decimal, Date)> {
    let released =
        |e: &&StoredExpense| e.deferral.as_ref().and_then(|w| w.until).is_some_and(|u| start <= u && u <= end);
    let years: BTreeSet<(Date, Date)> =
        docs.expenses.iter().filter(released).filter_map(first_claim).map(|d| tax_year(s, cal, d)).collect();
    let mut out = Vec::new();
    for y in years.into_iter().filter(|y| !s.group_year(*y)) {
        let Some(w) = annual(s, cal, docs, y) else { continue };
        for (id, until, amount) in deferred_shares(s, cal, docs, y, &w) {
            out.extend(until.filter(|u| start <= *u && *u <= end).map(|u| (id, u, amount, y.1)));
        }
    }
    out
}

/// The tax year whose adjustments the VAT period `[start, end]` reports (`reported_on`).
// shortcut: a single-period tax year that both follows a year end and ends with deregistration reports only the
// earlier year's wash-up here; enter the other by hand in box 9's adjustment if that ever happens.
fn year_reported_in(s: &Settings, cal: &Calendar, start: Date, end: Date) -> Option<(Date, Date)> {
    [start.previous_day(), Some(end)]
        .into_iter()
        .flatten()
        .map(|d| tax_year(s, cal, d))
        .find(|y| (start..=end).contains(&reported_on(s, cal, y.1)))
}

/// The yearly adjustments a VAT group's return for `[start, end]` reports (Executive Regulation Art. 12(1)(g): one
/// taxable person), split so each member's books can post its own part (`postings_net_of_assets`): the wash-up and
/// actual-use adjustment of the tax year by purchase (its share of what the final percentage recovers less its share
/// of what each period recovered, both on running totals, so they add up to the return's figures to the fils), and the
/// capital assets scheme adjustments by asset.
pub(crate) fn group_adjustments(
    s: &Settings,
    cal: &Calendar,
    docs: &Docs,
    start: Date,
    end: Date,
) -> Vec<GroupAdjustment> {
    let mut out = Vec::new();
    if let Some(y) = year_reported_in(s, cal, start, end)
        && let Some(w) = annual(s, cal, docs, y)
    {
        // A share deferred until verified is reported with the purchase's release (below), its reverse charge's part now.
        let held: BTreeMap<Uuid, Decimal> =
            deferred_shares(s, cal, docs, y, &w).into_iter().map(|x| (x.0, x.2)).collect();
        let (on, memo) =
            (reported_on(s, cal, y.1), format!("Input VAT annual adjustment (VAT group), tax year to {}", y.1));
        out.extend(purchase_shares(s, cal, docs, y, &w).into_iter().filter_map(|(id, share)| {
            let amount = share - held.get(&id).copied().unwrap_or_default();
            let memo = memo.clone();
            (!held.contains_key(&id) || !amount.is_zero()).then_some(GroupAdjustment {
                id,
                on,
                capital: false,
                memo,
                amount,
            })
        }));
    }
    for (id, on, amount, year_end) in released_shares(s, cal, docs, start, end) {
        let memo = format!("Input VAT annual adjustment (VAT group) released on verification, tax year to {year_end}");
        out.push(GroupAdjustment { id, on, capital: false, memo, amount });
    }
    for (on, c) in capital_adjustments(s, cal, docs, |on| start <= on && on <= end) {
        let memo = format!("Capital assets scheme (VAT group), {}: year {} of {}", c.name, c.year, c.intervals);
        out.push(GroupAdjustment { id: c.asset_id, on, capital: true, memo, amount: c.adjustment });
    }
    out
}

/// A purchase's residual input tax as the apportionment counts it (`Docs::input_tax`): its lines used for both.
fn residual_of(e: &StoredExpense) -> Decimal {
    e.data.parts().iter().map(residual_of_line).sum()
}

fn residual_of_line(d: &crate::expenses::ExpenseData) -> Decimal {
    if d.attribution == "residual" { d.totals().residual_vat_aed } else { Decimal::ZERO }
}

/// The percentage residual input tax is finally recovered at for the tax year `y`: an approved alternative method's,
/// the actual use when its adjustment applies, else the year's wash-up percentage.
fn year_percent(s: &Settings, cal: &Calendar, docs: &Docs, y: (Date, Date)) -> Decimal {
    if let Some(x) = s.special_for(y.0).filter(|x| x.kind == "alternative") {
        return x.percent;
    }
    let w = year(s, cal, docs, y);
    match &w.actual_use {
        Some(a) if !a.adjustment.is_zero() => a.percent.unwrap_or_default(),
        _ => w.percent,
    }
}

/// One year of the capital assets scheme for one asset (Art. 58(6)-(12)).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct CapitalAdjustment {
    pub asset_id: Uuid,
    pub name: String,
    /// The year of the scheme (2 to `intervals`) and its tax year.
    pub year: u32,
    pub intervals: u32,
    pub year_start: String,
    pub year_end: String,
    /// W, X and Q.
    pub input_tax: Decimal,
    pub initial_percent: Decimal,
    pub percent: Decimal,
    /// Deemed use of a year left after the asset was disposed of, reported in the disposal's period (Art. 58(12), (15)).
    pub after_disposal: bool,
    /// That deemed year taken back, reported on the day a credit note brought the asset back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reversal: bool,
    /// R - Z = W × (Q - X) / intervals: positive is more input tax, in box 9's adjustment column.
    pub adjustment: Decimal,
    /// The use Q follows (`ATTRIBUTIONS`, or the disposal's): a VAT group's `residual` is the group's percentage, which
    /// a member's own books cannot work out (`ledger::ensure_recovery_unlocked` compares the use).
    #[serde(skip)]
    pub used: String,
}

/// The years of the scheme of every asset reported on a day `wanted` accepts, each with that day. Only those years'
/// percentages are worked out: a return reads the purchases of the tax years it reports only.
pub fn capital_adjustments(
    s: &Settings,
    cal: &Calendar,
    docs: &Docs,
    wanted: impl Fn(Date) -> bool,
) -> Vec<(Date, CapitalAdjustment)> {
    let mut out = Vec::new();
    for a in docs.capital {
        // Seen from the group (`in_group`), the owner's joining and leaving work the other way round.
        let seen;
        let (s, group_view) = match &a.in_group {
            Some(m) => {
                seen = Settings { membership: m.clone(), ..s.clone() };
                (&seen, true)
            }
            None => (s, false),
        };
        let n = a.scheme.intervals();
        // The acquisition tax year is Year 1 (Art. 58(3)). A transferee continues the seller's scheme.
        let acquisition = a.scheme.first_use_year == Some(false) && a.scheme.continues.is_none();
        let mut y = tax_year(s, cal, if acquisition { a.acquired } else { a.first_use });
        // W and X use the final Year 1 position. Ignore later payments. A residual
        // use records its final percentage after the wash-up. Explicit register
        // values, including those carried over in a transfer, always take priority.
        let mut w = a.input_tax;
        let mut initial =
            if a.attribution.as_deref() == Some("taxable") { Decimal::ONE_HUNDRED } else { Decimal::ZERO };
        if let Some(p) = &a.purchase {
            let parts = p.parts_at(Some(y.1));
            let eligible: Decimal = parts.iter().map(|d| d.claimable_vat_aed()).sum();
            w = a.scheme.input_tax.unwrap_or(eligible);
            if !eligible.is_zero() {
                let recovered: Decimal = parts.iter().map(|d| d.totals().recoverable_vat_aed).sum();
                initial = recovered * Decimal::ONE_HUNDRED / eligible;
            }
        }
        let x = a.scheme.initial_percent.unwrap_or(initial);
        let mut used = a.attribution.clone().unwrap_or_else(|| {
            (if x == Decimal::ONE_HUNDRED {
                "taxable"
            } else if x.is_zero() {
                "exempt"
            } else {
                "residual"
            })
            .into()
        });
        // Who adjusts each interval (Art. 58(13)). A transfer with the business is for good: nothing after it. Joining a
        // tax group passes the scheme to it (a member's business is the representative member's, Art. 12(1)(a), (g))
        // until the member leaves: `(day, held after it)`; a group registered here as entered by hand.
        let transferred = a.scheme.transferred.as_deref().and_then(v::parse_date);
        let mut group: Vec<(Date, bool)> = s
            .year_ends
            .iter()
            .map(|y| (y, false))
            .chain(s.membership.iter().map(|y| (y, group_view)))
            .filter_map(|(y, flip)| match y.reason.as_str() {
                "tax_group_joined" => Some((v::parse_date(&y.date)?, flip)),
                "tax_group_left" => Some((v::parse_date(&y.date)?, !flip)),
                _ => None,
            })
            .collect();
        group.sort();
        // Before any event the owner holds it; seen from the group, not before the owner joins.
        let held = |day: Date| group.iter().rfind(|e| e.0 < day).map_or(!group_view, |e| e.1);
        // A received asset starts at the interval it continues; Year 1 itself is the recovery, never adjusted.
        let first = a.scheme.continues.unwrap_or(1);
        for k in first..=n {
            if k > first {
                let Some(next) = y.1.next_day() else { break };
                y = tax_year(s, cal, next);
            }
            if let Some(u) = a.scheme.uses.iter().find(|u| u.year == k) {
                used.clone_from(&u.attribution);
            }
            if transferred.is_some_and(|t| t < y.0) {
                break;
            }
            // Disposed of while this company held it: the years left were settled in the disposal's return (58(15)),
            // whatever the company joins later.
            let deemed = match (a.disposed, a.scheme.disposal.as_deref()) {
                (Some(d), Some(how)) if d < y.0 && held(d) => Some((how, d)),
                _ => None,
            };
            // A sale a credit note took back settled this year too: that stays, reversed on the day it came back.
            let back = a.returned.as_ref().filter(|(d, _, _)| *d < y.0 && held(*d));
            if k == 1 || y.1 < a.first_use || (deemed.is_none() && back.is_none() && !held(y.0)) {
                continue;
            }
            // The interval ends with the transfer or the joining: its own use up to that day, in that day's return.
            let passed = transferred
                .filter(|t| y.0 <= *t && *t <= y.1)
                .or_else(|| group.iter().find(|e| !e.1 && y.0 <= e.0 && e.0 <= y.1).map(|e| e.0));
            let interval = (y.0, passed.unwrap_or(y.1));
            // (use, reported on, after a disposal, reversal); a year adjusted again after the return is reported no
            // earlier than the credit note.
            let returned_on = back.map_or(Date::MIN, |b| b.1);
            let mut rows: Vec<(&str, Date, bool, bool)> = Vec::new();
            if let Some((d, r, how)) = back {
                rows.extend([(how.as_str(), *d, true, false), (how.as_str(), *r, true, true)]);
            }
            match (deemed, passed) {
                (Some((how, d)), _) => rows.push((how, d, true, false)),
                _ if !held(y.0) => {}
                (None, Some(t)) => rows.push((used.as_str(), t.max(returned_on), false, false)),
                (None, None) => rows.push((used.as_str(), reported_on(s, cal, y.1).max(returned_on), false, false)),
            }
            for (how, on, after_disposal, reversal) in rows {
                if !wanted(on) {
                    continue;
                }
                let q = match how {
                    "taxable" => Decimal::ONE_HUNDRED,
                    "mixed" => x, // same combination of directly taxable and exempt uses
                    "residual" => year_percent(s, cal, docs, interval),
                    _ => Decimal::ZERO, // exempt, or not in the course of business
                };
                let adjustment = round2(w * (q - x) / Decimal::from(100 * n));
                out.push((
                    on,
                    CapitalAdjustment {
                        asset_id: a.id,
                        name: a.name.clone(),
                        year: k,
                        intervals: n,
                        year_start: interval.0.to_string(),
                        year_end: interval.1.to_string(),
                        input_tax: w,
                        initial_percent: x,
                        percent: q,
                        after_disposal,
                        reversal,
                        adjustment: if reversal { -adjustment } else { adjustment },
                        used: how.to_string(),
                    },
                ));
            }
        }
    }
    out
}

/// What a VAT return shows: the period's apportionment and the adjustments it reports.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Figures {
    #[serde(flatten)]
    pub period: Apportionment,
    pub annual: Option<Annual>,
    pub capital_assets: Vec<CapitalAdjustment>,
    /// Shares of earlier wash-ups deferred until verified (`Annual::deferred`) whose purchases are released in the
    /// period.
    pub released: Decimal,
    /// The wash-up, actual-use and capital assets adjustments together: box 9's computed adjustment.
    pub adjustment: Decimal,
}

/// The figures of the return for `[start, end]`, or `None` for a company that apportions nothing (it has not said it
/// makes exempt supplies, no purchase of the period uses anything but "taxable", and it reports no adjustment).
pub fn for_return(s: &Settings, cal: &Calendar, docs: &Docs, start: Date, end: Date) -> Option<Figures> {
    let used = s.exempt_supplies
        || docs.expenses(start, end).any(|e| e.data.parts().iter().any(|d| d.attribution != "taxable"));
    let annual =
        year_reported_in(s, cal, start, end).filter(|y| !s.group_year(*y)).and_then(|y| annual(s, cal, docs, y));
    let capital_assets: Vec<CapitalAdjustment> =
        capital_adjustments(s, cal, docs, |on| start <= on && on <= end).into_iter().map(|x| x.1).collect();
    let released = round2(released_shares(s, cal, docs, start, end).iter().map(|x| x.2).sum());
    let adjustment = annual.as_ref().map_or(Decimal::ZERO, Annual::total)
        + released
        + capital_assets.iter().map(|c| c.adjustment).sum::<Decimal>();
    (used || annual.is_some() || !capital_assets.is_empty() || !released.is_zero()).then(|| Figures {
        period: period(s, cal, docs, start, end),
        annual,
        capital_assets,
        released,
        adjustment,
    })
}

/// Ledger entries: at the end of each VAT period holding residual input tax, the part not recovered moves from 1300
/// to 7260 (a cost); once a tax year has ended, its wash-up and actual-use adjustments, and the capital assets scheme
/// adjustments, on the day they are reported on (`reported_on`).
pub fn postings(s: &Settings, cal: &Calendar, docs: &Docs, today: Date) -> Vec<Posting> {
    postings_net_of_assets(s, cal, docs, today, PostingBasis::Accrual(&BTreeMap::new()), &Default::default(), false)
}

pub(crate) enum PostingBasis<'a> {
    Accrual(&'a BTreeMap<Date, Decimal>),
    /// Payment timing and the credit applied each apply from their own day (`Rules`): what was closed before keeps its own.
    Cash(crate::ledger::Rules),
}

/// Accrual books already credited 1300 with the capital purchases' share at acquisition (IAS 16.16(a)). `residual`
/// with `group`: the allocation of a VAT group's return (`Books::load_in_group`), which recovers the pooled percentage:
/// a member's periods it covers keep what their purchases were allocated, not the member's own percentage; without
/// `group`, the periods of purchases the group's approved returns allocated (`Residual::pooled`). The group's yearly
/// adjustments of the member's purchases and assets (`Residual::adjustments`) replace its own.
pub(crate) fn postings_net_of_assets(
    s: &Settings,
    cal: &Calendar,
    docs: &Docs,
    today: Date,
    basis: PostingBasis<'_>,
    residual: &Residual,
    group: bool,
) -> Vec<Posting> {
    let entry = |date: Date, memo: String, amount: Decimal| {
        let (debit, credit) = if amount > Decimal::ZERO {
            (acct::VAT_NOT_RECOVERED, acct::VAT_INPUT)
        } else {
            (acct::VAT_INPUT, acct::VAT_NOT_RECOVERED)
        };
        Posting {
            date,
            source: "vat_recovery",
            source_id: None,
            reference: String::new(),
            memo,
            lines: vec![PostLine::debit(debit, amount.abs()), PostLine::credit(credit, amount.abs())],
        }
    };
    let points: BTreeSet<Date> = docs
        .expenses
        .iter()
        .filter(|e| e.imported.is_none() && !e.data.totals().residual_vat_aed.is_zero())
        .filter_map(|e| e.data.tax_point())
        .collect();
    // A period joined or left within is two parts, each at the figures of the return reporting it (`period_part`).
    let parts: BTreeSet<(Date, Date)> =
        points.iter().map(|d| period_part(s, cal, *d)).map(|p| (p.start, p.end)).collect();
    // By the purchases' own days: a year that starts within a period (a day the FTA set for leaving a group) is not the
    // period's first day's.
    let released = docs
        .expenses
        .iter()
        .filter(|e| e.imported.is_none() && e.data.residual_by_box() != [Decimal::ZERO; 2])
        .filter_map(|e| e.data.cash_released_on());
    let years: BTreeSet<(Date, Date)> = points.iter().copied().chain(released).map(|d| tax_year(s, cal, d)).collect();
    let mut out = Vec::new();
    // The return keeps its full allocation (ER Art. 55). Cash books only hold input VAT as paid
    // (MD 114/2023 Art. 1), so each cost can move out of 1300 no earlier than its payment.
    let cash = |day: Date| matches!(basis, PostingBasis::Cash(r) if r.settled.is_none_or(|from| day >= from));
    let purchases: BTreeMap<_, _> = docs.expenses.iter().map(|e| (e.id, e)).collect();
    let credits = crate::ledger::Credits {
        from: match basis {
            PostingBasis::Cash(rules) => rules.credited,
            PostingBasis::Accrual(_) => None,
        },
        purchase: &|id| purchases.get(&id).copied(),
    };
    let mut timed = BTreeMap::<(Date, String), Decimal>::new();
    let mut allocate = |id: Uuid, on: Date, memo: &str, amount: Decimal| {
        if amount.is_zero() {
            return;
        }
        if cash(on)
            && let Some(e) = purchases.get(&id)
        {
            for (day, part) in crate::ledger::cash_vat_shares(e, amount, &credits) {
                *timed.entry((day.max(on), memo.to_owned())).or_default() += part;
            }
        } else {
            *timed.entry((on, memo.to_owned())).or_default() += amount;
        }
    };
    for (start, end) in parts {
        let a = period(s, cal, docs, start, end);
        let ours = group || docs.expenses(start, end).any(|e| residual.pooled.contains(&e.id));
        let pooled = ours.then(|| residual.not_recovered(docs.expenses(start, end))).flatten();
        let memo = match pooled {
            Some(_) => "Residual input VAT not recovered (VAT group)".to_string(),
            None => format!("Residual input VAT not recovered ({}%)", a.percent),
        };
        if cash(end) {
            for e in docs.expenses(start, end) {
                // Includes the exact running rounding and the approved group allocation, when present.
                if let Some(lost) = residual.not_recovered(std::iter::once(e)) {
                    allocate(e.id, end, &memo, lost);
                }
            }
        } else {
            let mut lost = pooled.unwrap_or_else(|| a.not_recoverable());
            if let PostingBasis::Accrual(capitalised) = basis {
                lost -= capitalised.get(&end).copied().unwrap_or_default();
            }
            if !lost.is_zero() {
                out.push(entry(end, memo, lost));
            }
        }
    }
    // A year whose wash-up a VAT group's approved return reports (its day is in the group's periods, `windows`) is the
    // group's, but the year that ended the day before the company joined; so is the year that ended as it left, which
    // the group reports after (`vat_group::Share::left`): its books post their share of the group's adjustments instead
    // (below), whether or not their purchases have any that day. Before the group's return is approved, its own.
    let pooled = |d: Date| residual.windows.iter().any(|(a, b)| *a <= d && d <= *b);
    let theirs = |y: (Date, Date), on: Date| {
        (pooled(on) && !s.membership_cut(y.1, "tax_group_joined")) || s.membership_cut(y.1, "tax_group_left")
    };
    for y in years.into_iter().filter(|y| reported_on(s, cal, y.1) <= today) {
        let on = reported_on(s, cal, y.1);
        if theirs(y, on) {
            continue;
        }
        let Some(w) = annual(s, cal, docs, y) else { continue };
        let annual_memo = format!("Input VAT annual adjustment, tax year to {}", y.1);
        if cash(on) {
            for (id, share) in purchase_shares(s, cal, docs, y, &w) {
                allocate(id, on, &annual_memo, -share);
            }
        } else {
            if !w.adjustment.is_zero() {
                out.push(entry(on, annual_memo, -w.adjustment));
            }
            if let Some(a) = w.actual_use.as_ref().filter(|a| !a.adjustment.is_zero()) {
                out.push(entry(on, format!("Input VAT actual-use adjustment, tax year to {}", y.1), -a.adjustment));
            }
        }
        // The shares deferred until verified, back to the cost until their purchases are released.
        for (id, until, amount) in deferred_shares(s, cal, docs, y, &w) {
            let memo = format!("Input VAT annual adjustment deferred until verified, tax year to {}", y.1);
            if cash(on) {
                allocate(id, on, &memo, amount);
            } else {
                out.push(entry(on, memo, amount));
            }
            if let Some(day) = until.filter(|d| *d <= today) {
                let memo = format!("Input VAT annual adjustment released on verification, tax year to {}", y.1);
                if cash(day) {
                    allocate(id, day, &memo, -amount);
                } else {
                    out.push(entry(day, memo, -amount));
                }
            }
        }
    }
    for (on, c) in capital_adjustments(s, cal, docs, |on| on <= today && !pooled(on)) {
        if !c.adjustment.is_zero() {
            let memo = format!("Capital assets scheme, {}: year {} of {}", c.name, c.year, c.intervals);
            if cash(on) {
                allocate(c.asset_id, on, &memo, -c.adjustment);
            } else {
                out.push(entry(on, memo, -c.adjustment));
            }
        }
    }
    let mine: BTreeSet<Uuid> = docs.expenses.iter().map(|e| e.id).chain(docs.capital.iter().map(|c| c.id)).collect();
    for a in residual.adjustments.iter().filter(|a| a.on <= today && mine.contains(&a.id)) {
        allocate(a.id, a.on, &a.memo, -a.amount);
    }
    for ((on, memo), amount) in timed.into_iter().filter(|x| !x.1.is_zero()) {
        out.push(entry(on, memo, amount));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use time::Duration;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    fn cal(months: i32, anchor: &str) -> Calendar {
        Calendar {
            vat_months: months,
            vat_anchor: day(anchor),
            vat_first_end: None,
            vat_changes: vec![],
            vat_final: None,
            ct_year_end_month: 12,
            reminders: false,
            ct_first: None,
            ct_uae_formation: false,
            ct_transitions: vec![],
            tourist_refunds: false,
            rc_declarations: "refuse".into(),
            holidays: Default::default(),
        }
    }

    #[test]
    fn percentages_round_to_whole_numbers_halves_up() {
        // VATGIT1's examples.
        assert_eq!(whole_percent(d("90.87"), d("100")), Some(d("91")));
        assert_eq!(whole_percent(d("61.50"), d("100")), Some(d("62")));
        assert_eq!(whole_percent(d("73.19"), d("100")), Some(d("73")));
        assert_eq!(whole_percent(d("1"), d("3")), Some(d("33")));
        assert_eq!(whole_percent(d("0"), d("0")), None);
        assert_eq!(whole_percent(d("5"), d("-1")), None);
        assert_eq!(whole_percent(d("-5"), d("10")), Some(d("0")), "never below 0");
    }

    #[test]
    fn assigned_periods_and_ecommerce_windows() {
        let annual = cal(12, "2026-04-01");
        assert_eq!(filings::vat_period(&annual, day("2026-12-01")).end, day("2027-03-31"));
        // Art. 55(2): with 12-month periods the tax year is the period.
        assert_eq!(tax_year(&Settings::default(), &annual, day("2026-12-01")), (day("2026-04-01"), day("2027-03-31")));
        let cid = Uuid::nil();
        let g = crate::vat_group::Group {
            representative: cid,
            trn: "100444444400003".into(),
            group_id: cid,
            members: vec![crate::vat_group::Member {
                company: cid,
                joined: "2027-04-01".into(),
                left: Some("2027-09-30".into()),
                trn: None,
                fta_set: false,
            }],
        };
        let s = Settings {
            membership: crate::vat_group::Membership::of(&[], Some(&g), cid).year_ends(),
            ..Default::default()
        };
        assert_eq!(tax_year(&s, &cal(1, "2027-01-01"), day("2027-05-01")), (day("2027-04-01"), day("2027-09-30")));
        let mut c = cal(3, "2027-03-15");
        c.vat_first_end = Some(day("2027-05-31"));
        c.vat_final = Some(day("2027-09-10"));
        for (on, a, b) in [
            ("2027-05-31", "2027-03-15", "2027-05-31"),
            ("2027-06-01", "2027-06-01", "2027-08-31"),
            ("2027-09-01", "2027-09-01", "2027-09-10"),
        ] {
            let p = filings::vat_period(&c, day(on));
            assert_eq!((p.start, p.end), (day(a), day(b)));
        }
        // The FTA changes the periods within a year: it runs on to the first year end of the new ones, or ends with the
        // old ones when that would be more than 12 months.
        let years = |months: i32, anchor: &str, change: (&str, i32, Option<&str>), on: &str| {
            let (start, months_after, end) = (day(change.0), change.1, change.2.map(day));
            let vat_changes = vec![filings::VatChange { start, months: months_after, end }];
            let (a, b) = tax_year(&Settings::default(), &Calendar { vat_changes, ..cal(months, anchor) }, day(on));
            (a.to_string(), b.to_string())
        };
        let is = |got: (String, String), a: &str, b: &str| assert_eq!((got.0.as_str(), got.1.as_str()), (a, b));
        let quarters = "2026-01-01"; // a year ends on 31 March
        for on in ["2026-04-10", "2026-07-10", "2026-12-31"] {
            is(years(3, quarters, ("2026-07-01", 1, None), on), "2026-04-01", "2026-12-31");
        }
        is(years(3, quarters, ("2026-07-01", 1, None), "2027-01-01"), "2027-01-01", "2027-12-31");
        is(years(3, quarters, ("2026-04-01", 1, None), "2026-03-31"), "2025-04-01", "2026-03-31");
        is(years(3, quarters, ("2026-04-01", 1, None), "2026-04-01"), "2026-04-01", "2026-12-31");
        is(years(1, quarters, ("2026-04-01", 3, None), "2026-02-10"), "2026-01-01", "2026-03-31");
        is(years(1, quarters, ("2026-04-01", 3, None), "2026-05-10"), "2026-04-01", "2027-03-31");
        let odd = ("2026-07-01", 3, Some("2026-07-31")); // then quarters ending in October and January
        is(years(3, quarters, odd, "2026-05-10"), "2026-04-01", "2027-01-31");
        is(years(3, quarters, odd, "2026-07-10"), "2026-04-01", "2027-01-31");
        let mut c = cal(1, "2027-07-01");
        c.vat_first_end = Some(day("2027-07-31"));
        let (a, b) = tax_year(&Settings::default(), &c, day("2027-09-15"));
        assert_eq!(threshold(a, b), d("125000"));
        assert_eq!(threshold(day("2027-01-16"), day("2027-01-31")), d("10752.69"));
        let c = cal(3, "2026-02-01");
        let mut q = Ecommerce { exceeded_on: "2026-12-31".into(), taxable: d("100000000"), qualifying: true };
        assert!(!q.applies(&c, day("2027-02-01")));
        q.taxable += d("0.01");
        for (on, yes) in [("2027-01-31", false), ("2027-02-01", true), ("2029-01-31", true), ("2029-02-01", false)] {
            assert_eq!(q.applies(&c, day(on)), yes)
        }
        q.exceeded_on = "2022-10-10".into();
        assert!(q.applies(&c, day("2023-08-01")));
        assert!(!q.applies(&c, day("2025-02-01")));
    }
    #[test]
    fn tax_years_follow_the_stagger() {
        // Quarters Feb-Apr, May-Jul, Aug-Oct, Nov-Jan: the year ends on 31 January.
        let q = cal(3, "2026-02-01");
        assert_eq!(tax_year(&Settings::default(), &q, day("2026-06-15")), (day("2026-02-01"), day("2027-01-31")));
        assert_eq!(tax_year(&Settings::default(), &q, day("2027-01-31")), (day("2026-02-01"), day("2027-01-31")));
        // Quarters Mar-May, ...: the one ending in February.
        assert_eq!(
            tax_year(&Settings::default(), &cal(3, "2026-03-01"), day("2026-03-01")),
            (day("2026-03-01"), day("2027-02-28"))
        );
        // Calendar quarters end in March.
        assert_eq!(
            tax_year(&Settings::default(), &cal(3, "2026-01-01"), day("2026-02-10")),
            (day("2025-04-01"), day("2026-03-31"))
        );
        assert_eq!(
            tax_year(&Settings::default(), &cal(3, "2026-01-01"), day("2026-04-01")),
            (day("2026-04-01"), day("2027-03-31"))
        );
        // Monthly: the calendar year.
        assert_eq!(
            tax_year(&Settings::default(), &cal(1, "2026-05-01"), day("2026-05-20")),
            (day("2026-01-01"), day("2026-12-31"))
        );
    }

    /// An odd first monthly period over 31 December belongs whole to the year it ends in: every tax year is made of
    /// whole periods, and its correction compares with what their returns recovered.
    #[test]
    fn an_odd_monthly_period_over_the_year_end_starts_the_next_tax_year() {
        let s = Settings { exempt_supplies: true, ..Default::default() };
        // Registered on 15 December 2026, a first period to 31 January, months after it.
        let registered = Calendar { vat_first_end: Some(day("2027-01-31")), ..cal(1, "2026-12-15") };
        // Quarters from January; the FTA gives a first period of 15 November to 31 January, then months.
        let change = |start: &str, months: i32, end: Option<&str>| filings::VatChange {
            start: day(start),
            months,
            end: end.map(day),
        };
        let changed =
            Calendar { vat_changes: vec![change("2026-11-15", 1, Some("2027-01-31"))], ..cal(3, "2026-01-01") };
        let years = |s: &Settings, c: &Calendar, on: &str| {
            let (a, b) = tax_year(s, c, day(on));
            (a.to_string(), b.to_string())
        };
        let is = |got: (String, String), a: &str, b: &str| assert_eq!((got.0.as_str(), got.1.as_str()), (a, b));
        for on in ["2026-12-15", "2026-12-31", "2027-01-31", "2027-12-31"] {
            is(years(&s, &registered, on), "2026-12-15", "2027-12-31");
        }
        for on in ["2026-04-01", "2026-10-05", "2026-11-14"] {
            is(years(&s, &changed, on), "2026-04-01", "2026-11-14");
        }
        for on in ["2026-11-15", "2026-12-31", "2027-02-01"] {
            is(years(&s, &changed, on), "2026-11-15", "2027-12-31");
        }
        is(years(&s, &changed, "2028-01-01"), "2028-01-01", "2028-12-31");
        // The last day of registration, or another change, ends the odd period by 31 December: it stays in that year.
        let last = |on: &str| Calendar { vat_final: Some(day(on)), ..changed.clone() };
        is(years(&s, &last("2026-12-20"), "2026-12-01"), "2026-04-01", "2026-12-20");
        is(years(&s, &last("2027-01-10"), "2026-12-01"), "2026-11-15", "2027-01-10");
        let mut twice = changed.clone();
        twice.vat_changes.push(change("2026-12-01", 1, None));
        is(years(&s, &twice, "2026-11-20"), "2026-04-01", "2026-12-31");
        // A year whose correction is in an approved return keeps the calendar it had.
        let kept = Settings { rules_from: Some(day("2027-02-01")), ..Default::default() };
        is(years(&kept, &changed, "2026-10-05"), "2026-04-01", "2026-12-31");
        is(years(&kept, &changed, "2027-01-15"), "2027-01-01", "2027-12-31");

        for c in [&registered, &changed, &twice, &last("2026-12-20"), &last("2027-01-10")] {
            let mut on = c.vat_anchor;
            while on < day("2029-01-01") && c.vat_final.is_none_or(|x| on <= x) {
                let (_, end) = tax_year(&s, c, on);
                assert_eq!(filings::vat_period(c, end).end, end, "the year of {on} ends with a period");
                on = end.next_day().unwrap();
            }
        }

        // What all the returns to January 2028 recover: each period's own input tax, its share and the corrections.
        let recovered = |c: &Calendar, expenses: &[StoredExpense], from: &str| -> (Decimal, Decimal) {
            let docs = Docs { assigned: None, invoices: vec![], expenses, disposals: &[], capital: &[], income: &[] };
            let returns = for_range(&s, c, &docs, day(from), day("2028-01-31"));
            let own: Decimal = returns.iter().map(|r| r.period.input_tax.taxable + r.period.recoverable).sum();
            (own, returns.iter().map(|r| r.adjustment).sum())
        };
        // 15 December to 31 January: 100 / (100 + 300) = 25% of 1,000 = 250, and the 100; February the 900. The year:
        // 1,000 / 1,300 = 77% of 1,000 = 770, so 520 more. In all 1,770.
        let new_registrant = [
            expense("2026-12-20", "100", "taxable"),
            expense("2026-12-20", "1000", "residual"),
            expense("2027-01-10", "300", "exempt"),
            expense("2027-02-10", "900", "taxable"),
        ];
        assert_eq!(recovered(&registered, &new_registrant, "2026-12-15"), (d("1250"), d("520")));
        // October: 100% of 1,000 and the 100. 15 November to 31 January: 25% of 1,000 and the 100. Both years as their
        // returns recovered: nothing to correct. In all 1,450.
        let quarterly_filer = [
            expense("2026-10-05", "100", "taxable"),
            expense("2026-10-05", "1000", "residual"),
            expense("2026-12-05", "300", "exempt"),
            expense("2027-01-05", "100", "taxable"),
            expense("2027-01-06", "1000", "residual"),
        ];
        assert_eq!(recovered(&changed, &quarterly_filer, "2026-10-01"), (d("1450"), d("0")));
    }

    fn expense(date: &str, vat: &str, attribution: &str) -> StoredExpense {
        let now = time::OffsetDateTime::now_utc();
        StoredExpense {
            id: uuid::Uuid::now_v7(),
            data: crate::expenses::ExpenseData {
                date: date.into(),
                net_amount: d(vat) * d("20"),
                vat_amount: d(vat),
                attribution: attribution.into(),
                ..Default::default()
            },
            attachment_type: None,
            approval: None,
            ever_booked: true,
            submitted_by: None,
            decision: None,
            imported: None,
            created_at: now,
            updated_at: now,
            deferral: None,
            rules_from: None,
        }
    }

    #[test]
    fn residual_bills_round_once_and_use_the_approved_percentage() {
        let cal = cal(3, "2026-04-01");
        let mut expenses = vec![expense("2026-05-01", "0.01", "residual"); 4];
        for (i, e) in expenses.iter_mut().enumerate() {
            e.id = Uuid::from_u128(i as u128 + 1);
            e.data.due_date = Some("2026-06-30".into());
            if i % 2 == 0 {
                e.data.treatment = "reverse_charge".into();
            }
        }
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let approved = BTreeMap::from([(day("2026-06-30"), d("50"))]);
        let amounts = residual_bills(&Settings::default(), &cal, &docs, &approved).recovered;
        assert_eq!(amounts.values().map(|v| v.0).sum::<Decimal>(), d("0.01"));
        assert_eq!(amounts.values().map(|v| v.1).sum::<Decimal>(), d("0.01"));
        for e in &expenses {
            let (nine, ten) = amounts[&e.id];
            assert_eq!(if e.data.self_assessed() { nine } else { ten }, Decimal::ZERO);
        }
    }

    /// A purchase the cash limit took stays out of its period's allocation and gets the period's share of its own; a
    /// VAT group's books keep what the allocation gave a period's purchases, or their own percentage when one is missing.
    #[test]
    fn cash_blocked_and_pooled_residual_allocations() {
        let cal = cal(3, "2027-01-01");
        let mut blocked = expense("2027-01-10", "6000", "residual");
        blocked.data.payment_method = Some("cash".into());
        let paid = expense("2027-01-11", "50", "residual");
        assert!(blocked.data.cash_blocked() && !paid.data.cash_blocked());
        let expenses = [blocked.clone(), paid.clone()];
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let r = residual_bills(&Settings::default(), &cal, &docs, &BTreeMap::from([(day("2027-03-31"), d("50"))]));
        assert_eq!((r.of(blocked.id), r.of(paid.id)), ((d("3000"), d("0")), (d("25"), d("0"))));
        assert_eq!(docs.input_tax(day("2027-01-01"), day("2027-03-31")).residual, d("50"), "the blocked one is out");
        let quarter = || docs.expenses(day("2027-01-01"), day("2027-03-31"));
        assert_eq!(r.not_recovered(quarter()), Some(d("25")));
        let mut missing = r.clone();
        missing.recovered.remove(&paid.id);
        assert_eq!(missing.not_recovered(quarter()), None);
        missing.legacy.insert(blocked.id);
        assert_eq!(missing.of(blocked.id), Default::default(), "a legacy bill's changes leave it out");
    }

    /// The worked example of VATGIT1 2.4 ("Company A"), quarter by quarter, then the wash-up and the ledger.
    #[test]
    fn the_fta_guide_example() {
        // Quarters Apr-Jun ... Jan-Mar: the tax year runs from April to March.
        let cal = cal(3, "2026-04-01");
        let quarters = [
            ("2026-05-15", "2000000", "3000000", "10000000"),
            ("2026-08-15", "3000000", "3000000", "12000000"),
            ("2026-11-15", "3000000", "3000000", "8000000"),
            ("2027-02-15", "1000000", "9000000", "5000000"),
        ];
        let expenses: Vec<StoredExpense> = quarters
            .iter()
            .flat_map(|(day, a, b, r)| {
                [expense(day, a, "taxable"), expense(day, b, "exempt"), expense(day, r, "residual")]
            })
            .collect();
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let s = Settings { exempt_supplies: true, ..Default::default() };
        let got: Vec<(Decimal, Decimal)> = ["2026-04-01", "2026-07-01", "2026-10-01", "2027-01-01"]
            .iter()
            .map(|start| {
                let p = filings::vat_period(&cal, day(start));
                let a = period(&s, &cal, &docs, p.start, p.end);
                assert_eq!((a.method.as_str(), a.basis, a.computed), ("standard", "input_tax", true));
                (a.percent, a.recoverable)
            })
            .collect();
        assert_eq!(
            got,
            [(d("40"), d("4000000")), (d("50"), d("6000000")), (d("50"), d("4000000")), (d("10"), d("500000"))]
        );
        assert!(year_reported_in(&s, &cal, day("2027-01-01"), day("2027-03-31")).is_none(), "not the first period");
        let fy = (day("2026-04-01"), day("2027-03-31"));
        assert_eq!(year_reported_in(&s, &cal, day("2027-04-01"), day("2027-06-30")), Some(fy));
        let w = annual(&s, &cal, &docs, fy).unwrap();
        assert_eq!(
            (w.percent, w.recovered, w.recoverable, w.adjustment),
            (d("33"), d("14500000"), d("11550000"), d("-2950000"))
        );
        assert_eq!(for_return(&s, &cal, &docs, day("2027-04-01"), day("2027-06-30")).unwrap().annual, Some(w));

        // Ledger: each quarter's unrecovered residual tax becomes a cost, the wash-up once the year has ended.
        let lines = |today: &str| -> Vec<(Date, String, Decimal)> {
            postings(&s, &cal, &docs, day(today))
                .iter()
                .map(|p| (p.date, p.lines[0].account.clone(), p.lines[0].debit))
                .collect()
        };
        let cost = |date: &str, amount: &str| (day(date), acct::VAT_NOT_RECOVERED.to_string(), d(amount));
        let quarterly = vec![
            cost("2026-06-30", "6000000"),
            cost("2026-09-30", "6000000"),
            cost("2026-12-31", "4000000"),
            cost("2027-03-31", "4500000"),
        ];
        assert_eq!(lines("2027-03-31"), quarterly, "the year has not ended");
        let mut all = quarterly;
        all.push(cost("2027-04-01", "2950000"));
        assert_eq!(lines("2027-04-02"), all);

        // A specified percentage (Art. 55(16)) replaces the quarterly percentage; the wash-up still uses the standard one.
        let specified = |kind: &str| Settings {
            exempt_supplies: true,
            special: Some(Special {
                kind: kind.into(),
                reference: "FTA-1".into(),
                percent: d("30"),
                from: "2026-04-01".into(),
                until: None,
            }),
            ..Default::default()
        };
        let s16 = specified("specified");
        let q1 = period(&s16, &cal, &docs, day("2026-04-01"), day("2026-06-30"));
        assert_eq!(
            (q1.method.as_str(), q1.percent, q1.recoverable, q1.reference.as_deref()),
            ("specified", d("30"), d("3000000"), Some("FTA-1"))
        );
        let w16 = annual(&s16, &cal, &docs, fy).unwrap();
        assert_eq!((w16.recovered, w16.recoverable, w16.adjustment), (d("10500000"), d("11550000"), d("1050000")));
        // An alternative method (Art. 55(13)-(14)) governs its periods' wash-up too: nothing left to wash up.
        assert!(annual(&specified("alternative"), &cal, &docs, fy).is_none());
    }

    #[test]
    fn no_directly_attributable_input_tax_recovers_nothing_until_the_wash_up() {
        let cal = cal(1, "2026-01-01");
        let expenses = [
            expense("2026-03-10", "100", "residual"),
            expense("2026-04-10", "300", "taxable"),
            expense("2026-04-12", "100", "exempt"),
        ];
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let s = Settings::default();
        let march = period(&s, &cal, &docs, day("2026-03-01"), day("2026-03-31"));
        assert_eq!((march.computed, march.percent, march.recoverable), (false, d("0"), d("0.00")));
        let w = annual(&s, &cal, &docs, (day("2026-01-01"), day("2026-12-31"))).unwrap();
        assert_eq!((w.percent, w.recoverable, w.adjustment), (d("75"), d("75.00"), d("75.00")));
        assert!(for_return(&s, &cal, &docs, day("2026-05-01"), day("2026-05-31")).is_none(), "nothing to apportion");
    }

    #[test]
    fn supplies_basis_from_tax_years_commencing_after_october_2027() {
        let q = cal(3, "2027-01-01"); // tax years April to March
        let p = |start: &str| {
            period(
                &Settings::default(),
                &q,
                &Docs { assigned: None, invoices: vec![], expenses: &[], disposals: &[], capital: &[], income: &[] },
                day(start),
                day(start) + Duration::days(80),
            )
        };
        assert_eq!(p("2028-01-01").basis, "input_tax", "the year that started on 1 April 2027");
        assert_eq!(p("2028-04-01").basis, "supplies");
        assert!(!p("2028-04-01").computed, "no supplies");
    }

    fn sale(date: &str, category: &str, price: &str, flags: &str, purchase_price: Option<&str>) -> Stored {
        let now = time::OffsetDateTime::now_utc();
        let line = crate::invoices::Line {
            description: "Goods".into(),
            name: None,
            item_type: "G".into(),
            hs_code: None,
            service_code: None,
            quantity: d("1"),
            unit_code: "H87".into(),
            unit_price: d(price),
            discount_percent: None,
            tax_category: category.into(),
            exemption_code: None,
            item_id: None,
            rc_goods_type: None,
            gtin: None,
            project_id: None,
            project_work: false,
            asset_id: None,
            would_be_taxable: false,
            summary: false,
            purchase_price: purchase_price.map(d),
            order_line: None,
            deposit_id: None,
            deposit_rate: None,
            deposit_aed: None,
            lots: Vec::new(),
            components: Vec::new(),
            kit_deliveries: Vec::new(),
            attributes: Vec::new(),
            origin_country: None,
            margin_sources: Vec::new(),
            margin_cost: None,
            margin_credit: Vec::new(),
            retention: false,
            retention_of: None,
            retention_rate: None,
            retention_aed: None,
            rounding: None,
            account: None,
            dims: Default::default(),
        };
        Stored {
            id: uuid::Uuid::now_v7(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            imported: None,
            doc: crate::invoices::InvoiceDoc {
                input: crate::invoices::InvoiceInput {
                    kind: "invoice".into(),
                    issue_date: date.into(),
                    transaction_flags: flags.into(),
                    lines: vec![line],
                    ..Default::default()
                },
                ..Default::default()
            },
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn supplies_count_as_in_the_return() {
        let sales = [
            sale("2028-05-10", "S", "6000", "00000000", None),
            sale("2028-05-11", "E", "4000", "00000000", None),
            // Billed as a disclosed agent: the principal's supply, in neither (Decree-Law Art. 9(1)).
            sale("2028-05-12", "S", "50000", "00000100", None),
            // A used car sold for 21,000 bought for 10,500: box 1 takes 21,000 less 500 VAT on the margin.
            sale("2028-05-13", "N", "21000", "00100000", Some("10500")),
        ];
        let docs = Docs {
            assigned: None,
            invoices: sales.iter().collect(),
            expenses: &[],
            disposals: &[],
            capital: &[],
            income: &[],
        };
        let sup = docs.supplies(day("2028-05-01"), day("2028-05-31"), None);
        assert_eq!((sup.taxable, sup.total), (d("26500.00"), d("30500.00")));
        assert_eq!(whole_percent(sup.taxable, sup.total), Some(d("87")));
        // Income booked from bank lines counts as its box does: exempt interest (5), zero-rated (4), out of scope.
        let line = |amount: &str, treatment: &str| crate::bank::Income {
            id: uuid::Uuid::nil(),
            known_on: day("2028-05-20"),
            part: 1,
            einvoice_reason: None,
            date: day("2028-05-20"),
            aed: d(amount),
            amount: d(amount),
            currency: "AED".into(),
            treatment: treatment.into(),
            unchosen: false,
            counterparty: String::new(),
            reference: String::new(),
            description: String::new(),
        };
        let income = [line("4000", "exempt"), line("1000", "zero"), line("9000", "out_of_scope")];
        let docs = Docs { income: &income, ..docs };
        let sup = docs.supplies(day("2028-05-01"), day("2028-05-31"), None);
        assert_eq!((sup.taxable, sup.total), (d("27500.00"), d("35500.00")));
    }

    /// A service for a client abroad at 100,000 less 20,000 on the document counts at 80,000 (Decree-Law Arts. 39, 54),
    /// as one with the discount on its line: with 80,000 of exempt supplies, 50% of 9,000 is 4,500. A year that ended
    /// before the rules in force keeps 100 of 180.
    #[test]
    fn a_foreign_supply_counts_net_of_the_documents_discount() {
        let mut abroad = sale("2028-01-10", "O", "100000", "00000000", None);
        abroad.doc.input.lines[0].would_be_taxable = true;
        let mut on_line = sale("2028-01-10", "O", "100000", "00000000", None);
        on_line.doc.input.lines[0].would_be_taxable = true;
        on_line.doc.input.lines[0].discount_percent = Some(d("20"));
        abroad.doc.input.adjustments =
            vec![crate::calc::Adjustment { amount: Some(d("20000")), tax_category: "O".into(), ..Default::default() }];
        for s in [abroad, on_line] {
            let sales = [s, sale("2028-01-11", "E", "80000", "00000000", None)];
            let docs = docs_of(&sales, &[], &[]);
            let sup = docs.supplies(day("2028-01-01"), day("2028-01-31"), None);
            assert_eq!((sup.taxable, sup.total), (d("80000.00"), d("160000.00")));
            let percent = whole_percent(sup.taxable, sup.total).unwrap();
            assert_eq!(round2(d("9000") * percent / d("100")), d("4500.00"));
        }
        let mut kept = sale("2027-01-10", "O", "100000", "00000000", None);
        kept.doc.input.lines[0].would_be_taxable = true;
        kept.doc.input.adjustments =
            vec![crate::calc::Adjustment { amount: Some(d("20000")), tax_category: "O".into(), ..Default::default() }];
        let sales = [kept, sale("2027-01-11", "E", "80000", "00000000", None)];
        let old = docs_of(&sales, &[], &[]).supplies(day("2027-01-01"), day("2027-01-31"), Some(day("2027-02-01")));
        assert_eq!((old.taxable, old.total), (d("100000.00"), d("180000.00")));
    }

    #[test]
    fn purchases_without_input_tax_add_nothing_to_apportion() {
        let mut zero = expense("2026-05-10", "0", "residual");
        zero.data.treatment = "zero".into();
        zero.data.net_amount = d("100000");
        let mut margin = expense("2026-05-10", "0", "residual");
        margin.data.treatment = "margin_goods".into();
        margin.data.net_amount = d("100000");
        let expenses = [zero, margin, expense("2026-05-10", "50", "residual"), expense("2026-05-10", "50", "taxable")];
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let it = docs.input_tax(day("2026-05-01"), day("2026-05-31"));
        assert_eq!((it.residual, it.net), (d("50.00"), d("1000.00")), "only the purchase with VAT");
    }

    #[test]
    fn a_year_whose_residual_tax_nets_to_nil_still_washes_up() {
        // Recovered 40% of 1,000 in one quarter; a credit note for it came back at 60% in the next.
        let cal = cal(3, "2026-01-01");
        let mut credit = expense("2026-08-10", "1000", "residual");
        credit.data.credit_note = true;
        let expenses = [
            expense("2026-05-10", "1000", "residual"),
            expense("2026-05-10", "400", "taxable"),
            expense("2026-05-10", "600", "exempt"),
            credit,
            expense("2026-08-10", "600", "taxable"),
            expense("2026-08-10", "400", "exempt"),
        ];
        let docs =
            Docs { assigned: None, invoices: vec![], expenses: &expenses, disposals: &[], capital: &[], income: &[] };
        let s = Settings { exempt_supplies: true, ..Default::default() };
        let w = annual(&s, &cal, &docs, (day("2026-04-01"), day("2027-03-31"))).expect("a wash-up");
        assert_eq!((w.input_tax.residual, w.recovered, w.adjustment), (d("0.00"), d("-200.00"), d("200.00")));
    }

    #[test]
    fn special_methods_cover_their_dates_and_changes_start_at_the_first_moved_bound() {
        let sp = |from: &str, until: Option<&str>, percent: &str| Settings {
            exempt_supplies: true,
            special: Some(Special {
                kind: "specified".into(),
                reference: "FTA-1".into(),
                percent: d(percent),
                from: from.into(),
                until: until.map(Into::into),
            }),
            ..Default::default()
        };
        let s = sp("2026-04-01", Some("2027-03-31"), "40");
        assert!(s.special_for(day("2026-01-01")).is_none());
        assert!(s.special_for(day("2026-04-01")).is_some());
        assert!(s.special_for(day("2027-04-01")).is_none());
        assert_eq!(s.special_change(&s), None);
        let renamed =
            Settings { special: s.special.clone().map(|x| Special { reference: "FTA-2".into(), ..x }), ..s.clone() };
        assert_eq!(s.special_change(&renamed), None, "a new reference changes no figure");
        assert_eq!(s.special_change(&sp("2026-04-01", None, "40")), Some(day("2027-04-01")));
        assert_eq!(s.special_change(&sp("2026-07-01", Some("2027-03-31"), "45")), Some(day("2026-04-01")));
        assert_eq!(s.special_change(&Settings::default()), Some(day("2026-04-01")));
        // A renewal for later periods keeps the approval before it for its own days: nothing changes before April 2027.
        let mut renewed = sp("2027-04-01", None, "70");
        renewed.keep_approvals(&s);
        let at = |s: &Settings, d: &str| s.special_for(day(d)).map(|x| x.percent);
        assert_eq!((at(&renewed, "2027-03-01"), at(&renewed, "2027-04-01")), (Some(d("40")), Some(d("70"))));
        assert_eq!(renewed.special_change(&s), Some(day("2027-04-01")));
        assert!(renewed.validate(None).is_ok());
        // One without an end stops the day before the next one; one from the same day replaces it.
        let mut next = sp("2028-04-01", None, "80");
        next.keep_approvals(&renewed);
        assert_eq!(
            ["2026-04-01", "2028-03-01", "2028-04-01"].map(|x| at(&next, x)),
            ["40", "70", "80"].map(|x| Some(d(x)))
        );
        assert_eq!(next.earlier_special.as_ref().unwrap()[0].until.as_deref(), Some("2028-03-31"));
        let mut replaced = sp("2026-04-01", None, "45");
        replaced.keep_approvals(&s);
        assert_eq!((replaced.earlier_special.is_none(), at(&replaced, "2026-04-01")), (true, Some(d("45"))));
        assert!(sp("2026-04-02", None, "40").validate(None).is_err(), "periods start on the 1st");
        assert!(sp("2026-04-01", None, "40.5").validate(None).is_err(), "a whole number");
        assert!(sp("2026-04-01", Some("2026-03-31"), "40").validate(None).is_err());
    }

    fn docs_of<'a>(invoices: &'a [Stored], expenses: &'a [StoredExpense], capital: &'a [CapitalAsset]) -> Docs<'a> {
        Docs { assigned: None, invoices: invoices.iter().collect(), expenses, disposals: &[], capital, income: &[] }
    }

    /// VATGIT1 2.4 "Actual use adjustment", continuing Company A: the outputs-based method gives 40M / (40M + 360M) =
    /// 10% of AED 35M residual input tax = 3.5M against 11.55M from the wash-up; the variance exceeds AED 250,000, so
    /// the first return of the next year reduces input tax by 2,950,000 + 8,050,000 = 11,000,000.
    #[test]
    fn the_fta_guide_actual_use_example() {
        let cal = cal(3, "2026-04-01");
        let quarters = [
            ("2026-05-15", "2000000", "3000000", "10000000"),
            ("2026-08-15", "3000000", "3000000", "12000000"),
            ("2026-11-15", "3000000", "3000000", "8000000"),
            ("2027-02-15", "1000000", "9000000", "5000000"),
        ];
        let expenses: Vec<StoredExpense> = quarters
            .iter()
            .flat_map(|(day, a, b, r)| {
                [expense(day, a, "taxable"), expense(day, b, "exempt"), expense(day, r, "residual")]
            })
            .collect();
        let sales = [
            sale("2026-06-10", "S", "40000000", "00000000", None),
            sale("2026-06-10", "E", "360000000", "00000000", None),
        ];
        let docs = docs_of(&sales, &expenses, &[]);
        let fy = (day("2026-04-01"), day("2027-03-31"));
        let actual = |method: &str, percent: Option<&str>| Settings {
            exempt_supplies: true,
            actual_use: vec![ActualUse {
                year_end: "2027-03-31".into(),
                method: method.into(),
                percent: percent.map(d),
            }],
            ..Default::default()
        };
        for s in [actual("outputs", None), actual("floorspace", Some("10"))] {
            let w = annual(&s, &cal, &docs, fy).unwrap();
            let a = w.actual_use.clone().unwrap();
            assert_eq!((w.recoverable, w.adjustment), (d("11550000.00"), d("-2950000.00")));
            assert_eq!(
                (a.percent, a.recoverable, a.threshold, a.adjustment),
                (Some(d("10")), d("3500000.00"), d("250000.00"), d("-8050000.00"))
            );
            assert_eq!(w.total(), d("-11000000.00"));
            let f = for_return(&s, &cal, &docs, day("2027-04-01"), day("2027-06-30")).unwrap();
            assert_eq!(f.adjustment, d("-11000000.00"), "box 9's adjustment column");
            // The ledger books both on the first day of the next tax year: the year's 7260 ends at 35M - 3.5M.
            let lost: Decimal = postings(&s, &cal, &docs, day("2027-04-01"))
                .iter()
                .flat_map(|p| &p.lines)
                .filter(|l| l.account == acct::VAT_NOT_RECOVERED)
                .map(|l| l.debit - l.credit)
                .sum();
            assert_eq!(lost, d("31500000.00"));
        }
        // An approved alternative method is based on actual use: no adjustment (VATGIT1 2.4).
        let alt = Settings {
            special: Some(Special {
                kind: "alternative".into(),
                reference: "FTA-1".into(),
                percent: d("10"),
                from: "2026-04-01".into(),
                until: None,
            }),
            ..actual("floorspace", Some("10"))
        };
        assert!(annual(&alt, &cal, &docs, fy).is_none());
    }

    /// VATGIT1's table: an adjustment only when the variance exceeds AED 250,000, either way.
    #[test]
    fn actual_use_threshold() {
        let cal = cal(1, "2026-01-01");
        // Residual 10M at 9% = 900,000 by the standard method.
        let expenses = [
            expense("2026-03-10", "9", "taxable"),
            expense("2026-03-10", "91", "exempt"),
            expense("2026-03-10", "10000000", "residual"),
        ];
        let docs = docs_of(&[], &expenses, &[]);
        let year = (day("2026-01-01"), day("2026-12-31"));
        let at = |percent: &str| {
            let s = Settings {
                actual_use: vec![ActualUse {
                    year_end: "2026-12-31".into(),
                    method: "floorspace".into(),
                    percent: Some(d(percent)),
                }],
                ..Default::default()
            };
            annual(&s, &cal, &docs, year).unwrap().actual_use.unwrap().adjustment
        };
        assert_eq!(at("5"), d("-400000.00"), "900,000 against 500,000");
        assert_eq!(at("7"), d("0.00"), "900,000 against 700,000");
        assert_eq!(at("12"), d("300000.00"), "900,000 against 1,200,000");
        assert_eq!(at("8"), d("0.00"), "900,000 against 800,000");
        // 25M at 4% = 1M; at 5% = 1.25M: exactly AED 250,000 does not exceed it.
        let expenses = [
            expense("2026-03-10", "4", "taxable"),
            expense("2026-03-10", "96", "exempt"),
            expense("2026-03-10", "25000000", "residual"),
        ];
        let docs = docs_of(&[], &expenses, &[]);
        let s = Settings {
            actual_use: vec![ActualUse {
                year_end: "2026-06-30".into(),
                method: "sectoral".into(),
                percent: Some(d("5")),
            }],
            year_ends: vec![YearEnd { date: "2026-06-30".into(), reason: "tax_group_joined".into() }],
            ..Default::default()
        };
        // A six-month tax year: the threshold is half (Art. 55(12)), so 250,000 exceeds it.
        let w = annual(&s, &cal, &docs, tax_year(&s, &cal, day("2026-03-10"))).unwrap();
        let a = w.actual_use.unwrap();
        assert_eq!((w.year_end.as_str(), a.threshold, a.adjustment), ("2026-06-30", d("125000.00"), d("250000.00")));
        for (base, expected) in [("12500000", "0"), ("12500001", "125000.01")] {
            let costs = [
                expense("2026-03-10", "4", "taxable"),
                expense("2026-03-10", "96", "exempt"),
                expense("2026-03-10", base, "residual"),
            ];
            let docs = docs_of(&[], &costs, &[]);
            assert_eq!(
                annual(&s, &cal, &docs, tax_year(&s, &cal, day("2026-03-10"))).unwrap().actual_use.unwrap().adjustment,
                d(expected)
            );
        }
        let full = Settings {
            year_ends: vec![],
            actual_use: vec![ActualUse { year_end: "2026-12-31".into(), ..s.actual_use[0].clone() }],
            ..s
        };
        assert_eq!(annual(&full, &cal, &docs, year).unwrap().actual_use.unwrap().adjustment, d("0.00"));
    }

    #[test]
    fn first_use_after_the_disposal_is_refused() {
        let c = CapitalScheme {
            first_use: Some("2026-06-01".into()),
            disposal: Some("exempt".into()),
            ..Default::default()
        };
        let check = |disposed: &str| {
            let mut e = Errors::default();
            c.validate(&mut e, Some(day("2026-01-10")), Some("taxable"), Some(disposed));
            e.0
        };
        assert_eq!(check("2026-05-20"), [("capital_scheme.first_use".to_string(), "out_of_range")]);
        assert!(check("2026-06-01").is_empty());
    }

    /// Early year ends stored in any order: the latest one before the day starts its year, the earliest on or after
    /// it ends the year.
    #[test]
    fn year_ends_in_any_order() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let end = |date: &str| YearEnd { date: date.into(), reason: "fta".into() };
        for year_ends in [vec![end("2026-06-30"), end("2026-09-30")], vec![end("2026-09-30"), end("2026-06-30")]] {
            let s = Settings { year_ends, ..Default::default() };
            assert_eq!(tax_year(&s, &q, day("2026-05-01")), (day("2026-04-01"), day("2026-06-30")));
            assert_eq!(tax_year(&s, &q, day("2026-08-01")), (day("2026-07-01"), day("2026-09-30")));
            assert_eq!(tax_year(&s, &q, day("2026-11-15")), (day("2026-10-01"), day("2027-03-31")));
        }
    }

    #[test]
    fn year_ends_cut_the_tax_year_and_move_the_wash_up() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let ends = |reason: &str| Settings {
            year_ends: vec![YearEnd { date: "2026-09-30".into(), reason: reason.into() }],
            ..Default::default()
        };
        let s = ends("tax_group_left");
        assert_eq!(tax_year(&s, &q, day("2026-05-01")), (day("2026-04-01"), day("2026-09-30")));
        assert_eq!(tax_year(&s, &q, day("2026-09-30")), (day("2026-04-01"), day("2026-09-30")));
        assert_eq!(tax_year(&s, &q, day("2026-10-01")), (day("2026-10-01"), day("2027-03-31")));
        assert_eq!(tax_year(&s, &q, day("2027-04-01")), (day("2027-04-01"), day("2028-03-31")));
        // Its wash-up: in the first period of the next tax year.
        assert_eq!(
            year_reported_in(&s, &q, day("2026-10-01"), day("2026-12-31")),
            Some((day("2026-04-01"), day("2026-09-30")))
        );
        assert_eq!(year_reported_in(&s, &q, day("2026-07-01"), day("2026-09-30")), None);
        // Deregistration: no next year, the final return carries it.
        let s = ends("deregistration");
        assert_eq!(
            year_reported_in(&s, &q, day("2026-07-01"), day("2026-09-30")),
            Some((day("2026-04-01"), day("2026-09-30")))
        );
        assert_eq!(reported_on(&s, &q, day("2026-09-30")), day("2026-09-30"));
        // A year end that is not a VAT period end, or an actual use that is not for a tax year, is refused.
        let bad = Settings {
            year_ends: vec![YearEnd { date: "2026-08-31".into(), reason: "fta".into() }],
            actual_use: vec![ActualUse { year_end: "2026-12-31".into(), method: "floorspace".into(), percent: None }],
            ..Default::default()
        };
        let Err(AppError::Validation(fields)) = bad.validate(Some(&q)) else { panic!("refused") };
        let fields: Vec<(&str, &str)> = fields.iter().map(|(f, c)| (f.as_str(), *c)).collect();
        assert_eq!(
            fields,
            [
                ("year_ends.0.date", "not_period_end"),
                ("actual_use.0.year_end", "not_year_end"),
                ("actual_use.0.percent", "required")
            ]
        );
        // Changes reach the period that reports them.
        let s = ends("tax_group_joined");
        assert_eq!(s.first_change(&Settings::default(), Some(&q)), Some((day("2026-10-01"), "year_ends")));
        let with_use = Settings {
            actual_use: vec![ActualUse { year_end: "2026-09-30".into(), method: "outputs".into(), percent: None }],
            ..s.clone()
        };
        assert_eq!(with_use.first_change(&s, Some(&q)), Some((day("2026-10-01"), "actual_use")));
        assert_eq!(
            ends("deregistration").first_change(&Settings::default(), Some(&q)),
            Some((day("2026-07-01"), "year_ends"))
        );
    }

    fn asset(
        id: uuid::Uuid,
        scheme: CapitalScheme,
        first_use: &str,
        w: &str,
        attribution: Option<&str>,
    ) -> CapitalAsset {
        CapitalAsset {
            id,
            name: "Tower".into(),
            scheme,
            acquired: day(first_use),
            first_use: day(first_use),
            input_tax: d(w),
            purchase: None,
            attribution: attribution.map(Into::into),
            disposed: None,
            returned: None,
            in_group: None,
        }
    }

    /// Art. 58(13): a building (W 1,000,000, X 100%) let as housing (exempt) from year 3 goes with the business on 30
    /// September 2029 (year 4, cut there). The seller adjusts years 3 and 4 (-100,000 each, year 4 in the transfer's
    /// return), the buyer years 5 to 10 with the seller's W and X (-600,000): -800,000 together, as if the seller had
    /// kept it, and nothing is deemed. A member joining a tax group passes it the same way and takes it back after.
    #[test]
    fn capital_assets_go_with_a_business_or_into_a_tax_group() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let id = uuid::Uuid::now_v7();
        let exempt_from = |year: u32| vec![CapitalUse { year, attribution: "exempt".into() }];
        let rows = |s: &Settings, a: &CapitalAsset| -> Vec<(Date, u32, Decimal)> {
            capital_adjustments(s, &q, &docs_of(&[], &[], std::slice::from_ref(a)), |_| true)
                .into_iter()
                .map(|(on, c)| (on, c.year, c.adjustment))
                .collect()
        };
        let year_end = |date: &str, reason: &str| YearEnd { date: date.into(), reason: reason.into() };
        let seller = Settings { year_ends: vec![year_end("2029-09-30", "business_transfer")], ..Default::default() };
        let sold = CapitalScheme {
            building: true,
            uses: exempt_from(3),
            transferred: Some("2029-09-30".into()),
            ..Default::default()
        };
        let a = asset(id, sold, "2026-05-10", "1000000", Some("taxable"));
        assert_eq!(
            rows(&seller, &a),
            [
                (day("2028-04-01"), 2, d("0.00")),
                (day("2029-04-01"), 3, d("-100000.00")),
                (day("2029-09-30"), 4, d("-100000.00")),
            ]
        );
        // The buyer continues from year 5, which starts the day after the transfer.
        let received = CapitalScheme {
            building: true,
            input_tax: Some(d("1000000")),
            initial_percent: Some(d("100")),
            uses: exempt_from(5),
            continues: Some(5),
            ..Default::default()
        };
        let b = asset(id, received, "2029-10-01", "1000000", None);
        let buyer = rows(&Settings::default(), &b);
        assert_eq!(buyer.iter().map(|r| r.1).collect::<Vec<_>>(), [5, 6, 7, 8, 9, 10]);
        assert_eq!(buyer[0].0, day("2030-04-01"), "the buyer's first return of its next tax year");
        let total: Decimal = rows(&seller, &a).iter().chain(&buyer).map(|r| r.2).sum();
        let kept = CapitalScheme { building: true, uses: exempt_from(3), ..Default::default() };
        let alone: Decimal = rows(&Settings::default(), &asset(id, kept, "2026-05-10", "1000000", Some("taxable")))
            .iter()
            .map(|r| r.2)
            .sum();
        assert_eq!((total, alone), (d("-800000.00"), d("-800000.00")));

        // Joining a tax group on 1 October 2027: the member adjusts year 2 (to 30 September 2027) in its last return;
        // the group the years until it leaves on 30 September 2029; the member again from year 6.
        let member = Settings {
            year_ends: vec![year_end("2027-09-30", "tax_group_joined"), year_end("2029-09-30", "tax_group_left")],
            ..Default::default()
        };
        let own = CapitalScheme { building: true, uses: exempt_from(2), ..Default::default() };
        let got = rows(&member, &asset(id, own.clone(), "2026-05-10", "1000000", Some("taxable")));
        assert_eq!(got.iter().map(|r| r.1).collect::<Vec<_>>(), [2, 6, 7, 8, 9, 10]);
        assert_eq!(got[..2], [(day("2027-09-30"), 2, d("-100000.00")), (day("2030-04-01"), 6, d("-100000.00"))]);
        // A VAT group registered here (`membership`) cuts the same way. Its return adjusts the years in between and the
        // one ending as the member leaves, in that day's return; never those before or after: the two add up to keeping
        // it alone.
        let registered = Settings { membership: member.year_ends.clone(), ..Default::default() };
        let mine = asset(id, own.clone(), "2026-05-10", "1000000", Some("taxable"));
        assert_eq!(rows(&registered, &mine), got);
        let groups = CapitalAsset { in_group: Some(member.year_ends.clone()), ..mine };
        let theirs = rows(&Settings::default(), &groups);
        assert_eq!(
            theirs,
            [
                (day("2028-04-01"), 3, d("-100000.00")),
                (day("2029-04-01"), 4, d("-100000.00")),
                (day("2029-09-30"), 5, d("-100000.00")),
            ]
        );
        let kept = rows(&Settings::default(), &asset(id, own, "2026-05-10", "1000000", Some("taxable")));
        let sum = |r: &[(Date, u32, Decimal)]| r.iter().map(|x| x.2).sum::<Decimal>();
        assert_eq!(sum(&got) + sum(&theirs), sum(&kept));
    }

    /// Art. 55(4)(c): a member leaves its VAT group on 30 September 2026, mid tax year (April to March): its purchases of
    /// April to September were the group's, washed up by the group: its own first return (October) reports no wash-up
    /// of that year, and its books post none. Here the group ends with it (its representative leaves too: the group is
    /// deregistered, Art. 11(1)(d), 55(4)(a)): the group's final return reports the wash-up on its last day, not the
    /// representative's own October return, which has no other members' purchases.
    /// A company's tax years and VAT period parts follow its runs of days in VAT groups (`vat_group::Membership`), one or
    /// several (restored, or in a group again): each run's days are a group's years, a period joined or left within on a
    /// day the FTA set is two parts, each at its own percentage.
    #[test]
    fn a_companys_years_and_periods_follow_its_runs_in_groups() {
        let q = cal(3, "2025-01-01");
        let of = |days: Vec<(Date, Date)>| Settings {
            exempt_supplies: true,
            membership: crate::vat_group::Membership { days, others: vec![] }.year_ends(),
            ..Default::default()
        };
        // In from 1 July 2025 to 30 September, and again from 1 January 2026.
        let s = of(vec![(day("2025-07-01"), day("2025-09-30")), (day("2026-01-01"), Date::MAX)]);
        assert_eq!(tax_year(&s, &q, day("2025-11-01")), (day("2025-10-01"), day("2025-12-31")));
        let years = [("2025-04-01", false), ("2025-07-01", true), ("2025-10-01", false), ("2026-01-01", true)];
        for (start, group) in years {
            assert_eq!(s.group_year(tax_year(&s, &q, day(start))), group, "{start}");
        }
        // Left on 15 November: its own days of Q4 are apportioned alone, 0% of its 100 exempt (not the quarter's 50%).
        let s = of(vec![(day("2026-07-01"), day("2026-11-15"))]);
        let part = |d: &str| {
            let p = period_part(&s, &q, day(d));
            (p.start, p.end)
        };
        assert_eq!(part("2026-10-05"), (day("2026-10-01"), day("2026-11-15")));
        assert_eq!(part("2026-12-05"), (day("2026-11-16"), day("2026-12-31")));
        assert_eq!(part("2027-02-01"), (day("2027-01-01"), day("2027-03-31")));
        let expenses = [
            expense("2026-10-05", "100", "taxable"),
            expense("2026-11-20", "100", "exempt"),
            expense("2026-12-05", "100", "residual"),
        ];
        let docs = docs_of(&[], &expenses, &[]);
        let moved = postings(&s, &q, &docs, day("2027-01-01"));
        let lost: Vec<(Date, String)> = moved.iter().map(|p| (p.date, p.memo.clone())).collect();
        assert_eq!(lost, [(day("2026-12-31"), "Residual input VAT not recovered (0%)".to_string())]);
        assert_eq!(residual_bills(&s, &q, &docs, &BTreeMap::new()).recovered[&expenses[2].id], (d("0"), d("0")));
    }

    #[test]
    fn a_member_leaving_its_group_leaves_that_years_wash_up_to_the_group() {
        let q = cal(3, "2026-01-01");
        // April to June 100% of 100, July to September 0% of 300; the year 50% of 400: 100 more.
        let expenses = [
            expense("2026-04-10", "100", "taxable"),
            expense("2026-05-10", "100", "residual"),
            expense("2026-07-10", "100", "exempt"),
            expense("2026-08-10", "300", "residual"),
        ];
        let docs = docs_of(&[], &expenses, &[]);
        let cuts = vec![
            YearEnd { date: "2026-03-31".into(), reason: "tax_group_joined".into() },
            YearEnd { date: "2026-09-30".into(), reason: "tax_group_left".into() },
        ];
        let own = Settings { exempt_supplies: true, membership: cuts, ..Default::default() };
        let group = Settings { as_group: true, ..own.clone() };
        let washed = |s: &Settings, start: &str, end: &str| {
            for_return(s, &q, &docs, day(start), day(end)).and_then(|f| f.annual).map(|a| a.adjustment)
        };
        assert_eq!(washed(&group, "2026-07-01", "2026-09-30"), Some(d("100.00")), "the group's final return");
        assert_eq!(washed(&group, "2026-10-01", "2026-12-31"), None);
        assert_eq!(washed(&own, "2026-10-01", "2026-12-31"), None, "neither member's own return");
        let shared = group_adjustments(&group, &q, &docs, day("2026-07-01"), day("2026-09-30"));
        let washup = shared.iter().filter(|a| !a.capital);
        assert!(washup.clone().all(|a| a.on == day("2026-09-30")));
        assert_eq!(washup.map(|a| a.amount).sum::<Decimal>(), d("100.00"));
        let annual = |p: &Posting| p.memo.starts_with("Input VAT annual adjustment");
        let posted = postings(&own, &q, &docs, day("2027-06-30")).iter().filter(|p| annual(p)).count();
        assert_eq!(posted, 0, "its books post the group's share instead");
    }

    /// Review fixes for Art. 58(13): a transfer is for good, even when the company later joins and leaves a tax group;
    /// a transfer partway through a year counts that year's use only up to it; and a disposal made before a later
    /// tax-group change keeps its years settled in the disposal's return.
    #[test]
    fn transfers_and_disposals_outlast_tax_group_changes() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let id = uuid::Uuid::now_v7();
        let year_end = |date: &str, reason: &str| YearEnd { date: date.into(), reason: reason.into() };
        let group = Settings {
            year_ends: vec![year_end("2028-09-30", "tax_group_joined"), year_end("2029-09-30", "tax_group_left")],
            ..Default::default()
        };
        // Transferred on 30 June 2027 (year 2): nothing after it, the group's leaving included.
        let gone = CapitalScheme {
            building: true,
            uses: vec![CapitalUse { year: 2, attribution: "exempt".into() }],
            transferred: Some("2027-06-30".into()),
            ..Default::default()
        };
        let a = asset(id, gone, "2026-05-10", "1000000", Some("taxable"));
        let got = capital_adjustments(&group, &q, &docs_of(&[], &[], std::slice::from_ref(&a)), |_| true);
        assert_eq!(got.iter().map(|r| (r.0, r.1.year)).collect::<Vec<_>>(), [(day("2027-06-30"), 2)]);
        assert_eq!(got[0].1.year_end, "2027-06-30");

        // Used for both and transferred on 15 August 2027: the year's percentage stops there (75%, not the 50% the
        // whole year would give with the November purchases).
        let expenses = [
            expense("2027-05-10", "300", "taxable"),
            expense("2027-05-10", "100", "exempt"),
            expense("2027-11-10", "100", "taxable"),
            expense("2027-11-10", "500", "exempt"),
        ];
        let both = CapitalScheme {
            initial_percent: Some(d("60")),
            transferred: Some("2027-08-15".into()),
            ..Default::default()
        };
        let b = asset(id, both, "2026-05-10", "500000", Some("residual"));
        let got =
            capital_adjustments(&Settings::default(), &q, &docs_of(&[], &expenses, std::slice::from_ref(&b)), |_| true);
        let last = &got.last().unwrap().1;
        assert_eq!((last.year, last.year_end.as_str(), last.percent), (2, "2027-08-15", d("75")));

        // Sold (exempt) in year 3, then the company joins a tax group in year 5: years 4 to 10 stay in the sale's return.
        let sold = CapitalScheme { building: true, disposal: Some("exempt".into()), ..Default::default() };
        let c = CapitalAsset {
            disposed: Some(day("2028-06-15")),
            ..asset(id, sold, "2026-05-10", "1000000", Some("taxable"))
        };
        let later = Settings { year_ends: vec![year_end("2030-09-30", "tax_group_joined")], ..Default::default() };
        let got = capital_adjustments(&later, &q, &docs_of(&[], &[], std::slice::from_ref(&c)), |_| true);
        let deemed: Vec<u32> = got.iter().filter(|r| r.1.after_disposal).map(|r| r.1.year).collect();
        assert_eq!(deemed, [4, 5, 6, 7, 8, 9, 10]);
        assert!(got.iter().filter(|r| r.1.after_disposal).all(|r| r.0 == day("2028-06-15")));
    }

    /// A building (W 1,000,000, X 100%) let as housing from year 3 and sold exempt on 20 May 2026 (year 4): years 5 to
    /// 10 are settled in the sale's return (-600,000). A credit note on 10 August 2026 takes the sale back: those rows
    /// stay on 20 May, their reversal (+600,000) is reported on 10 August, and years 4 to 10 are adjusted as they end.
    #[test]
    fn a_sale_taken_back_reverses_its_deemed_years() {
        let q = cal(3, "2023-04-01");
        let id = uuid::Uuid::now_v7();
        let scheme = CapitalScheme {
            building: true,
            uses: vec![CapitalUse { year: 3, attribution: "exempt".into() }],
            ..Default::default()
        };
        let back = CapitalAsset {
            returned: Some((day("2026-05-20"), day("2026-08-10"), "exempt".into())),
            ..asset(id, scheme, "2023-05-10", "1000000", Some("taxable"))
        };
        let got =
            capital_adjustments(&Settings::default(), &q, &docs_of(&[], &[], std::slice::from_ref(&back)), |_| true);
        let on = |d: &str| got.iter().filter(|r| r.0 == day(d)).map(|r| r.1.adjustment).sum::<Decimal>();
        assert_eq!((on("2026-05-20"), on("2026-08-10")), (d("-600000"), d("600000")));
        let reversed: Vec<u32> = got.iter().filter(|r| r.1.reversal).map(|r| r.1.year).collect();
        assert_eq!(reversed, [5, 6, 7, 8, 9, 10]);
        let normal: Vec<(u32, Decimal)> =
            got.iter().filter(|r| !r.1.after_disposal).map(|r| (r.1.year, r.1.adjustment)).collect();
        assert_eq!(normal.len(), 9, "years 2 to 10 as they end: {normal:?}");
        assert!(got.iter().filter(|r| !r.1.after_disposal && r.1.year >= 4).all(|r| r.0 > day("2026-08-10")));
    }

    #[test]
    fn transfers_are_checked() {
        let check = |c: CapitalScheme, purchase: Option<&str>, disposed: Option<&str>| {
            let mut e = Errors::default();
            c.validate(&mut e, Some(day("2026-01-10")), purchase, disposed);
            e.0.into_iter().map(|(f, code)| format!("{f}: {code}")).collect::<Vec<_>>()
        };
        let togc = CapitalScheme { transferred: Some("2026-05-20".into()), ..Default::default() };
        assert!(check(togc.clone(), Some("taxable"), Some("2026-05-20")).is_empty(), "no disposal treatment");
        assert_eq!(check(togc, Some("taxable"), Some("2026-05-19")), ["capital_scheme.transferred: out_of_range"]);
        // A received asset takes W and X from the previous owner, never from its own purchase.
        let received = CapitalScheme { continues: Some(5), ..Default::default() };
        assert_eq!(
            check(received, Some("taxable"), None),
            ["capital_scheme.input_tax: required", "capital_scheme.initial_percent: required"]
        );
        let late = CapitalScheme {
            continues: Some(6),
            input_tax: Some(d("1")),
            initial_percent: Some(d("100")),
            ..Default::default()
        };
        assert_eq!(check(late, None, None), ["capital_scheme.continues: out_of_range"], "5 years for other assets");
    }

    /// Art. 58(8)-(11): R - Z = W / 10 (building) × (Q - X). A commercial building (X = 100%) let as housing (exempt)
    /// from year 3 gives back a tenth of its VAT a year; sold (exempt) in year 6, the four years left are settled in
    /// the sale's period (58(12), (15)).
    #[test]
    fn capital_assets_scheme() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let s = Settings::default();
        let id = uuid::Uuid::now_v7();
        let building = CapitalScheme {
            building: true,
            uses: vec![CapitalUse { year: 3, attribution: "exempt".into() }],
            ..Default::default()
        };
        let mut a = asset(id, building, "2026-05-10", "1000000", Some("taxable"));
        let rows =
            |a: &CapitalAsset| capital_adjustments(&s, &q, &docs_of(&[], &[], std::slice::from_ref(a)), |_| true);
        let got = rows(&a);
        assert_eq!(got.len(), 9, "years 2 to 10");
        let first: Vec<(Date, u32, &str, Decimal, Decimal, Decimal)> = got
            .iter()
            .take(3)
            .map(|(on, c)| (*on, c.year, c.year_start.as_str(), c.initial_percent, c.percent, c.adjustment))
            .collect();
        assert_eq!(
            first,
            [
                (day("2028-04-01"), 2, "2027-04-01", d("100"), d("100"), d("0.00")),
                (day("2029-04-01"), 3, "2028-04-01", d("100"), d("0"), d("-100000.00")),
                (day("2030-04-01"), 4, "2029-04-01", d("100"), d("0"), d("-100000.00")),
            ]
        );
        a.disposed = Some(day("2032-06-15")); // year 7 (April 2032 - March 2033)
        a.scheme.disposal = Some("exempt".into());
        let got = rows(&a);
        let in_sale_period: Decimal =
            got.iter().filter(|(on, _)| *on == day("2032-06-15")).map(|(_, c)| c.adjustment).sum();
        assert_eq!(in_sale_period, d("-300000.00"), "years 8 to 10, deemed exempt");
        assert!(got.iter().filter(|(_, c)| c.after_disposal).all(|(_, c)| c.year >= 8));
        assert_eq!(got.iter().find(|(_, c)| c.year == 7).unwrap().0, day("2033-04-01"), "the sale's year itself");

        // Another asset (5 years) entered by hand: W 500,000, 40% recovered in year 1, used only for taxable supplies
        // from year 2: R - Z = 500,000 / 5 × (100% - 40%) = 60,000 more input tax a year.
        let manual = CapitalScheme {
            initial_percent: Some(d("40")),
            input_tax: Some(d("500000")),
            uses: vec![CapitalUse { year: 2, attribution: "taxable".into() }],
            ..Default::default()
        };
        let m = asset(id, manual, "2026-05-10", "500000", None);
        let got: Vec<Decimal> = rows(&m).iter().map(|(_, c)| c.adjustment).collect();
        assert_eq!(got, [d("60000.00"); 4]);

        // Used for both: X is year 1's percentage as recorded, Q each year's wash-up percentage, read from that
        // year's purchases only.
        let expenses = [expense("2027-06-10", "100", "taxable"), expense("2027-06-10", "300", "exempt")];
        let recorded = CapitalScheme { initial_percent: Some(d("75")), ..Default::default() };
        let both = asset(id, recorded, "2026-05-10", "500000", Some("residual"));
        let year2 = |on: Date| on == day("2028-04-01");
        let c = capital_adjustments(&s, &q, &docs_of(&[], &expenses, std::slice::from_ref(&both)), year2);
        assert_eq!(c.len(), 1, "only the year reported");
        assert_eq!((c[0].1.initial_percent, c[0].1.percent, c[0].1.adjustment), (d("75"), d("25"), d("-50000.00")));

        // The return of the first period of the next tax year carries it, the ledger books it that day.
        let docs = docs_of(&[], &[], std::slice::from_ref(&a));
        let f = for_return(&s, &q, &docs, day("2029-04-01"), day("2029-06-30")).unwrap();
        assert_eq!((f.capital_assets.len(), f.adjustment), (1, d("-100000.00")));
        let p = postings(&s, &q, &docs, day("2029-04-01"));
        assert_eq!(p.len(), 1, "year 3 only: year 2 is nil, year 4 not over");
        assert_eq!(
            (p[0].date, p[0].lines[0].account.as_str(), p[0].lines[0].debit),
            (day("2029-04-01"), acct::VAT_NOT_RECOVERED, d("100000.00"))
        );
    }

    /// Deferred until verified from 5 January 2027 to `until`.
    fn deferred(until: Option<&str>) -> crate::expenses::Deferral {
        crate::expenses::Deferral { from: day("2027-01-05"), until: until.map(day), amount: None, credits: Vec::new() }
    }

    /// A purchase deferred until verified (FTA Decision 13/2026) on the day its year's wash-up is reported: its share of
    /// the wash-up waits with it and is reported, and booked, on its release, also in a later return and by a group.
    #[test]
    fn a_deferred_purchases_wash_up_share_follows_its_release() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let s = Settings { exempt_supplies: true, ..Default::default() };
        // October 75% (300 of 400), January 50%, the year 67% (400 of 600): the residual 1,000 of January recovered 500,
        // the wash-up 170 more.
        let mixed = expense("2027-01-05", "1000", "residual");
        let expenses = |until: Option<&str>| {
            let mut m = mixed.clone();
            m.deferral = Some(deferred(until));
            vec![
                expense("2026-10-05", "300", "taxable"),
                expense("2026-10-05", "100", "exempt"),
                expense("2027-01-05", "100", "taxable"),
                expense("2027-01-05", "100", "exempt"),
                m,
            ]
        };
        let ret = |list: &[StoredExpense], start: &str, end: &str| {
            for_return(&s, &q, &docs_of(&[], list, &[]), day(start), day(end)).map(|f| (f.adjustment, f.released))
        };
        // Released on 10 July: the April return claims nothing of it, the July one its 170.
        let later = expenses(Some("2027-07-10"));
        let april = for_return(&s, &q, &docs_of(&[], &later, &[]), day("2027-04-01"), day("2027-06-30")).unwrap();
        let annual = april.annual.as_ref().unwrap();
        assert_eq!((annual.adjustment, annual.deferred, april.adjustment), (d("170.00"), d("170.00"), d("0.00")));
        assert_eq!(ret(&later, "2027-07-01", "2027-09-30"), Some((d("170.00"), d("170.00"))));
        let booked = |list: &[StoredExpense]| -> Vec<(Date, Decimal)> {
            let p = postings(&s, &q, &docs_of(&[], list, &[]), day("2027-12-31"));
            let input = |p: &Posting| {
                p.lines
                    .iter()
                    .map(|l| if l.account == acct::VAT_INPUT { l.debit - l.credit } else { Decimal::ZERO })
                    .sum()
            };
            p.iter().filter(|p| p.memo.contains("annual adjustment")).map(|p| (p.date, input(p))).collect()
        };
        assert_eq!(
            booked(&later),
            [(day("2027-04-01"), d("170.00")), (day("2027-04-01"), d("-170.00")), (day("2027-07-10"), d("170.00"))]
        );
        // Released within the April return: deferred on 1 April and released in it, so it claims the 170.
        assert_eq!(ret(&expenses(Some("2027-05-10")), "2027-04-01", "2027-06-30"), Some((d("170.00"), d("170.00"))));
        // Released on 1 April itself (verified before the period): never deferred; never released: waits.
        assert_eq!(ret(&expenses(Some("2027-04-01")), "2027-04-01", "2027-06-30"), Some((d("170.00"), d("0.00"))));
        assert_eq!(ret(&expenses(None), "2027-04-01", "2027-06-30"), Some((d("0.00"), d("0.00"))));
        // A group reports the share by the purchase on its release day.
        let shared = |list: &[StoredExpense], start: &str, end: &str| -> Vec<(Date, Decimal)> {
            let g = group_adjustments(&s, &q, &docs_of(&[], list, &[]), day(start), day(end));
            g.iter().filter(|a| !a.amount.is_zero()).map(|a| (a.on, a.amount)).collect()
        };
        assert_eq!(shared(&later, "2027-04-01", "2027-06-30"), []);
        assert_eq!(shared(&later, "2027-07-01", "2027-09-30"), [(day("2027-07-10"), d("170.00"))]);
        assert_eq!(
            shared(&expenses(Some("2027-04-01")), "2027-04-01", "2027-06-30"),
            [(day("2027-04-01"), d("170.00"))]
        );
    }

    /// Only the input tax the supplier charged waits for its checks: a purchase with supplier VAT and reverse-charge VAT
    /// both used for both defers only the supplier's part of its wash-up share (October 100% taxable; January 50%,
    /// the year 75%: 500 more of its 2,000, 250 of them the supplier's).
    #[test]
    fn a_deferred_wash_up_share_keeps_the_reverse_charge_part() {
        let q = cal(3, "2026-01-01");
        let s = Settings { exempt_supplies: true, ..Default::default() };
        let line = |treatment: &str| crate::expenses::PurchaseLine {
            net_amount: d("20000"),
            vat_amount: d("1000"),
            treatment: treatment.into(),
            attribution: "residual".into(),
            ..Default::default()
        };
        let mut mixed = expense("2027-01-05", "2000", "residual");
        mixed.data.lines = vec![line("standard"), line("reverse_charge")];
        mixed.deferral = Some(deferred(None));
        let list = [
            expense("2026-10-05", "100", "taxable"),
            expense("2027-01-05", "50", "taxable"),
            expense("2027-01-05", "50", "exempt"),
            mixed,
        ];
        let docs = docs_of(&[], &list, &[]);
        let f = for_return(&s, &q, &docs, day("2027-04-01"), day("2027-06-30")).unwrap();
        let w = f.annual.as_ref().unwrap();
        assert_eq!((w.adjustment, w.deferred, f.adjustment), (d("500.00"), d("250.00"), d("250.00")));
        // A group reports the same by purchase.
        let shared = group_adjustments(&s, &q, &docs, day("2027-04-01"), day("2027-06-30"));
        assert_eq!(shared.iter().map(|a| a.amount).sum::<Decimal>(), d("250.00"), "{shared:?}");
    }

    /// A member's books post the group's adjustments of a tax year the group's approved return washes up, never their
    /// own as well, whatever day their share is reported on: here the member's only residual purchase was still
    /// deferred on 1 April and its share is reported on its release, 10 May (the group's adjustments of 1 April have
    /// none of its purchases). The same with no group adjustment at all (an approved alternative method). After it
    /// leaves on a day the FTA set, its own year from the day after is its own.
    #[test]
    fn a_members_books_post_the_groups_wash_up_once() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let s = Settings { exempt_supplies: true, ..Default::default() };
        let mut mixed = expense("2027-01-05", "1000", "residual");
        mixed.deferral = Some(deferred(Some("2027-05-10")));
        let list = vec![
            expense("2026-10-05", "300", "taxable"),
            expense("2026-10-05", "100", "exempt"),
            expense("2027-01-05", "100", "taxable"),
            expense("2027-01-05", "100", "exempt"),
            mixed,
        ];
        let docs = docs_of(&[], &list, &[]);
        let (start, end) = (day("2027-04-01"), day("2027-06-30"));
        let shared = group_adjustments(&Settings { as_group: true, ..s.clone() }, &q, &docs, start, end);
        let annual = |r: &Residual| -> Vec<(Date, Decimal)> {
            let books = postings_net_of_assets(
                &s,
                &q,
                &docs,
                day("2027-12-31"),
                PostingBasis::Accrual(&BTreeMap::new()),
                r,
                false,
            );
            let input = |p: &Posting| -> Decimal {
                p.lines.iter().filter(|l| l.account == acct::VAT_INPUT).map(|l| l.debit - l.credit).sum()
            };
            books.iter().filter(|p| p.memo.contains("annual adjustment")).map(|p| (p.date, input(p))).collect()
        };
        let approved = Residual { adjustments: shared, windows: vec![(start, end)], ..Default::default() };
        assert_eq!(annual(&approved), [(day("2027-05-10"), d("170.00"))]);
        let alternative = Residual { windows: vec![(start, end)], ..Default::default() };
        assert_eq!(annual(&alternative), []);
        // Not approved yet: its own figures, deferred and released on their days.
        let own: Decimal = annual(&Residual::default()).iter().map(|x| x.1).sum();
        assert_eq!(own, d("170.00"));

        // Left on 15 August 2026: September at 50% (100 taxable, 100 exempt, 1,000 residual), the year from 16 August
        // 75% with January's 200 taxable: 250 more, reported and booked on 1 April 2027.
        let cuts = vec![
            YearEnd { date: "2025-03-31".into(), reason: "tax_group_joined".into() },
            YearEnd { date: "2026-08-15".into(), reason: "tax_group_left".into() },
        ];
        let left = Settings { membership: cuts, ..s.clone() };
        let after = [
            expense("2026-09-10", "100", "taxable"),
            expense("2026-09-10", "100", "exempt"),
            expense("2026-09-12", "1000", "residual"),
            expense("2027-01-10", "200", "taxable"),
        ];
        let docs = docs_of(&[], &after, &[]);
        let f = for_return(&left, &q, &docs, start, end).unwrap();
        assert_eq!(f.annual.as_ref().map(|a| (a.year_start.as_str(), a.adjustment)), Some(("2026-08-16", d("250.00"))));
        let books = postings_net_of_assets(
            &left,
            &q,
            &docs,
            day("2027-12-31"),
            PostingBasis::Accrual(&BTreeMap::new()),
            &Residual::default(),
            false,
        );
        let posted: Vec<Date> = books.iter().filter(|p| p.memo.contains("annual adjustment")).map(|p| p.date).collect();
        assert_eq!(posted, [start]);
    }

    /// A VAT group's wash-up shared over its members' purchases adds up to the return's to the fils (running totals of
    /// each period's recovery and of the year's), and a member's books post its own purchases' part on the reporting
    /// day instead of its own wash-up; the group's capital assets scheme years go by asset.
    #[test]
    fn a_groups_yearly_adjustments_reach_each_members_books() {
        let q = cal(3, "2026-01-01"); // tax years April to March
        let mine = [expense("2026-04-20", "33.33", "residual"), expense("2026-07-20", "100.01", "residual")];
        let theirs = [
            expense("2026-04-10", "100", "taxable"),
            expense("2026-04-11", "100", "exempt"),
            expense("2026-04-21", "66.67", "residual"),
            expense("2026-07-10", "300", "taxable"),
        ];
        let all: Vec<StoredExpense> = mine.iter().chain(&theirs).cloned().collect();
        let id = uuid::Uuid::now_v7();
        let tower = asset(id, CapitalScheme { building: true, ..Default::default() }, "2025-05-10", "100000", None);
        let tower =
            CapitalAsset { scheme: CapitalScheme { initial_percent: Some(d("50")), ..tower.scheme.clone() }, ..tower };
        let s = Settings { exempt_supplies: true, ..Default::default() };
        let group = docs_of(&[], &all, std::slice::from_ref(&tower));
        // 50% of 100.00 in Q2, 100% of 100.01 in Q3; the year: 400 / 500 = 80% of 200.01 = 160.01, so 10.00 more.
        let (start, end) = (day("2027-04-01"), day("2027-06-30"));
        let w = for_return(&s, &q, &group, start, end).unwrap();
        assert_eq!(w.annual.as_ref().map(Annual::total), Some(d("10.00")));
        let shared = group_adjustments(&s, &q, &group, start, end);
        let washup: Vec<&GroupAdjustment> = shared.iter().filter(|a| !a.capital).collect();
        assert_eq!(washup.iter().map(|a| a.amount).sum::<Decimal>(), d("10.00"), "{shared:?}");
        assert!(washup.iter().all(|a| a.on == start));
        // The tower's year 2 at the year's 80% against its 50%: what the return reports, by asset.
        let capital: Vec<(Uuid, Decimal)> = shared.iter().filter(|a| a.capital).map(|a| (a.id, a.amount)).collect();
        assert_eq!(capital, w.capital_assets.iter().map(|c| (c.asset_id, c.adjustment)).collect::<Vec<_>>());
        assert_eq!(capital, [(id, d("3000.00"))]);
        // The member holding `mine` and the tower: 26.66 + 80.01 = 106.67 of 160.01, less 16.67 + 100.01 recovered.
        let share: Decimal = washup.iter().filter(|a| mine.iter().any(|e| e.id == a.id)).map(|a| a.amount).sum();
        assert_eq!(share, d("-10.01"));
        let r = Residual { adjustments: shared.clone(), windows: vec![(start, end)], ..Default::default() };
        let books = postings_net_of_assets(
            &s,
            &q,
            &docs_of(&[], &mine, std::slice::from_ref(&tower)),
            day("2027-12-31"),
            PostingBasis::Accrual(&BTreeMap::new()),
            &r,
            false,
        );
        let on = |memo: &str| -> Vec<Decimal> {
            books
                .iter()
                .filter(|p| p.date == start && p.memo.starts_with(memo))
                .map(|p| p.lines.iter().filter(|l| l.account == acct::VAT_INPUT).map(|l| l.debit - l.credit).sum())
                .collect()
        };
        assert_eq!(on("Input VAT annual adjustment (VAT group)"), [d("-10.01")]);
        assert_eq!(on("Capital assets scheme (VAT group)"), [d("3000.00")]);
        assert!(on("Input VAT annual adjustment, tax year").is_empty(), "not its own wash-up as well");
        assert!(on("Capital assets scheme, Tower").is_empty(), "nor its own scheme year");
    }
}
