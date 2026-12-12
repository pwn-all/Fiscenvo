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
//!   - (8) every tax period; (9)-(10) the wash-up over the tax year just ended, in the first period of the next one;
//!   - (11) the actual-use adjustment above AED 250,000 is not computed: it needs an actual-use method (VATGIT1);
//!   - (13)-(18) an FTA-approved alternative method (13-14), or a specified percentage based on the preceding tax
//!     year (16), which is "without prejudice to Clauses 9, 10 and 11": its wash-up still uses the standard method.
//! - FTA guide VATGIT1 "Input Tax Apportionment" (June 2023): the percentage is a / (a + b) × 100 with a = wholly
//!   recoverable and b = wholly non-recoverable input tax, blocked input tax left out; 61.50 rounds to 62; the
//!   wash-up goes in "the adjustments' column in its first VAT return of the following tax year". The FTA "VAT User
//!   Guide | Returns" (2021) lists "end of year adjustments to the recoverable Tax" for the expenses' adjustment
//!   column without naming the box: box 9 here (judgement call; box 10 recovers reverse-charge VAT).
use std::collections::BTreeSet;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Date, Duration, Month};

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
    /// An FTA approval to recover residual input tax at another percentage.
    pub special: Option<Special>,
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
        }
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if let Some(s) = &self.special {
            if !KINDS.contains(&s.kind.as_str()) {
                e.add("special.kind", "invalid");
            }
            e.text("special.reference", &s.reference, 1, 100);
            e.decimal("special.percent", s.percent, Decimal::ZERO, Decimal::ONE_HUNDRED, 0);
            let from = v::parse_date(&s.from);
            match from {
                None => e.add("special.from", if s.from.is_empty() { "required" } else { "invalid_date" }),
                Some(d) if d.day() != 1 => e.add("special.from", "invalid"), // VAT periods start on the 1st
                _ => {}
            }
            match (s.until.as_deref().map(v::parse_date), from) {
                (Some(None), _) => e.add("special.until", "invalid_date"),
                (Some(Some(u)), Some(f)) if u < f => e.add("special.until", "out_of_range"),
                _ => {}
            }
        }
        e.finish()
    }

    /// The special method that applies to the VAT period starting on `start`, if any.
    fn special_for(&self, start: Date) -> Option<&Special> {
        self.special.as_ref().filter(|s| s.covers(start))
    }

    /// The first VAT period start whose figures differ between `self` and `other` (a changed approval).
    fn first_change(&self, other: &Settings) -> Option<Date> {
        let key = |s: &Settings| {
            s.special.as_ref().map(|x| {
                (x.kind.clone(), x.percent, v::parse_date(&x.from), x.until.as_deref().and_then(v::parse_date))
            })
        };
        match (key(self), key(other)) {
            (a, b) if a == b => None,
            // Only the end moved: the periods after the earlier end.
            (Some((ka, pa, fa, ua)), Some((kb, pb, fb, ub))) if ka == kb && pa == pb && fa == fb => match (ua, ub) {
                (Some(a), Some(b)) => a.min(b).next_day(),
                (Some(a), None) | (None, Some(a)) => a.next_day(),
                (None, None) => None,
            },
            // Anything else changes the whole approved range.
            (a, b) => [a.and_then(|x| x.2), b.and_then(|x| x.2)].into_iter().flatten().min(),
        }
    }
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT vat_recovery_enc FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    data.map_or_else(|| Ok(Settings::default()), |d| open_doc(&ctx.dek, "vat_recovery", ctx.id, &d))
}

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "companies.vat_recovery_enc",
    aad: "vat_recovery",
    select: "SELECT id, vat_recovery_enc AS data FROM companies WHERE id = $1 AND vat_recovery_enc IS NOT NULL",
    update: "UPDATE companies SET vat_recovery_enc = $2 WHERE id = $1",
}];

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
    s.validate()?;
    let before = load(&st, &ctx).await?;
    // Filed periods and closed books keep the percentage they were filed with.
    if let (Some(changed), Some(locked)) = (s.first_change(&before), filings::locked_until(&st.db, ctx.id).await?) {
        if changed <= locked {
            return Err(AppError::field("special.from", "period_locked"));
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
    tx.commit().await?;
    let special = s.special.as_ref().map(|x| x.kind.as_str());
    ctx.audit(&st.db, "tax.recovery_updated", json!({ "exempt_supplies": s.exempt_supplies, "special": special }))
        .await;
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

/// The VAT tax year holding `d` (Art. 55(1)-(3)): the calendar year for monthly periods; for quarterly ones the year
/// ending with the quarter that ends in January, February or March.
// shortcut: the year ends of Art. 55(4)-(5) (deregistration, joining or leaving a tax group, years the FTA sets) are
// not modelled; add a year-end override in the recovery settings when a customer needs one.
pub fn tax_year(cal: &Calendar, d: Date) -> (Date, Date) {
    let end_month =
        if cal.vat_months == 1 { 12 } else { (u8::from(filings::vat_period(cal, d).end.month()) as i32 - 1) % 3 + 1 };
    let index = d.year() * 12 + u8::from(d.month()) as i32 - 1;
    let end_index = index + (end_month - 1 - index).rem_euclid(12);
    (filings::first_of(end_index - 11), filings::last_of(end_index))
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

/// The documents a calculation reads: issued invoices and booked expenses (any dates; documents brought over from
/// another app are skipped, as in the return), and capital assets sold as `(date, proceeds)`.
pub struct Docs<'a> {
    pub invoices: Vec<&'a Stored>,
    pub expenses: &'a [StoredExpense],
    pub disposals: &'a [(Date, Decimal)],
}

fn in_range(d: Option<Date>, start: Date, end: Date) -> bool {
    d.is_some_and(|d| start <= d && d <= end)
}

impl Docs<'_> {
    fn expenses(&self, start: Date, end: Date) -> impl Iterator<Item = &StoredExpense> {
        self.expenses.iter().filter(move |e| e.imported.is_none() && in_range(v::parse_date(&e.data.date), start, end))
    }

    pub fn input_tax(&self, start: Date, end: Date) -> InputTax {
        let mut out = InputTax::default();
        for e in self.expenses(start, end) {
            let d = &e.data;
            let t = d.totals();
            match d.attribution.as_str() {
                "exempt" => out.exempt += d.claimable_vat_aed(),
                // Only residual input tax is apportioned (Art. 55(6)(c)): a purchase without any (zero-rated, out of
                // scope, margin goods) keeps its value out of box 9, as under "taxable".
                "residual" if !t.residual_vat_aed.is_zero() => {
                    let net = round2(t.net_aed * d.recoverable_percent / Decimal::ONE_HUNDRED);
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

    // shortcut: out-of-scope sales (some are supplies made outside the UAE that would be taxable here, Decree-Law
    // Art. 54(1)(b)) are left out, and an asset sale is taken as a taxable supply; add a per-line choice before 2028
    // if customers need it.
    pub fn supplies(&self, start: Date, end: Date) -> Supplies {
        let mut out = Supplies::default();
        // Art. 55(7) as amended: the supplies of the return (an agent's sales are its principal's, Decree-Law
        // Art. 9(1)), valued as in its boxes.
        for s in self.invoices.iter().filter(|s| s.issued() && filings::in_returns(s)) {
            if !in_range(filings::tax_date(s), start, end) {
                continue;
            }
            let (fx, sign) = (s.doc.fx(), if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE });
            let t = s.doc.totals();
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
        out.capital_assets = self.disposals.iter().filter(|(d, _)| start <= *d && *d <= end).map(|x| x.1).sum();
        let capital = out.capital_assets.min(out.taxable.max(Decimal::ZERO));
        (out.taxable, out.total) = (out.taxable - capital, out.total - capital);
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

    /// Box amounts of the recovered residual tax: `(box 9 net, box 9 VAT, box 10 net, box 10 VAT)`.
    pub fn boxes(&self) -> (Decimal, Decimal, Decimal, Decimal) {
        let share = |x: Decimal| round2(x * self.percent / Decimal::ONE_HUNDRED);
        let it = &self.input_tax;
        (
            share(it.net - it.net_box10),
            self.recoverable - self.recoverable_box10,
            share(it.net_box10),
            self.recoverable_box10,
        )
    }
}

/// The apportionment of the VAT period `[start, end]` (Art. 55(6)-(8)).
pub fn period(s: &Settings, cal: &Calendar, docs: &Docs, start: Date, end: Date) -> Apportionment {
    let supplies_basis = tax_year(cal, start).0 > supplies_basis_after();
    let it = docs.input_tax(start, end);
    let sup = supplies_basis.then(|| docs.supplies(start, end));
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

/// The wash-up of a tax year (Art. 55(9)-(10)).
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
}

/// The VAT periods of `[start, end]`.
fn periods(cal: &Calendar, start: Date, end: Date) -> Vec<filings::Period> {
    let mut out = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let p = filings::vat_period(cal, cursor);
        out.push(p);
        let Some(next) = p.end.next_day() else { break };
        cursor = next;
    }
    out
}

/// The wash-up reported in the VAT period starting on `period_start`: `Some` when that period opens a tax year and the
/// year before it held residual input tax. Periods under an alternative method are left out: the approved method
/// governs their wash-up too (VATGIT1 2.4: a special method "will be applied for each tax period ... as well as for
/// the annual wash-up adjustment"), and with one approved percentage there is nothing to wash up.
pub fn annual(s: &Settings, cal: &Calendar, docs: &Docs, period_start: Date) -> Option<Annual> {
    let year_end = period_start.previous_day()?;
    let (year_start, end) = tax_year(cal, year_end);
    if end != year_end {
        return None;
    }
    let supplies_basis = year_start > supplies_basis_after();
    let (mut it, mut sup, mut recovered) = (InputTax::default(), Supplies::default(), Decimal::ZERO);
    for p in periods(cal, year_start, year_end) {
        let a = period(s, cal, docs, p.start, p.end);
        if a.method == "alternative" {
            continue;
        }
        it += a.input_tax;
        sup += a.supplies.unwrap_or_default();
        recovered += a.recoverable;
    }
    // Art. 55(9)-(10) compare the year's recovery with the year's percentage: residual tax that nets to nil (a
    // purchase and its credit note) can still have been recovered at different percentages.
    if it.residual.is_zero() && recovered.is_zero() {
        return None;
    }
    let percent = standard_percent(supplies_basis, &it, &sup);
    let recoverable = round2(it.residual * percent.unwrap_or_default() / Decimal::ONE_HUNDRED);
    Some(Annual {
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
    })
}

/// What a VAT return shows: the period's apportionment and the wash-up it reports.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Figures {
    #[serde(flatten)]
    pub period: Apportionment,
    pub annual: Option<Annual>,
}

/// The figures of the return for `[start, end]`, or `None` for a company that apportions nothing (it has not said it
/// makes exempt supplies and no purchase of the period, nor a wash-up, uses anything but "taxable").
pub fn for_return(s: &Settings, cal: &Calendar, docs: &Docs, start: Date, end: Date) -> Option<Figures> {
    let used = s.exempt_supplies || docs.expenses(start, end).any(|e| e.data.attribution != "taxable");
    let annual = annual(s, cal, docs, start);
    (used || annual.is_some()).then(|| Figures { period: period(s, cal, docs, start, end), annual })
}

/// Ledger entries: at the end of each VAT period holding residual input tax, the part not recovered moves from 1300
/// to 7260 (a cost); on the first day of each tax year after one that has ended, the wash-up difference.
pub fn postings(s: &Settings, cal: &Calendar, docs: &Docs, today: Date) -> Vec<Posting> {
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
    let starts: BTreeSet<Date> = docs
        .expenses
        .iter()
        .filter(|e| e.imported.is_none() && !e.data.totals().residual_vat_aed.is_zero())
        .filter_map(|e| v::parse_date(&e.data.date))
        .map(|d| filings::vat_period(cal, d).start)
        .collect();
    let mut out = Vec::new();
    let mut years = BTreeSet::new();
    for start in starts {
        let p = filings::vat_period(cal, start);
        let a = period(s, cal, docs, p.start, p.end);
        let lost = a.not_recoverable();
        if !lost.is_zero() {
            out.push(entry(p.end, format!("Residual input VAT not recovered ({}%)", a.percent), lost));
        }
        years.insert(tax_year(cal, start).1);
    }
    for year_end in years.into_iter().filter(|e| *e < today) {
        let next = year_end + Duration::days(1);
        if let Some(w) = annual(s, cal, docs, next).filter(|w| !w.adjustment.is_zero()) {
            out.push(entry(next, format!("Input VAT annual adjustment, tax year to {year_end}"), -w.adjustment));
        }
    }
    out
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

    fn cal(months: i32, anchor: &str) -> Calendar {
        Calendar {
            vat_months: months,
            vat_anchor: day(anchor),
            ct_year_end_month: 12,
            reminders: false,
            ct_first: None,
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
    fn tax_years_follow_the_stagger() {
        // Quarters Feb-Apr, May-Jul, Aug-Oct, Nov-Jan: the year ends on 31 January.
        let q = cal(3, "2026-02-01");
        assert_eq!(tax_year(&q, day("2026-06-15")), (day("2026-02-01"), day("2027-01-31")));
        assert_eq!(tax_year(&q, day("2027-01-31")), (day("2026-02-01"), day("2027-01-31")));
        // Quarters Mar-May, ...: the one ending in February.
        assert_eq!(tax_year(&cal(3, "2026-03-01"), day("2026-03-01")), (day("2026-03-01"), day("2027-02-28")));
        // Calendar quarters end in March.
        assert_eq!(tax_year(&cal(3, "2026-01-01"), day("2026-02-10")), (day("2025-04-01"), day("2026-03-31")));
        assert_eq!(tax_year(&cal(3, "2026-01-01"), day("2026-04-01")), (day("2026-04-01"), day("2027-03-31")));
        // Monthly: the calendar year.
        assert_eq!(tax_year(&cal(1, "2026-05-01"), day("2026-05-20")), (day("2026-01-01"), day("2026-12-31")));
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
        }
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
        let docs = Docs { invoices: vec![], expenses: &expenses, disposals: &[] };
        let s = Settings { exempt_supplies: true, special: None };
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
        assert!(annual(&s, &cal, &docs, day("2027-01-01")).is_none(), "not the first period of a tax year");
        let w = annual(&s, &cal, &docs, day("2027-04-01")).unwrap();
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
        };
        let s16 = specified("specified");
        let q1 = period(&s16, &cal, &docs, day("2026-04-01"), day("2026-06-30"));
        assert_eq!(
            (q1.method.as_str(), q1.percent, q1.recoverable, q1.reference.as_deref()),
            ("specified", d("30"), d("3000000"), Some("FTA-1"))
        );
        let w16 = annual(&s16, &cal, &docs, day("2027-04-01")).unwrap();
        assert_eq!((w16.recovered, w16.recoverable, w16.adjustment), (d("10500000"), d("11550000"), d("1050000")));
        // An alternative method (Art. 55(13)-(14)) governs its periods' wash-up too: nothing left to wash up.
        assert!(annual(&specified("alternative"), &cal, &docs, day("2027-04-01")).is_none());
    }

    #[test]
    fn no_directly_attributable_input_tax_recovers_nothing_until_the_wash_up() {
        let cal = cal(1, "2026-01-01");
        let expenses = [
            expense("2026-03-10", "100", "residual"),
            expense("2026-04-10", "300", "taxable"),
            expense("2026-04-12", "100", "exempt"),
        ];
        let docs = Docs { invoices: vec![], expenses: &expenses, disposals: &[] };
        let s = Settings::default();
        let march = period(&s, &cal, &docs, day("2026-03-01"), day("2026-03-31"));
        assert_eq!((march.computed, march.percent, march.recoverable), (false, d("0"), d("0.00")));
        let w = annual(&s, &cal, &docs, day("2027-01-01")).unwrap();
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
                &Docs { invoices: vec![], expenses: &[], disposals: &[] },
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
            purchase_price: purchase_price.map(d),
            order_line: None,
            deposit_id: None,
            deposit_rate: None,
            deposit_aed: None,
            lots: Vec::new(),
            components: Vec::new(),
            attributes: Vec::new(),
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
        let docs = Docs { invoices: sales.iter().collect(), expenses: &[], disposals: &[] };
        let sup = docs.supplies(day("2028-05-01"), day("2028-05-31"));
        assert_eq!((sup.taxable, sup.total), (d("26500.00"), d("30500.00")));
        assert_eq!(whole_percent(sup.taxable, sup.total), Some(d("87")));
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
        let docs = Docs { invoices: vec![], expenses: &expenses, disposals: &[] };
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
        let docs = Docs { invoices: vec![], expenses: &expenses, disposals: &[] };
        let s = Settings { exempt_supplies: true, special: None };
        let w = annual(&s, &cal, &docs, day("2027-04-01")).expect("a wash-up");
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
        };
        let s = sp("2026-04-01", Some("2027-03-31"), "40");
        assert!(s.special_for(day("2026-01-01")).is_none());
        assert!(s.special_for(day("2026-04-01")).is_some());
        assert!(s.special_for(day("2027-04-01")).is_none());
        assert_eq!(s.first_change(&s), None);
        let renamed =
            Settings { special: s.special.clone().map(|x| Special { reference: "FTA-2".into(), ..x }), ..s.clone() };
        assert_eq!(s.first_change(&renamed), None, "a new reference changes no figure");
        assert_eq!(s.first_change(&sp("2026-04-01", None, "40")), Some(day("2027-04-01")));
        assert_eq!(s.first_change(&sp("2026-07-01", Some("2027-03-31"), "45")), Some(day("2026-04-01")));
        assert_eq!(s.first_change(&Settings::default()), Some(day("2026-04-01")));
        assert!(sp("2026-04-02", None, "40").validate().is_err(), "periods start on the 1st");
        assert!(sp("2026-04-01", None, "40.5").validate().is_err(), "a whole number");
        assert!(sp("2026-04-01", Some("2026-03-31"), "40").validate().is_err());
    }
}
