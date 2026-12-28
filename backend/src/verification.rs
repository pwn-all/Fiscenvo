//! Checks of suppliers and supplies before input tax is deducted: FTA Decision 13/2026 (in force 1 October 2026),
//! made under Decree-Law 8/2017 Art. 54 (bis) as Federal Decree-Law 16/2025 added it (docs/SUPPLIERS.md
//! "Verification"). The FTA may refuse input tax if the buyer should have known of evasion in the supply chain.
//! Checks help prove otherwise (VATP048). The VAT return warns (`input_tax_supplier_unverified`) with the input tax at risk.
//!
//! - Supplier checks (Art. 3), at first dealing and again once the last is 12 months old (Art. 5(1)): identity, place
//!   of business, risk indicators with their explanation; above AED 375,000 a UAE bank's confirmation of its account
//!   and a review of public sources (Art. 3(4)). Evidence files are linked to the check (Files, `supplier_check`).
//! - Supply checks (Art. 4) of each purchase that needs them, kept on the purchase (`ExpenseData::supply_check`).
//! - Exceptions (Art. 6): a supply under AED 10,000 excluding VAT needs neither, unless the supplier's supplies exceed
//!   AED 100,000 over the previous 12 months or are expected to over the next 12.
//! - The documented policy naming who implements, reviews and supervises the checks (Art. 5(4)).
//! - "Verify with your bank": the company's bank connection checks a supplier's UAE IBAN and its account title
//!   (`verify_iban`, docs/BANK-CONNECTORS.md), the answer kept sealed as evidence for Art. 3(4)(a); so is an employee's
//!   salary IBAN before a WPS file. A mismatch warns where the IBAN is used and never blocks anything.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Month, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{ExpenseData, StoredExpense};
use crate::registry::Rotated;
use crate::suppliers::Profile;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "supplier_checks.data",
        aad: "supplier_checks",
        select: "SELECT id, data FROM supplier_checks WHERE company_id = $1",
        update: "UPDATE supplier_checks SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "supplier_check_settings.data",
        aad: "supplier_check_settings",
        select: "SELECT company_id AS id, data FROM supplier_check_settings WHERE company_id = $1",
        update: "UPDATE supplier_check_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "iban_checks.data",
        aad: IBAN_AAD,
        select: "SELECT id, data FROM iban_checks WHERE company_id = $1",
        update: "UPDATE iban_checks SET data = $2 WHERE id = $1",
    },
];

/// Art. 7: purchases dated from this day on are assessed.
pub fn in_force() -> Date {
    Date::from_calendar_date(2026, Month::October, 1).expect("valid date")
}
/// Art. 6(1): a supply whose consideration excluding VAT is less than this may go unchecked...
const SMALL_SUPPLY: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);
/// ...unless the supplier's supplies exceed this over the previous or the next 12 months (Art. 6(2)).
const SUPPLIER_LIMIT: Decimal = Decimal::from_parts(100_000, 0, 0, false, 0);
/// Above this, its checks add the bank's confirmation and the review of public sources (Art. 3(4)).
const ENHANCED_LIMIT: Decimal = Decimal::from_parts(375_000, 0, 0, false, 0);

/// What a purchase needs, and what a supplier check achieves: nothing, the standard checks of Art. 3(1)-(3), or those
/// and the enhanced ones of Art. 3(4).
#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    None,
    Standard,
    Enhanced,
}

/// The last day a supplier check made on `on` covers: 12 months on (Art. 5(1)), so a check of 1 October 2026 covers
/// purchases up to 30 September 2027 (one of 29 February, up to 28 February).
pub fn valid_until(on: Date) -> Date {
    match Date::from_calendar_date(on.year() + 1, on.month(), on.day()) {
        Ok(d) => d.previous_day().expect("valid date"),
        Err(_) => Date::from_calendar_date(on.year() + 1, Month::February, 28).expect("valid date"),
    }
}

fn due_soon(until: Date, today: Date) -> bool {
    (0..=30).contains(&(until - today).whole_days())
}

/// The same day a year earlier (29 February: the 28th): where "the previous 12 months" start.
pub(crate) fn year_before(d: Date) -> Date {
    d.replace_year(d.year() - 1)
        .unwrap_or_else(|_| Date::from_calendar_date(d.year() - 1, Month::February, 28).expect("valid date"))
}

fn year_after(d: Date) -> Date {
    d.replace_year(d.year() + 1)
        .unwrap_or_else(|_| Date::from_calendar_date(d.year() + 1, Month::March, 1).expect("valid date"))
}

/// What a purchase needs (Art. 6, 3(4)) from its consideration excluding VAT (`net`) and its supplier's supplies over
/// the previous 12 months, the next 12 recorded so far (this one included) and the company's own expectation.
pub fn tier(net: Decimal, previous: Decimal, next: Decimal, expected: Option<Decimal>) -> Level {
    let over = |limit: Decimal| previous > limit || next > limit || expected.is_some_and(|x| x > limit);
    if net < SMALL_SUPPLY && !over(SUPPLIER_LIMIT) {
        Level::None
    } else if over(ENHANCED_LIMIT) {
        Level::Enhanced
    } else {
        Level::Standard
    }
}

// ---------------------------------------------------------------------------
// Supplier checks (Art. 3)
// ---------------------------------------------------------------------------

/// The checks of one supplier as the person who made them answered (Art. 3). Saved incomplete too: its `level` says
/// what it achieves.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CheckData {
    /// The day the checks were completed (UAE date).
    pub performed_on: String,
    /// `legal` (a company) or `natural` (an individual): which identity checks apply (Art. 3(1)(b) or (a)).
    pub person: String,
    /// A legal person's incorporation verified in official databases or against its certificate, the details matching
    /// its name, address and staff (Art. 3(1)(b)(1)).
    pub incorporation: bool,
    /// A valid Emirates ID or passport of the supplier (an individual) or of its representative (Art. 3(1)(a)(1),
    /// (b)(2)).
    pub identity_document: bool,
    /// An individual met in person or virtually before the supply (Art. 3(1)(a)(2)).
    pub met: bool,
    /// How its place of business was verified (`PREMISES`, Art. 3(2)(a)); `None`: not verified.
    pub premises: Option<String>,
    /// Its place of business fits its activities (Art. 3(2)(b)).
    pub premises_fit: bool,
    /// Risk indicators that apply (Art. 3(3)(a)): its address or its key staff changed more than twice over the
    /// previous 12 months (the app counts the changes of the profile and sets these), transactions out of proportion
    /// with its business.
    pub risk_address: bool,
    pub risk_staff: bool,
    pub risk_volume: bool,
    /// Why the business goes ahead where a risk indicator applies (Art. 3(3)(b)).
    pub risk_explanation: Option<String>,
    /// Art. 3(4): a written confirmation from a bank in the UAE that it holds an account, without reservations...
    pub bank_confirmation: bool,
    /// ...and public reviews and media coverage reviewed, consistent with its business and without signs of evasion.
    pub public_review: bool,
    pub notes: Option<String>,
    /// The supplier as checked (set by the server): the record outlives the profile.
    pub supplier_name: String,
    pub supplier_trn: Option<String>,
    /// Who saved it last (set by the server).
    pub by_name: Option<String>,
}

pub const PERSONS: [&str; 2] = ["legal", "natural"];
pub const PREMISES: [&str; 2] = ["electronic", "visit"];

impl CheckData {
    pub fn level(&self) -> Level {
        let identity = match self.person.as_str() {
            "natural" => self.identity_document && self.met,
            _ => self.incorporation && self.identity_document,
        };
        let risks = !(self.risk_address || self.risk_staff || self.risk_volume) || self.risk_explanation.is_some();
        if !(identity && self.premises.is_some() && self.premises_fit && risks) {
            Level::None
        } else if self.bank_confirmation && self.public_review {
            Level::Enhanced
        } else {
            Level::Standard
        }
    }

    pub fn valid_until(&self) -> Option<Date> {
        v::parse_date(&self.performed_on).map(valid_until)
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        match v::parse_date(&self.performed_on) {
            None => e.add("performed_on", if self.performed_on.is_empty() { "required" } else { "invalid_date" }),
            Some(d) if d > crate::filings::today() => e.add("performed_on", "out_of_range"),
            _ => {}
        }
        if !PERSONS.contains(&self.person.as_str()) {
            e.add("person", "invalid");
        }
        if self.premises.as_deref().is_some_and(|p| !PREMISES.contains(&p)) {
            e.add("premises", "invalid");
        }
        e.opt_text("risk_explanation", &self.risk_explanation, 4000);
        e.opt_text("notes", &self.notes, 4000);
        e.finish()
    }
}

#[derive(Clone)]
pub struct Check {
    pub id: Uuid,
    pub supplier_id: Uuid,
    pub data: CheckData,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Check {
    /// Made of the legal supplier that `trn` and `name` name (Decision 13/2026 Art. 3: the supplier's own identity): the
    /// same TRN; where one of the two has none, the same name, on the bill or on the `profile` it is linked to (a bill may
    /// carry a trading name). A profile that names another supplier since does not take its checks along.
    fn of(&self, trn: Option<&str>, name: &str, profile: Option<&Profile>) -> bool {
        match (self.data.supplier_trn.as_deref(), trn) {
            (Some(checked), Some(trn)) => checked == trn,
            _ => {
                let checked = v::fold(&self.data.supplier_name);
                // Kept without a name: made before checks recorded whom they were of.
                checked.is_empty()
                    || checked == v::fold(name)
                    || profile.is_some_and(|p| v::fold(&p.data.name) == checked)
            }
        }
    }

    /// Covers a purchase dated `day`: complete to `need` and not expired by then. One made after the purchase, before
    /// its input tax is deducted, covers it too (Art. 2: "before deduction").
    fn covers(&self, day: Date, need: Level) -> bool {
        self.data.level() >= need && self.data.valid_until().is_some_and(|u| u >= day)
    }

    fn to_json(&self) -> Value {
        let mut o = json!(self.data);
        o["id"] = json!(self.id);
        o["supplier_id"] = json!(self.supplier_id);
        o["level"] = json!(self.data.level());
        o["valid_until"] = json!(self.data.valid_until().map(|d| d.to_string()));
        o["created_at"] = json!(rfc3339(self.created_at));
        o["updated_at"] = json!(rfc3339(self.updated_at));
        o
    }
}

async fn load_checks(st: &AppState, ctx: &CompanyCtx, supplier: Option<Uuid>) -> AppResult<Vec<Check>> {
    let rows = sqlx::query(
        "SELECT id, supplier_id, data, created_at, updated_at FROM supplier_checks \
         WHERE company_id = $1 AND ($2::uuid IS NULL OR supplier_id = $2) ORDER BY created_at DESC, id DESC",
    )
    .bind(ctx.id)
    .bind(supplier)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Check {
                id,
                supplier_id: r.get("supplier_id"),
                data: open_doc(&ctx.dek, "supplier_checks", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

/// Each supplier's covering check (the one its page shows, `Assessor::state`) when it ends within 30 days: an older
/// check a newer one replaced reminds of nothing, while a newer standard check does not hide an expiring enhanced one
/// above AED 375,000. Deleted suppliers are left out.
async fn expiring(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Check, Date)>> {
    if load_checks(st, ctx, None).await?.is_empty() {
        return Ok(Vec::new());
    }
    let today = crate::filings::today();
    let a = Assessor::load(st, ctx, today).await?;
    Ok(a.expiring_on(today))
}

/// The bell's notices (`crm::notifications`) for owners and admins with Purchases.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Admin || !ctx.reaches(crate::access::Area::Purchases, false) {
        return Ok(Vec::new());
    }
    Ok(expiring(st, ctx)
        .await?
        .into_iter()
        .map(|(c, until)| {
            json!({
                "code":"supplier_check_expiring", "key":format!("supplier_check:{}",c.id), "tone":"warn",
                "date":until.to_string(), "title":c.data.supplier_name,
                "href":format!("/c/{}/suppliers/{}",ctx.id,c.supplier_id)
            })
        })
        .collect())
}

/// The automation step (`registry::automate`): one email per expiring check to owners and admins with Purchases,
/// once each (`mail::send_reminder`): who the mail server refused is tried again at the next run, then the check is
/// marked `reminded`.
pub async fn remind(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    if st.mailer.is_none() {
        return Ok(0);
    }
    let mut due = expiring(st, ctx).await?;
    let done: std::collections::HashSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM supplier_checks WHERE company_id = $1 AND reminded")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .collect();
    due.retain(|(c, _)| !done.contains(&c.id));
    if due.is_empty() {
        return Ok(0);
    }
    let to: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'purchases' IS DISTINCT FROM 'none')",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for (c, until) in due {
        let (name, link) =
            (&c.data.supplier_name, format!("{}/c/{}/suppliers/{}", st.cfg.public_url, ctx.id, c.supplier_id));
        let body = format!(
            "The supplier check for {name} expires on {until}. Review the supplier and record a new check if you still \
             buy from them.\n\nتنتهي صلاحية التحقق من المورد {name} في {until}. راجع المورد وسجّل عملية تحقق جديدة إذا كنت لا تزال تشتري منه.\n\n{link}{}",
            crate::mail::FOOTER
        );
        let subject = "Supplier check expiring / انتهاء صلاحية التحقق من المورد".to_string();
        let stage = c.id.to_string();
        let message = (subject, body);
        if !crate::mail::send_reminder(st, ctx.id, "supplier_check", until, &stage, to.clone(), message).await? {
            continue;
        }
        sqlx::query("UPDATE supplier_checks SET reminded = true WHERE company_id = $1 AND id = $2 AND updated_at = $3")
            .bind(ctx.id)
            .bind(c.id)
            .bind(c.updated_at)
            .execute(&st.db)
            .await?;
        ctx.audit(&st.db, "supplier.check_reminder", json!({"check_id":c.id})).await;
        sent += 1;
    }
    Ok(sent)
}

/// A check's label where a file links to it (`files::label`).
pub async fn label(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM supplier_checks WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let d: CheckData = open_doc(&ctx.dek, "supplier_checks", id, &data)?;
    Ok(format!("Supplier check · {} · {}", d.supplier_name, d.performed_on))
}

/// Changes of the profile's address and of its representative over the 12 months up to `on` (Art. 3(3)(a)(1)-(2)),
/// counted in its history: a first address or representative is no change.
async fn changes(st: &AppState, ctx: &CompanyCtx, supplier: Uuid, on: Date) -> AppResult<(usize, usize)> {
    let uae = time::macros::offset!(+4);
    let start = year_before(on).midnight().assume_offset(uae);
    let end = on.next_day().unwrap_or(on).midnight().assume_offset(uae);
    let rows = sqlx::query(
        "SELECT id, data FROM revisions WHERE company_id = $1 AND kind = 'suppliers' AND record_id = $2 \
         AND created_at >= $3 AND created_at < $4",
    )
    .bind(ctx.id)
    .bind(supplier)
    .bind(start)
    .bind(end)
    .fetch_all(&st.db)
    .await?;
    let (mut address, mut staff) = (0, 0);
    for r in &rows {
        let rid: Uuid = r.get("id");
        let doc: Value = open_doc(&ctx.dek, "revisions", rid, r.get::<Vec<u8>, _>("data").as_slice())?;
        let (before, after) = (&doc["before"], &doc["after"]);
        if !before["address"].is_null() && before["address"] != after["address"] {
            address += 1;
        }
        let person = |x: &Value| (x["name"].clone(), x["id_number"].clone());
        let rep = (&before["representative"], &after["representative"]);
        if !rep.0.is_null() && person(rep.0) != person(rep.1) {
            staff += 1;
        }
    }
    Ok((address, staff))
}

// ---------------------------------------------------------------------------
// Supply checks (Art. 4)
// ---------------------------------------------------------------------------

/// The checks of one supply (Art. 4) as the person who made them answered.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SupplyCheck {
    /// The general assessment of the supply: the genuine commercial reasons for the supplier's part (Art. 4(1)).
    pub commercial_reason: Option<String>,
    /// A third party pays or is paid, or the account is outside the supplier's country of incorporation; then the
    /// commercial explanation (Art. 4(2)(a)).
    pub unusual_payment: bool,
    pub payment_explanation: Option<String>,
    /// Paid in cash, with its documented commercial reason; otherwise by electronic means (Art. 4(2)(b)).
    pub cash: bool,
    pub cash_reason: Option<String>,
    /// The price or margin is in line with the market, or the difference has a clear reason (Art. 4(3)(a)).
    pub market_price: bool,
    /// Within the supplier's ordinary or licensed activities (Art. 4(3)(b)).
    pub licensed_activity: bool,
    /// Goods: their authenticity and origin, and the supplier's ownership of them or right to dispose of them
    /// (Art. 4(3)(c)); `None` for services.
    pub goods_origin: Option<bool>,
    /// The supplier acts as an intermediary; then the explanation of its role (Art. 4(3)(d)).
    pub intermediary: bool,
    pub intermediary_explanation: Option<String>,
    pub notes: Option<String>,
    /// Who recorded it and when (set by the server).
    pub by: Option<Uuid>,
    pub by_name: Option<String>,
    pub at: Option<String>,
}

/// What the app knows of a purchase's payment (Art. 4(2)): paid in cash, or its supplier's account is outside the
/// supplier's country. Either needs its explanation in the supply check.
#[derive(Serialize, Clone, Copy, Default, Debug, PartialEq)]
pub struct Facts {
    pub cash: bool,
    pub foreign_account: bool,
}

impl SupplyCheck {
    pub fn complete(&self, f: Facts) -> bool {
        self.commercial_reason.is_some()
            && self.market_price
            && self.licensed_activity
            && self.goods_origin != Some(false)
            && (!(self.unusual_payment || f.foreign_account) || self.payment_explanation.is_some())
            && (!(self.cash || f.cash) || self.cash_reason.is_some())
            && (!self.intermediary || self.intermediary_explanation.is_some())
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        for (field, value) in [
            ("commercial_reason", &self.commercial_reason),
            ("payment_explanation", &self.payment_explanation),
            ("cash_reason", &self.cash_reason),
            ("intermediary_explanation", &self.intermediary_explanation),
            ("notes", &self.notes),
        ] {
            e.opt_text(field, value, 4000);
        }
        e.finish()
    }
}

fn facts(profile: Option<&Profile>, d: &ExpenseData) -> Facts {
    // Art. 4(2)(b) + MD 256/2026 Art. 4(1): any cash payment path (paid in cash, by an employee in cash, out of the
    // cash account, or a bill intended to be paid in cash while still open).
    let cash = d.cash_share(None) > Decimal::ZERO;
    let foreign_account =
        profile.is_some_and(|p| p.data.iban.as_deref().is_some_and(|i| !i.starts_with(&p.data.country)));
    Facts { cash, foreign_account }
}

// ---------------------------------------------------------------------------
// Assessment
// ---------------------------------------------------------------------------

/// What one purchase needs and whether it has it.
#[derive(Serialize, Clone, Debug)]
pub struct Assessment {
    pub need: Level,
    /// Why: `before_in_force`, `not_a_supply` (a credit note, an advance), `small_supply`, `checks_needed`.
    pub reason: &'static str,
    pub net: Decimal,
    /// The supplier's supplies over the previous 12 months, and over the next 12 recorded so far (this one included).
    pub previous: Decimal,
    pub next: Decimal,
    pub expected: Option<Decimal>,
    pub supplier_id: Option<Uuid>,
    pub supplier_ok: bool,
    pub supply_ok: bool,
    pub facts: Facts,
    /// Input tax the supplier charged that the purchase claims (its standard-rated lines; residual input tax before the
    /// recovery percentage): what the FTA may deny unverified. Reverse-charge and import VAT are the buyer's own.
    pub vat: Decimal,
}

impl Assessment {
    pub fn at_risk(&self) -> bool {
        self.need > Level::None && !self.vat.is_zero() && !(self.supplier_ok && self.supply_ok)
    }
}

/// What assessing purchases reads, loaded once: the profiles, their checks, and the booked purchases from a year before
/// the first day assessed, by supplier: the company's own and, for a VAT group member, the other members' (`GroupSupply`),
/// each marked `true` when the group received it (a member's day in it): those count for its days in the group
/// (`group_days`), the others for its days outside.
pub struct Assessor {
    profiles: Vec<Profile>,
    checks: Vec<Check>,
    volumes: HashMap<String, Vec<(Uuid, Date, Decimal, bool)>>,
    /// Its days in VAT groups (`vat_group::Membership`).
    group_days: Vec<(Date, Date)>,
}

/// A VAT group member's purchase from a supplier with a TRN, dated in its membership. The group is one taxable person
/// (Executive Regulation Art. 12), so the supplies it receives from a supplier are every member's (Decision 13/2026
/// Art. 6(2)): read with each member's key in the group's return (`filings::group_inputs`), kept by each member with the
/// group's approved returns (`vat_group::Share::supplies`) for its own books and screens.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct GroupSupply {
    pub company: Uuid,
    pub id: Uuid,
    pub trn: String,
    pub date: Date,
    pub net: Decimal,
}

/// `member`'s purchases dated from `since` in its membership that count in a supplier's supplies, with a TRN.
pub(crate) fn group_supplies(
    member: &crate::vat_group::Member,
    purchases: &[crate::expenses::StoredExpense],
    since: Date,
) -> Vec<GroupSupply> {
    purchases
        .iter()
        .filter(|e| counts(&e.data))
        .filter_map(|e| {
            let date = v::parse_date(&e.data.date).filter(|d| *d >= since && member.covers(*d))?;
            let trn = e.data.supplier_trn.clone()?;
            Some(GroupSupply { company: member.company, id: e.id, trn, date, net: e.data.totals().net_aed })
        })
        .collect()
}

/// Purchases that count in a supplier's supplies: not an advance (money held), not a release of imported goods from a
/// customs suspension (only its VAT; the goods counted when they arrived).
fn counts(d: &ExpenseData) -> bool {
    d.category != "supplier_advance" && !d.customs_release
}

pub(crate) fn profile_of<'a>(profiles: &'a [Profile], d: &ExpenseData) -> Option<&'a Profile> {
    match d.supplier_id {
        Some(id) => profiles.iter().find(|p| p.id == id),
        None => crate::suppliers::payee(profiles, d.supplier_trn.as_deref(), &d.supplier_name),
    }
}

fn profile_key(p: &Profile) -> String {
    p.data.trn.as_ref().map_or_else(|| p.id.to_string(), |t| format!("trn:{t}"))
}

/// Art. 6 measures purchases from the same supplier. The TRN on the bill survives a profile
/// replacement. Checks remain attached to the profile that was actually verified.
fn key(profiles: &[Profile], d: &ExpenseData) -> String {
    if let Some(trn) = &d.supplier_trn {
        return format!("trn:{trn}");
    }
    if let Some(profile) = profile_of(profiles, d) {
        return profile_key(profile);
    }
    d.supplier_id.map_or_else(|| format!("name:{}", v::fold(&d.supplier_name)), |id| id.to_string())
}

impl Assessor {
    /// For purchases dated `from` or later; a VAT group member's with the group's purchases it kept.
    pub async fn load(st: &AppState, ctx: &CompanyCtx, from: Date) -> AppResult<Self> {
        Self::load_in(st, ctx, from, None).await
    }

    /// `load`, with `group` (every member's `GroupSupply`, read in the group's return) instead of what the member kept.
    pub(crate) async fn load_in(
        st: &AppState,
        ctx: &CompanyCtx,
        from: Date,
        group: Option<&[GroupSupply]>,
    ) -> AppResult<Self> {
        let since = year_before(from);
        // A tax point is never before the supplier's date, so this has every purchase dated `since` or later; read once
        // per return or list.
        let purchases = crate::expenses::load_range(st, ctx, Some(since), None).await?;
        let profiles = crate::suppliers::load_all(st, ctx).await?;
        let group_days = crate::vat_group::Membership::load(st, ctx).await?.days;
        let grouped = |day: Date| group_days.iter().any(|(a, b)| *a <= day && day <= *b);
        // Each purchase is received by the taxable person of its day: the group for a member's days in it, else the
        // company itself (Executive Regulation Art. 12(1)(e)).
        let mut volumes: HashMap<String, Vec<(Uuid, Date, Decimal, bool)>> = HashMap::new();
        for e in purchases.iter().filter(|e| counts(&e.data)) {
            if let Some(day) = v::parse_date(&e.data.date).filter(|d| *d >= since) {
                let row = (e.id, day, e.data.totals().net_aed, grouped(day));
                volumes.entry(key(&profiles, &e.data)).or_default().push(row);
            }
        }
        if !group_days.is_empty() {
            let kept: Vec<GroupSupply>;
            let others = match group {
                Some(g) => g,
                None => {
                    kept = crate::vat_group::shares(st, ctx).await?.into_iter().flat_map(|x| x.supplies).collect();
                    &kept
                }
            };
            // The shares of consecutive returns each keep the 12 months before their days: each purchase once.
            let mut seen = HashSet::new();
            for o in others.iter().filter(|o| o.company != ctx.id && o.date >= since && seen.insert(o.id)) {
                let key = format!("trn:{}", o.trn);
                volumes.entry(key).or_default().push((o.id, o.date, o.net, true));
            }
        }
        Ok(Self { profiles, checks: load_checks(st, ctx, None).await?, volumes, group_days })
    }

    /// The supplier's supplies in `[from, to)`, but for purchase `skip`, to the taxable person of the day assessed: the
    /// VAT group's (every member's in its days in it) when `group`, else the company's outside the group.
    fn volume(&self, key: &str, from: Date, to: Date, skip: Uuid, group: bool) -> Decimal {
        let rows = self.volumes.get(key).map(Vec::as_slice).unwrap_or_default();
        let counted = |(id, d, _, grouped): &&(Uuid, Date, Decimal, bool)| {
            *id != skip && from <= *d && *d < to && *grouped == group
        };
        rows.iter().filter(counted).map(|(_, _, net, _)| *net).sum()
    }

    /// In its VAT group on `day`: the other members' purchases count.
    fn grouped(&self, day: Date) -> bool {
        self.group_days.iter().any(|(a, b)| *a <= day && day <= *b)
    }

    /// The checks on profile `sid` of the supplier purchase `d` names: its TRN and name on the bill.
    fn checks_of<'a>(&'a self, sid: Uuid, d: &'a ExpenseData) -> impl Iterator<Item = &'a Check> {
        let theirs = self.checks.iter().filter(move |c| c.supplier_id == sid);
        let profile = self.profiles.iter().find(|p| p.id == sid);
        theirs.filter(move |c| c.of(d.supplier_trn.as_deref(), &d.supplier_name, profile))
    }

    pub fn assess(&self, id: Uuid, d: &ExpenseData) -> Assessment {
        let profile = profile_of(&self.profiles, d);
        let key = key(&self.profiles, d);
        let net = d.totals().net_aed;
        let day = v::parse_date(&d.date);
        let (previous, next) = match day {
            Some(day) => (
                self.volume(&key, year_before(day), day, id, self.grouped(day)),
                self.volume(&key, day, year_after(day), id, self.grouped(day))
                    + if counts(d) { net } else { Decimal::ZERO },
            ),
            None => (Decimal::ZERO, Decimal::ZERO),
        };
        let expected = profile.and_then(|p| p.data.expected_annual_aed);
        let (need, reason) = match day {
            None => (Level::None, "before_in_force"),
            Some(day) if day < in_force() => (Level::None, "before_in_force"),
            _ if d.credit_note || !counts(d) => (Level::None, "not_a_supply"),
            _ => match tier(net, previous, next, expected) {
                Level::None => (Level::None, "small_supply"),
                need => (need, "checks_needed"),
            },
        };
        let facts = facts(profile, d);
        let sid = d.supplier_id.or_else(|| profile.map(|p| p.id));
        let covered = |sid: Uuid| self.checks_of(sid, d).any(|c| day.is_some_and(|x| c.covers(x, need)));
        // A bill the cash limit took claims it once paid another way (`ExpenseData::claimed_parts`).
        let vat = d
            .claimed_parts()
            .iter()
            .filter(|p| p.treatment == "standard")
            .map(|p| p.totals())
            .map(|t| t.recoverable_vat_aed + t.residual_vat_aed)
            .sum();
        Assessment {
            need,
            reason,
            net,
            previous,
            next,
            expected,
            supplier_id: sid,
            supplier_ok: need == Level::None || sid.is_some_and(covered),
            supply_ok: need == Level::None || d.supply_check.as_ref().is_some_and(|c| c.complete(facts)),
            facts,
            vat,
        }
    }

    /// The day assessment `a` of purchase `d` became covered: the later of the earliest supplier check that covers it
    /// (its `performed_on`) and its supply check (recorded); `None` while it is at risk. Read by the deferral of input
    /// VAT until verified (`filings::deferrals`, B177).
    pub fn verified_on(&self, a: &Assessment, d: &ExpenseData) -> Option<Date> {
        if !(a.supplier_ok && a.supply_ok) {
            return None;
        }
        let day = v::parse_date(&d.date)?;
        let sid = d.supplier_id.or_else(|| profile_of(&self.profiles, d).map(|p| p.id));
        let supplier = sid.and_then(|id| {
            let covering = self.checks_of(id, d).filter(|c| c.covers(day, a.need));
            covering.filter_map(|c| v::parse_date(&c.data.performed_on)).min()
        });
        let uae = time::macros::offset!(+4);
        let supply = d
            .supply_check
            .as_ref()
            .and_then(|c| c.at.as_deref())
            .and_then(|at| OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok())
            .map(|t| t.to_offset(uae).date());
        supplier.into_iter().chain(supply).max()
    }

    /// What `p` needs on `today`, its current covering level, and the check that ends its cover: when sufficient, the
    /// latest check meeting `need` (so a newer standard check does not hide an expiring enhanced one above AED 375,000);
    /// otherwise the latest complete check at all.
    fn cover<'a>(&'a self, p: &Profile, today: Date) -> Cover<'a> {
        let key = profile_key(p);
        let previous = self.volume(&key, year_before(today), today, Uuid::nil(), self.grouped(today));
        let next = self.volume(&key, today, year_after(today), Uuid::nil(), self.grouped(today));
        let expected = p.data.expected_annual_aed;
        let over = |limit: Decimal| previous > limit || next > limit || expected.is_some_and(|x| x > limit);
        let (requirement, need) = if over(ENHANCED_LIMIT) {
            ("enhanced", Level::Enhanced)
        } else if over(SUPPLIER_LIMIT) {
            ("every_purchase", Level::Standard)
        } else {
            ("from_10000", Level::Standard)
        };
        let mine = || {
            let ours = self.checks.iter().filter(|c| c.supplier_id == p.id && c.data.level() > Level::None);
            ours.filter(|c| c.of(p.data.trn.as_deref(), &p.data.name, None))
        };
        let level = mine().filter(|c| c.covers(today, Level::Standard)).map(|c| c.data.level()).max();
        let sufficient = level.is_some_and(|l| l >= need);
        let last = mine()
            .filter(|c| !sufficient || c.data.level() >= need)
            .filter_map(|c| c.data.valid_until().map(|u| (c, u)))
            .max_by_key(|(c, u)| (*u, c.id));
        Cover { previous, next, requirement, need, level, last }
    }

    /// Active suppliers whose covering check ends within 30 days of `today`.
    fn expiring_on(&self, today: Date) -> Vec<(Check, Date)> {
        let mut due: Vec<(Check, Date)> = self
            .profiles
            .iter()
            .filter_map(|p| self.cover(p, today).last)
            .filter(|(_, until)| due_soon(*until, today))
            .map(|(c, until)| (c.clone(), until))
            .collect();
        due.sort_by_key(|(c, until)| (*until, c.id));
        due
    }

    /// A profile's checks as of `today`: the best one in force, the covering one, and what its next purchase needs
    /// from its supplies around today.
    fn state(&self, p: &Profile, today: Date) -> Value {
        let c = self.cover(p, today);
        let last = c.last.map(|(_, d)| d);
        let expected = p.data.expected_annual_aed;
        json!({
            "level": c.level.unwrap_or_default(),
            // The check in force is what its purchases need: an enhanced one above AED 375,000.
            "sufficient": c.level.is_some_and(|l| l >= c.need),
            "valid_until": last.map(|d| d.to_string()),
            "expired": last.is_some_and(|d| d < today),
            "due_soon": last.is_some_and(|d| due_soon(d, today)),
            "requirement": c.requirement,
            "previous_12m": c.previous,
            // Recorded from today on, or the company's expectation when larger.
            "next_12m": c.next.max(expected.unwrap_or_default()),
        })
    }
}

struct Cover<'a> {
    previous: Decimal,
    next: Decimal,
    requirement: &'static str,
    need: Level,
    level: Option<Level>,
    last: Option<(&'a Check, Date)>,
}

/// The purchases of a VAT return whose input tax the supplier charged and the decision's checks do not cover yet, with
/// that input tax (`filings::vat_inputs`).
pub(crate) async fn at_risk(
    st: &AppState,
    ctx: &CompanyCtx,
    purchases: &[StoredExpense],
    group: Option<&[GroupSupply]>,
) -> AppResult<Vec<(Uuid, Decimal)>> {
    let dates = purchases.iter().filter_map(|e| v::parse_date(&e.data.date));
    let Some(first) = dates.filter(|d| *d >= in_force()).min() else { return Ok(Vec::new()) };
    let a = Assessor::load_in(st, ctx, first, group).await?;
    Ok(purchases
        .iter()
        .map(|e| (e.id, a.assess(e.id, &e.data)))
        .filter(|(_, x)| x.at_risk())
        .map(|(id, x)| (id, x.vat))
        .collect())
}

/// Of these purchases, the ones the decision applies to whose supplier's account is outside its country of
/// incorporation and whose supply check has no commercial explanation for that (Art. 4(2)(a)): a payment batch
/// does not pay them by transfer until it is recorded (`supplier_payments::create_batch`, `422 foreign_account`).
pub(crate) async fn unexplained_foreign(
    st: &AppState,
    ctx: &CompanyCtx,
    purchases: &[&StoredExpense],
) -> AppResult<HashSet<Uuid>> {
    let profiles = crate::suppliers::load_all(st, ctx).await?;
    let explained = |e: &StoredExpense| {
        e.data
            .supply_check
            .as_ref()
            .and_then(|c| c.payment_explanation.as_deref())
            .is_some_and(|x| !x.trim().is_empty())
    };
    let foreign: Vec<&StoredExpense> = purchases
        .iter()
        .copied()
        .filter(|e| facts(profile_of(&profiles, &e.data), &e.data).foreign_account && !explained(e))
        .collect();
    let first = foreign.iter().filter_map(|e| v::parse_date(&e.data.date)).filter(|d| *d >= in_force()).min();
    let Some(first) = first else { return Ok(HashSet::new()) };
    let a = Assessor::load(st, ctx, first).await?;
    Ok(foreign.iter().filter(|e| a.assess(e.id, &e.data).need > Level::None).map(|e| e.id).collect())
}

/// The verification state of each profile (the suppliers list).
pub(crate) async fn states(st: &AppState, ctx: &CompanyCtx, profiles: &[Profile]) -> AppResult<HashMap<Uuid, Value>> {
    let today = crate::filings::today();
    let a = Assessor::load(st, ctx, today).await?;
    Ok(profiles.iter().map(|p| (p.id, a.state(p, today))).collect())
}

// ---------------------------------------------------------------------------
// Bank confirmation of an IBAN (Art. 3(4)(a); an employee's salary account before a WPS file)
// ---------------------------------------------------------------------------

const IBAN_AAD: &str = "iban_checks";
/// The same question goes to the bank once a day: it counts, and may charge, every call.
const IBAN_CACHE_SECS: i64 = 86_400;
pub const IBAN_RESULTS: [&str; 3] = ["matched", "not_matched", "unknown"];

/// What the company's bank answered about an IBAN (`verify_iban`), with the IBAN and the name as asked: sealed in
/// `iban_checks` as evidence. Art. 3(4)(a) asks for the supplier's written confirmation from a UAE bank; whether this
/// check stands in for it is the company's call (the supplier check's `bank_confirmation` stays its answer).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct IbanCheck {
    pub iban: String,
    pub name: String,
    /// The bank knows an account with this IBAN.
    pub valid: bool,
    /// `IBAN_RESULTS`: the bank's account title against the name.
    pub result: String,
    /// As the bank returned it, often partly masked.
    pub account_title: Option<String>,
    pub bank_name: Option<String>,
    pub bic: Option<String>,
    /// The bank's reference of the check.
    pub reference: Option<String>,
    pub checked_at: String,
    /// The connection's provider, and whether it is a bank's test environment (test data, no evidence).
    pub provider: String,
    pub sandbox: bool,
    pub by_name: Option<String>,
}

impl IbanCheck {
    /// The bridge's answer about `iban`; `None` when it is not one (another IBAN, a result outside the protocol).
    pub fn from_bridge(v: &Value, iban: &str) -> Option<Self> {
        let text = |k: &str| {
            let s: String = v[k].as_str()?.chars().filter(|c| !c.is_control()).take(200).collect();
            Some(s.trim().to_string()).filter(|s| !s.is_empty())
        };
        let result = v["result"].as_str().filter(|r| IBAN_RESULTS.contains(r))?;
        let checked_at = v["checked_at"]
            .as_str()
            .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
            .unwrap_or_else(OffsetDateTime::now_utc);
        (v["iban"].as_str() == Some(iban)).then_some(())?;
        Some(Self {
            iban: iban.into(),
            valid: v["valid"].as_bool()?,
            result: result.into(),
            account_title: text("account_title"),
            bank_name: text("bank_name"),
            bic: text("bic"),
            reference: text("reference"),
            checked_at: rfc3339(checked_at),
            ..Default::default()
        })
    }

    /// The bank does not confirm the account as the holder's: a warning wherever the IBAN is used.
    pub fn warns(&self) -> bool {
        !self.valid || self.result == "not_matched"
    }

    /// One cell of the register.
    fn evidence(&self) -> String {
        let outcome = if self.valid { self.result.replace('_', " ") } else { "no such account".into() };
        let mut parts = vec![format!("{} {outcome}", self.checked_at.get(..10).unwrap_or_default()), self.iban.clone()];
        parts.extend(self.account_title.clone());
        parts.extend(self.reference.as_ref().map(|r| format!("ref {r}")));
        if self.sandbox {
            parts.push("test environment".into());
        }
        parts.join(" · ")
    }
}

pub struct StoredIbanCheck {
    pub id: Uuid,
    pub subject_id: Uuid,
    pub created_at: OffsetDateTime,
    pub data: IbanCheck,
}

impl StoredIbanCheck {
    fn to_json(&self) -> Value {
        let mut o = json!(self.data);
        o["id"] = json!(self.id);
        o["created_at"] = json!(rfc3339(self.created_at));
        o["warn"] = json!(self.data.warns());
        o
    }
}

/// The checks of the `subject` (`supplier`, `employee`) records `ids`, newest first.
async fn iban_checks(st: &AppState, ctx: &CompanyCtx, subject: &str, ids: &[Uuid]) -> AppResult<Vec<StoredIbanCheck>> {
    let rows = sqlx::query(
        "SELECT id, subject_id, created_at, data FROM iban_checks \
         WHERE company_id = $1 AND subject = $2 AND subject_id = ANY($3) ORDER BY created_at DESC, id DESC",
    )
    .bind(ctx.id)
    .bind(subject)
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(StoredIbanCheck {
                id,
                subject_id: r.get("subject_id"),
                created_at: r.get("created_at"),
                data: open_doc(&ctx.dek, IBAN_AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

/// The latest check of record `id`'s `iban` among `checks` (newest first).
fn latest<'a>(checks: &'a [StoredIbanCheck], id: Uuid, iban: &str) -> Option<&'a StoredIbanCheck> {
    checks.iter().find(|c| c.subject_id == id && c.data.iban == iban)
}

/// A UAE IBAN: what the banks' verification against the central bank's records covers.
fn verifiable(iban: Option<&str>) -> Option<&str> {
    iban.filter(|i| i.starts_with("AE") && v::is_iban(i))
}

/// A record's IBAN, whether the company's bank connection verifies IBANs (and is a test environment), and the latest
/// check of that IBAN.
async fn iban_state(st: &AppState, ctx: &CompanyCtx, subject: &str, id: Uuid, iban: Option<&str>) -> AppResult<Value> {
    let iban = verifiable(iban);
    let off = iban_checks_off(st, ctx).await?;
    let offer = match iban {
        Some(_) if !off => crate::bankfeeds::offer(st, ctx, "verify_iban").await?,
        _ => None,
    };
    let checks = iban_checks(st, ctx, subject, &[id]).await?;
    Ok(json!({
        "iban": iban, "available": offer.is_some(), "off": off, "sandbox": offer.as_ref().is_some_and(|o| o.sandbox),
        "provider": offer.map(|o| o.provider_name), "last": iban.and_then(|i| latest(&checks, id, i)).map(StoredIbanCheck::to_json),
    }))
}

/// Asks the company's bank about the record's IBAN and name, or answers with the same question's check of the last day
/// (`cached`). `409 iban_not_verifiable` (not a UAE IBAN), `bank_*` errors.
async fn verify_iban(
    st: &AppState,
    ctx: &CompanyCtx,
    subject: &'static str,
    id: Uuid,
    iban: Option<&str>,
    name: &str,
) -> AppResult<Value> {
    let iban = verifiable(iban)
        .ok_or_else(|| AppError::conflict("iban_not_verifiable", "Only a UAE IBAN can be verified with the bank"))?;
    if iban_checks_off(st, ctx).await? {
        return Err(AppError::conflict("iban_checks_off", "IBAN checks with the bank are turned off in Settings"));
    }
    // The protocol takes one line (an imported name may hold a tab or a line break).
    let name: &str = &name.split_whitespace().collect::<Vec<_>>().join(" ").replace(char::is_control, "");
    let offer = crate::bankfeeds::offers(st, ctx)
        .await?
        .into_iter()
        .find(|o| o.offers("verify_iban"))
        .ok_or_else(|| AppError::conflict("bank_not_supported", "The bank connection does not verify IBANs"))?;
    // A test environment's answer is never reused once the connection is live (nor the other way round).
    let cached = async || -> AppResult<Option<Value>> {
        let since = OffsetDateTime::now_utc() - time::Duration::seconds(IBAN_CACHE_SECS);
        let checks = iban_checks(st, ctx, subject, &[id]).await?;
        Ok(checks
            .iter()
            .find(|c| {
                c.data.iban == iban && c.data.name == name && c.data.sandbox == offer.sandbox && c.created_at > since
            })
            .map(|c| {
                let mut out = c.to_json();
                out["cached"] = json!(true);
                out
            }))
    };
    if let Some(out) = cached().await? {
        return Ok(out);
    }
    st.guard.hit(&format!("iban-check:{}", ctx.id), 60, 3600).await?;
    // Asked and kept under the connection's lease, the cache read again: the same question asked meanwhile is answered
    // from the first one's check, never paid for twice.
    let lease = crate::bankfeeds::lease(st, offer.feed).await?;
    let res = async {
        if let Some(out) = cached().await? {
            return Ok(out);
        }
        let body = json!({ "iban": iban, "name": name });
        let answer = crate::bankfeeds::call_locked(st, ctx, offer.feed, "verify_iban", "verify_iban", body).await?;
        let mut data = IbanCheck::from_bridge(&answer, iban).ok_or_else(|| {
            AppError::new(StatusCode::BAD_GATEWAY, "bank_unavailable", "The bank bridge sent an answer that is not one")
        })?;
        (data.name, data.provider, data.sandbox, data.by_name) =
            (name.into(), offer.provider_name.clone(), offer.sandbox, Some(ctx.auth.name.clone()));
        let check = Uuid::now_v7();
        let mut tx = ctx.begin(&st.db).await?;
        let created_at: OffsetDateTime = sqlx::query_scalar(
            "INSERT INTO iban_checks (id, company_id, subject, subject_id, created_by, data) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING created_at",
        )
        .bind(check)
        .bind(ctx.id)
        .bind(subject)
        .bind(id)
        .bind(ctx.auth.user_id)
        .bind(seal_doc(&ctx.dek, IBAN_AAD, check, &data))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        ctx.audit(&st.db, "iban.checked", json!({ "subject": subject, "subject_id": id, "check_id": check })).await;
        Ok(StoredIbanCheck { id: check, subject_id: id, created_at, data }.to_json())
    }
    .await;
    lease.release().await; // on errors too
    res
}

/// The records among `lines` (an employee or supplier, the IBAN to be paid) whose latest bank check of that IBAN warns:
/// listed before a payroll run's WPS file (docs/PAYROLL.md) and before a payment batch goes through the bank
/// (docs/BANK-PAYMENTS.md), `[{ <subject>_id, result, valid }]`.
pub(crate) async fn iban_warnings(
    st: &AppState,
    ctx: &CompanyCtx,
    subject: &'static str,
    lines: &[(Uuid, &str)],
) -> AppResult<Vec<Value>> {
    let ids: Vec<Uuid> = lines.iter().map(|l| l.0).collect();
    let checks = iban_checks(st, ctx, subject, &ids).await?;
    let key = format!("{subject}_id");
    let mut seen = HashSet::new();
    Ok(lines
        .iter()
        .filter(|l| seen.insert(*l))
        .filter_map(|(id, iban)| latest(&checks, *id, iban))
        .filter(|c| c.data.warns())
        .map(|c| json!({ key.as_str(): c.subject_id, "result": c.data.result, "valid": c.data.valid }))
        .collect())
}

async fn supplier_iban(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let p = crate::suppliers::load(&st, &ctx, id).await?;
    Ok(Json(iban_state(&st, &ctx, "supplier", id, p.data.iban.as_deref()).await?))
}

/// Accountants and above, like a supplier check.
async fn verify_supplier_iban(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = crate::suppliers::load(&st, &ctx, id).await?;
    Ok(Json(verify_iban(&st, &ctx, "supplier", id, p.data.iban.as_deref(), &p.data.name).await?))
}

/// Salaries are owners' and admins' (payroll.rs).
async fn employee_iban(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let e = crate::payroll::load_employee(&st, &ctx, id).await?;
    Ok(Json(iban_state(&st, &ctx, "employee", id, Some(&e.data.iban)).await?))
}

async fn verify_employee_iban(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let e = crate::payroll::load_employee(&st, &ctx, id).await?;
    Ok(Json(verify_iban(&st, &ctx, "employee", id, Some(&e.data.iban), &e.data.name).await?))
}

// ---------------------------------------------------------------------------
// Policy (Art. 5(4))
// ---------------------------------------------------------------------------

/// The company's documented verification policy: the members who implement, review and supervise the checks, and their
/// powers and responsibilities.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Policy {
    pub implementer: Option<Uuid>,
    pub reviewer: Option<Uuid>,
    pub supervisor: Option<Uuid>,
    pub responsibilities: Option<String>,
    pub adopted_on: Option<String>,
    /// Owners and admins turned IBAN checks with the bank off (each may be charged by the bank). Left out of a `PUT`, it
    /// stays as it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iban_checks_off: Option<bool>,
}

/// Whether owners and admins turned IBAN checks with the bank off (`Policy::iban_checks_off`).
async fn iban_checks_off(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(load_policy(st, ctx).await?.and_then(|p| p.iban_checks_off) == Some(true))
}

async fn load_policy(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Policy>> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM supplier_check_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map(|d| open_doc(&ctx.dek, "supplier_check_settings", ctx.id, &d)).transpose()
}

/// Names of the members of the company among `ids` (a member who left has none).
async fn member_names(st: &AppState, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, u.name FROM users u JOIN memberships m ON m.user_id = u.id \
         WHERE m.company_id = $1 AND u.id = ANY($2)",
    )
    .bind(ctx.id)
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.into_iter().collect())
}

async fn policy_json(st: &AppState, ctx: &CompanyCtx, p: Option<Policy>) -> AppResult<Value> {
    let p = p.unwrap_or_default();
    let ids: Vec<Uuid> = [p.implementer, p.reviewer, p.supervisor].into_iter().flatten().collect();
    let names = member_names(st, ctx, &ids).await?;
    let name = |id: Option<Uuid>| id.and_then(|i| names.get(&i).cloned());
    let complete =
        [p.implementer, p.reviewer, p.supervisor].iter().all(|id| id.is_some_and(|i| names.contains_key(&i)))
            && p.responsibilities.is_some();
    let mut out = json!(p);
    out["names"] =
        json!({ "implementer": name(p.implementer), "reviewer": name(p.reviewer), "supervisor": name(p.supervisor) });
    out["complete"] = json!(complete);
    Ok(out)
}

async fn get_policy(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(policy_json(&st, &ctx, load_policy(&st, &ctx).await?).await?))
}

/// Owners and admins set the policy; its history is kept and the change audited.
async fn put_policy(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut p): Input<Policy>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    e.opt_text("responsibilities", &p.responsibilities, 8000);
    e.opt("adopted_on", &p.adopted_on, |d| v::parse_date(d).is_some(), "invalid_date");
    let names =
        member_names(&st, &ctx, &[p.implementer, p.reviewer, p.supervisor].into_iter().flatten().collect::<Vec<_>>())
            .await?;
    for (field, id) in [("implementer", p.implementer), ("reviewer", p.reviewer), ("supervisor", p.supervisor)] {
        if id.is_some_and(|i| !names.contains_key(&i)) {
            e.add(field, "invalid"); // members of this company only
        }
    }
    e.finish()?;
    let p = save_policy(&st, &ctx, |old| {
        p.iban_checks_off = p.iban_checks_off.or(old.iban_checks_off);
        p
    })
    .await?;
    ctx.audit(&st.db, "verification.policy_updated", json!({})).await;
    Ok(Json(policy_json(&st, &ctx, Some(p)).await?))
}

/// Writes `change` of the stored policy, read under the same lock: an edit of the IBAN-check switch and one of the
/// rest, saved at once, never undo each other.
async fn save_policy(st: &AppState, ctx: &CompanyCtx, change: impl FnOnce(Policy) -> Policy) -> AppResult<Policy> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("supplier_check_settings:{}", ctx.id))
        .execute(&mut *tx)
        .await?;
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM supplier_check_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?;
    let old = data.map(|d| open_doc(&ctx.dek, "supplier_check_settings", ctx.id, &d)).transpose()?;
    let p = change(old.unwrap_or_default());
    crate::revisions::track(&mut tx, ctx, "supplier_check_settings", ctx.id, &p).await?;
    sqlx::query(
        "INSERT INTO supplier_check_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "supplier_check_settings", ctx.id, &p))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(p)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IbanChecksIn {
    off: bool,
}

/// Owners and admins turn IBAN checks with the bank off or on again (Settings; docs/BANK-CONNECTORS.md "IBAN
/// verification"); the answers already kept stay.
async fn put_iban_checks(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<IbanChecksIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let p = save_policy(&st, &ctx, |p| Policy { iban_checks_off: Some(req.off), ..p }).await?;
    ctx.audit(&st.db, "verification.iban_checks_updated", json!({ "off": req.off })).await;
    Ok(Json(policy_json(&st, &ctx, Some(p)).await?))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/suppliers/{id}/checks", get(list).post(create))
        .route("/api/companies/{cid}/suppliers/{id}/checks/{check}", put(update))
        .route("/api/companies/{cid}/suppliers/checks/export", get(export))
        .route("/api/companies/{cid}/expenses/{id}/verification", get(purchase).put(put_supply_check))
        .route("/api/companies/{cid}/tax-settings/verification", get(get_policy).put(put_policy))
        .route("/api/companies/{cid}/tax-settings/iban-checks", put(put_iban_checks))
        .route("/api/companies/{cid}/suppliers/{id}/iban-check", get(supplier_iban).post(verify_supplier_iban))
        .route("/api/companies/{cid}/employees/{id}/iban-check", get(employee_iban).post(verify_employee_iban))
}

/// A profile's checks, newest first, its state, and the changes of its address and representative over the last 12
/// months (Art. 3(3)(a)).
async fn list(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let p = crate::suppliers::load(&st, &ctx, id).await?;
    let today = crate::filings::today();
    let a = Assessor::load(&st, &ctx, today).await?;
    let (address, staff) = changes(&st, &ctx, id, today).await?;
    let checks: Vec<Value> = a.checks.iter().filter(|c| c.supplier_id == id).map(Check::to_json).collect();
    Ok(Json(
        json!({ "checks": checks, "state": a.state(&p, today), "changes": { "address": address, "staff": staff } }),
    ))
}

/// The answers, made consistent with what the app knows: the supplier as it is now, and the risk indicators its
/// history shows on the day of the check (they "do not contradict" the information available, Art. 3(3)(b)).
async fn prepared(st: &AppState, ctx: &CompanyCtx, p: &Profile, mut d: CheckData) -> AppResult<CheckData> {
    d.validate()?;
    let on = v::parse_date(&d.performed_on).expect("validated");
    let (address, staff) = changes(st, ctx, p.id, on).await?;
    d.risk_address |= address > 2;
    d.risk_staff |= staff > 2;
    (d.supplier_name, d.supplier_trn) = (p.data.name.clone(), p.data.trn.clone());
    d.by_name = Some(ctx.auth.name.clone());
    Ok(d)
}

/// Records a check of the supplier (accountants and above): its place of business is verified at the address on the
/// profile, so the profile needs one first (`409 supplier_address_missing`).
async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(d): Input<CheckData>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let p = crate::suppliers::load(&st, &ctx, id).await?;
    if p.data.address.is_none() {
        return Err(AppError::conflict(
            "supplier_address_missing",
            "Add the supplier's address first: the check verifies its place of business",
        ));
    }
    let d = prepared(&st, &ctx, &p, d).await?;
    let cid = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "INSERT INTO supplier_checks (id, company_id, supplier_id, created_by, data) VALUES ($1, $2, $3, $4, $5) \
         RETURNING created_at, updated_at",
    )
    .bind(cid)
    .bind(ctx.id)
    .bind(id)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, "supplier_checks", cid, &d))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "supplier.checked", json!({ "supplier_id": id, "check_id": cid })).await;
    let check = Check { id: cid, supplier_id: id, data: d, created_at, updated_at };
    Ok((StatusCode::CREATED, Json(check.to_json())).into_response())
}

/// Corrects or completes a check (accountants and above), keeping the previous answers in its history.
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, check)): Path<(Uuid, Uuid, Uuid)>,
    Edit(d, seen): Edit<CheckData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let p = crate::suppliers::load(&st, &ctx, id).await?;
    let mut d = prepared(&st, &ctx, &p, d).await?;
    // A correction stays a check of the supplier it was made of, whatever the profile says now.
    let old = load_checks(&st, &ctx, Some(id)).await?.into_iter().find(|c| c.id == check);
    if let Some(old) = old.filter(|c| !c.data.supplier_name.is_empty()) {
        (d.supplier_name, d.supplier_trn) = (old.data.supplier_name, old.data.supplier_trn);
    }
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "supplier_checks", ctx.id, check, seen).await?;
    crate::revisions::track(&mut tx, &ctx, "supplier_checks", check, &d).await?;
    // A correction may move its date: its expiry is reminded of again (`remind`).
    let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "UPDATE supplier_checks SET data = $4, updated_at = now(), reminded = false \
         WHERE id = $1 AND company_id = $2 AND supplier_id = $3 RETURNING created_at, updated_at",
    )
    .bind(check)
    .bind(ctx.id)
    .bind(id)
    .bind(seal_doc(&ctx.dek, "supplier_checks", check, &d))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    tx.commit().await?;
    ctx.audit(&st.db, "supplier.check_updated", json!({ "supplier_id": id, "check_id": check })).await;
    Ok(Json(Check { id: check, supplier_id: id, data: d, created_at, updated_at }.to_json()))
}

#[derive(Deserialize)]
struct ExportIn {
    format: String,
}

/// The register of supplier checks for an FTA audit (Art. 5(3)): every check with its answers and evidence files, the
/// policy first. A sealed CSV, XLSX or PDF (Tax → Check a return file tells whether it was changed).
async fn export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ExportIn>) -> AppResult<Response> {
    let mut checks = load_checks(&st, &ctx, None).await?;
    checks.sort_by(|a, b| {
        (v::fold(&a.data.supplier_name), &b.data.performed_on)
            .cmp(&(v::fold(&b.data.supplier_name), &a.data.performed_on))
    });
    let evidence = crate::files::linked_names(&st, &ctx, "supplier_check").await?;
    let suppliers: Vec<Uuid> = checks.iter().map(|c| c.supplier_id).collect();
    let ibans = iban_checks(&st, &ctx, "supplier", &suppliers).await?;
    let profiles = crate::suppliers::load_all(&st, &ctx).await?;
    // The bank's latest answer about the supplier's IBAN now; a deleted profile's latest one.
    let bank = |id: Uuid| match profiles.iter().find(|p| p.id == id) {
        Some(p) => verifiable(p.data.iban.as_deref()).and_then(|i| latest(&ibans, id, i)),
        None => ibans.iter().find(|i| i.subject_id == id),
    };
    let yes = |b: bool| if b { "yes" } else { "no" }.to_string();
    let rows: Vec<Vec<String>> = checks
        .iter()
        .map(|c| {
            let d = &c.data;
            let risks: Vec<&str> =
                [(d.risk_address, "address"), (d.risk_staff, "key staff"), (d.risk_volume, "volume")]
                    .into_iter()
                    .filter_map(|(on, what)| on.then_some(what))
                    .collect();
            vec![
                d.supplier_name.clone(),
                d.supplier_trn.clone().unwrap_or_default(),
                d.performed_on.clone(),
                d.valid_until().map(|x| x.to_string()).unwrap_or_default(),
                json!(d.level()).as_str().unwrap_or_default().to_string(),
                d.person.clone(),
                yes(d.incorporation),
                yes(d.identity_document),
                yes(d.met),
                d.premises.clone().unwrap_or_default(),
                yes(d.premises_fit),
                risks.join("; "),
                d.risk_explanation.clone().unwrap_or_default(),
                yes(d.bank_confirmation),
                bank(c.supplier_id).map(|i| i.data.evidence()).unwrap_or_default(),
                yes(d.public_review),
                d.notes.clone().unwrap_or_default(),
                d.by_name.clone().unwrap_or_default(),
                evidence.get(&c.id).map(|f| f.join("; ")).unwrap_or_default(),
            ]
        })
        .collect();
    let header = [
        "Supplier",
        "TRN",
        "Performed on",
        "Valid until",
        "Level",
        "Person",
        "Incorporation",
        "Identity document",
        "Met",
        "Place of business",
        "Fits activity",
        "Risk indicators",
        "Explanation",
        "Bank confirmation",
        "IBAN checked with the bank",
        "Public review",
        "Notes",
        "By",
        "Evidence files",
    ];
    let policy = policy_json(&st, &ctx, load_policy(&st, &ctx).await?).await?;
    let name = |k: &str| policy["names"][k].as_str().unwrap_or("not named").to_string();
    let notes = vec![
        "Checks of suppliers before input tax is deducted (FTA Decision 13/2026, Articles 3 and 5).".to_string(),
        format!(
            "Policy (Art. 5(4)), adopted {}: implements {}; reviews {}; supervises {}. {}",
            policy["adopted_on"].as_str().unwrap_or("-"),
            name("implementer"),
            name("reviewer"),
            name("supervisor"),
            policy["responsibilities"].as_str().unwrap_or("")
        ),
    ];
    let key = crate::return_file::key(&st.db).await?;
    let file = crate::return_file::table(
        &key,
        &q.format,
        &format!("supplier-checks-{}", crate::filings::today()),
        "Supplier checks",
        notes,
        header.iter().map(|h| h.to_string()).collect(),
        rows,
    )
    .await?;
    ctx.audit(&st.db, "supplier.checks_exported", json!({ "format": q.format, "checks": checks.len() })).await;
    Ok(file)
}

async fn purchase_json(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) -> AppResult<Value> {
    let day = v::parse_date(&e.data.date).unwrap_or_else(crate::filings::today);
    let a = Assessor::load(st, ctx, day).await?;
    let x = a.assess(e.id, &e.data);
    let supplier = x.supplier_id.and_then(|id| a.profiles.iter().find(|p| p.id == id));
    let mut out = json!(x);
    // The bank's latest word on the supplier's IBAN: a mismatch warns here, the purchase goes ahead.
    let ibans = iban_checks(st, ctx, "supplier", &supplier.map(|p| p.id).into_iter().collect::<Vec<_>>()).await?;
    out["supplier"] = json!(supplier.map(|p| json!({ "id": p.id, "name": p.data.name, "state": a.state(p, day),
        "iban_check": verifiable(p.data.iban.as_deref()).and_then(|i| latest(&ibans, p.id, i)).map(StoredIbanCheck::to_json) })));
    out["supply_check"] = json!(e.data.supply_check);
    out["at_risk"] = json!(x.at_risk());
    Ok(out)
}

/// What a purchase needs (Art. 6), whether its supplier and the supply are checked, and its supply check.
async fn purchase(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let e = crate::expenses::load_one(&st, &ctx, id).await?;
    Ok(Json(purchase_json(&st, &ctx, &e).await?))
}

/// Records the checks of the supply (accountants and above). It never posts, so a purchase of a filed period takes it
/// too; the previous answers stay in the purchase's history.
async fn put_supply_check(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut c): Input<SupplyCheck>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    c.validate()?;
    let e = crate::expenses::load_one(&st, &ctx, id).await?;
    if e.data.reversal.is_some() {
        return Err(crate::ledger::already_reversed("purchase"));
    }
    let profiles = crate::suppliers::load_all(&st, &ctx).await?;
    let f = facts(profile_of(&profiles, &e.data), &e.data);
    // An edit that leaves an already-complete supply check complete (e.g. adding notes) keeps its completion stamp,
    // which input-VAT deferral reads.
    let keep = e.data.supply_check.as_ref().filter(|prev| prev.complete(f) && c.complete(f) && prev.at.is_some());
    (c.by, c.by_name, c.at) = match keep {
        Some(prev) => (prev.by, prev.by_name.clone(), prev.at.clone()),
        None => (Some(ctx.auth.user_id), Some(ctx.auth.name.clone()), Some(rfc3339(OffsetDateTime::now_utc()))),
    };
    let trail = ("expense.supply_checked", json!({ "expense_id": id }));
    if !crate::expenses::amend(&st, &ctx, id, e.updated_at, trail, |d| d.supply_check = Some(c)).await? {
        return Err(AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it"));
    }
    Ok(Json(purchase_json(&st, &ctx, &crate::expenses::load_one(&st, &ctx, id).await?).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    fn aed(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn exceptions_and_thresholds_at_their_boundaries() {
        let zero = Decimal::ZERO;
        // Art. 6(1): under AED 10,000 excluding VAT, with the supplier at AED 50,000.
        assert_eq!(tier(aed("9999.99"), aed("50000"), aed("9999.99"), None), Level::None);
        assert_eq!(tier(aed("10000.00"), aed("50000"), aed("10000"), None), Level::Standard);
        // Art. 6(2): the supplier at exactly AED 100,000 keeps the exception, one fils more loses it.
        assert_eq!(tier(aed("500"), aed("100000.00"), aed("500"), None), Level::None);
        assert_eq!(tier(aed("500"), aed("100000.01"), aed("500"), None), Level::Standard);
        assert_eq!(tier(aed("500"), zero, aed("100000.01"), None), Level::Standard, "the next 12 months");
        assert_eq!(tier(aed("500"), zero, aed("500"), Some(aed("100000.01"))), Level::Standard, "as expected");
        // Art. 3(4): above AED 375,000.
        assert_eq!(tier(aed("500"), aed("375000.00"), aed("500"), None), Level::Standard);
        assert_eq!(tier(aed("500"), aed("375000.01"), aed("500"), None), Level::Enhanced);
        assert_eq!(tier(aed("400000"), zero, aed("400000"), None), Level::Enhanced, "one large supply");
    }

    #[test]
    fn a_check_lasts_twelve_months() {
        let until = valid_until(d("2026-10-01"));
        assert_eq!(until, d("2027-09-30"));
        assert!(!due_soon(until, d("2027-08-30")));
        assert!(due_soon(until, d("2027-08-31")));
        assert!(due_soon(until, until));
        assert!(!due_soon(until, d("2027-10-01")));
        assert_eq!(valid_until(d("2028-02-29")), d("2029-02-28"));
        assert_eq!(valid_until(d("2026-12-31")), d("2027-12-30"));
        assert_eq!((year_before(d("2026-10-05")), year_after(d("2026-10-05"))), (d("2025-10-05"), d("2027-10-05")));
        assert_eq!(year_before(d("2028-02-29")), d("2027-02-28"));
    }

    #[test]
    fn a_bridge_answer_is_kept_only_for_the_iban_asked() {
        let iban = "AE070331234567890123456";
        let answer = json!({ "iban": iban, "valid": true, "result": "matched", "account_title": " FalXXX\nTraXXX ",
                             "reference": "", "checked_at": "2026-12-14T18:20:40Z", "connection": "renewed" });
        let c = IbanCheck::from_bridge(&answer, iban).unwrap();
        assert_eq!(
            (c.account_title.as_deref(), c.reference.as_deref(), c.checked_at.as_str(), c.warns()),
            (Some("FalXXXTraXXX"), None, "2026-12-14T18:20:40Z", false)
        );
        let with = |k: &str, v: Value| {
            let mut a = answer.clone();
            a[k] = v;
            IbanCheck::from_bridge(&a, iban)
        };
        assert!(with("iban", json!("AE450331234567890123451")).is_none(), "an answer about another IBAN");
        assert!(with("result", json!("probably")).is_none());
        assert!(with("valid", json!("yes")).is_none());
        assert!(with("checked_at", json!("yesterday")).is_some_and(|c| c.checked_at.len() >= 20), "now instead");
        assert!(with("valid", json!(false)).unwrap().warns(), "no such account");
        assert!(with("result", json!("not_matched")).unwrap().warns());
        assert!(!with("result", json!("unknown")).unwrap().warns(), "the title is shown to compare");
        let mut sandbox = c.clone();
        (sandbox.sandbox, sandbox.reference) = (true, Some("R1".into()));
        assert_eq!(
            sandbox.evidence(),
            "2026-12-14 matched · AE070331234567890123456 · FalXXXTraXXX · ref R1 · test environment"
        );
        assert_eq!(verifiable(Some(iban)), Some(iban));
        assert_eq!(verifiable(Some("GB82WEST12345698765432")), None, "UAE IBANs only");
        assert_eq!(verifiable(Some("12345678901234")), None, "a salary card");
        assert_eq!(verifiable(Some("AE070331234567890123457")), None, "check digits");
    }

    #[test]
    fn a_check_is_complete_with_what_its_person_needs() {
        let mut c = CheckData {
            performed_on: "2026-10-01".into(),
            person: "legal".into(),
            incorporation: true,
            identity_document: true,
            premises: Some("visit".into()),
            premises_fit: true,
            ..Default::default()
        };
        assert_eq!(c.level(), Level::Standard);
        c.risk_staff = true;
        assert_eq!(c.level(), Level::None, "an indicator without its explanation");
        c.risk_explanation = Some("New management after a merger".into());
        (c.bank_confirmation, c.public_review) = (true, true);
        assert_eq!(c.level(), Level::Enhanced);
        c.person = "natural".into();
        assert_eq!(c.level(), Level::None, "an individual must be met");
        c.met = true;
        assert_eq!(c.level(), Level::Enhanced);
        let s = SupplyCheck {
            commercial_reason: Some("Regular stationery supplier".into()),
            market_price: true,
            licensed_activity: true,
            ..Default::default()
        };
        assert!(s.complete(Facts::default()));
        assert!(!s.complete(Facts { cash: true, foreign_account: false }), "cash needs its reason");
        assert!(!s.complete(Facts { cash: false, foreign_account: true }), "an account abroad needs its explanation");
        assert!(!SupplyCheck { goods_origin: Some(false), ..s.clone() }.complete(Facts::default()));
    }

    fn purchase(edit: impl Fn(&mut ExpenseData)) -> ExpenseData {
        let mut e = ExpenseData {
            date: "2026-10-15".into(),
            supplier_name: "Gulf Trading LLC".into(),
            currency: "AED".into(),
            net_amount: aed("20000"),
            vat_amount: aed("1000"),
            treatment: "standard".into(),
            recoverable_percent: aed("100"),
            ..Default::default()
        };
        edit(&mut e);
        e
    }

    fn check(supplier: Uuid, on: &str, enhanced: bool) -> Check {
        let data = CheckData {
            performed_on: on.into(),
            person: "legal".into(),
            incorporation: true,
            identity_document: true,
            premises: Some("visit".into()),
            premises_fit: true,
            bank_confirmation: enhanced,
            public_review: enhanced,
            ..Default::default()
        };
        let at = OffsetDateTime::UNIX_EPOCH;
        Check { id: Uuid::now_v7(), supplier_id: supplier, data, created_at: at, updated_at: at }
    }

    /// Art. 4(2)(b): a consideration paid in cash, however, needs its documented reason: by an employee in cash, a bill
    /// to be paid in cash, or one paid out of the cash account (the cash limit's reading, MD 256/2026 Art. 4(1)).
    #[test]
    fn every_cash_payment_needs_its_reason() {
        assert!(!facts(None, &purchase(|_| {})).cash);
        assert!(facts(None, &purchase(|e| e.payment_method = Some("cash".into()))).cash);
        let employee =
            |cash: bool| purchase(move |e| (e.payment_method, e.paid_in_cash) = (Some("employee".into()), cash));
        assert!(facts(None, &employee(true)).cash);
        assert!(!facts(None, &employee(false)).cash);
        let bill = |method: Option<&str>, payments: Vec<crate::expenses::BillPayment>| {
            purchase(move |e| {
                (e.due_date, e.intended_payment_method) = (Some("2026-11-15".into()), method.map(str::to_string));
                e.payments = Some(payments.clone());
            })
        };
        assert!(!facts(None, &bill(Some("bank_transfer"), Vec::new())).cash);
        assert!(facts(None, &bill(Some("cash"), Vec::new())).cash);
        // Paid out of the cash account, whatever method was typed.
        let till = crate::expenses::BillPayment {
            date: "2026-10-20".into(),
            amount: aed("21000"),
            account: Some(crate::ledger::acct::CASH.into()),
            ..Default::default()
        };
        assert_eq!(till.method, "bank_transfer");
        assert!(facts(None, &bill(None, vec![till])).cash);
    }

    /// A VAT group is one taxable person (Executive Regulation Art. 12): another member's purchases from the supplier in
    /// its membership count in the supplies received from it (Decision 13/2026 Art. 6(2)), for the member's days in the
    /// group only. AED 5,000 bought on 1 December after 96,000 by another member and 4,000 of its own: 100,000, not over
    /// the limit; 0.01 more is. Its own purchases before it joined, or in the group once it left, were another taxable
    /// person's supplies (Art. 12(1)(e)): they do not count.
    #[test]
    fn a_groups_purchases_from_a_supplier_count_together() {
        let key = "trn:100000000005003".to_string();
        let assessor = |other: &str, own: (&str, &str), days: (&str, &str)| {
            let (a, b) = (d(days.0), d(days.1));
            let rows = vec![
                (Uuid::now_v7(), d("2026-11-01"), aed(other), true),
                (Uuid::now_v7(), d(own.0), aed(own.1), a <= d(own.0) && d(own.0) <= b),
            ];
            Assessor {
                profiles: vec![],
                checks: vec![],
                volumes: HashMap::from([(key.clone(), rows)]),
                group_days: vec![(a, b)],
            }
        };
        let p = purchase(|e| {
            (e.date, e.net_amount, e.vat_amount) = ("2026-12-01".into(), aed("5000"), aed("250"));
            e.supplier_trn = Some("100000000005003".into());
        });
        let need = |a: Assessor| a.assess(Uuid::now_v7(), &p);
        let member = ("2026-01-01", "2027-12-31");
        let at = need(assessor("96000", ("2026-11-02", "4000"), member));
        assert_eq!((at.previous, at.need), (aed("100000"), Level::None));
        let over = need(assessor("96000.01", ("2026-11-02", "4000"), member));
        assert_eq!((over.previous, over.need), (aed("100000.01"), Level::Standard));
        // Bought the day after it left: its own supplies outside the group only, none.
        let gone = need(assessor("96000.01", ("2026-11-02", "4000"), ("2026-01-01", "2026-11-30")));
        assert_eq!((gone.previous, gone.need), (aed("0"), Level::None));
        // Joined on 15 November: its own 120,000 of October were its own supplies, not the group's.
        let joined = need(assessor("0", ("2026-10-01", "120000"), ("2026-11-15", "2027-12-31")));
        assert_eq!((joined.previous, joined.need), (aed("0"), Level::None));
        let outside = need(assessor("0", ("2026-10-01", "120000"), ("2027-01-01", "2027-12-31")));
        assert_eq!((outside.previous, outside.need), (aed("120000"), Level::Standard));
    }

    /// Checks outlive a deleted profile (docs/SUPPLIERS.md): its purchases stay covered by them, from their day.
    #[test]
    fn a_check_outlives_its_deleted_profile() {
        let gone = Uuid::now_v7();
        let checks = vec![check(gone, "2026-10-01", false)];
        let a = Assessor { profiles: Vec::new(), checks, volumes: HashMap::new(), group_days: vec![] };
        let supply = SupplyCheck {
            commercial_reason: Some("Our regular wholesaler".into()),
            market_price: true,
            licensed_activity: true,
            at: Some("2026-10-20T08:00:00Z".into()),
            ..Default::default()
        };
        let p = purchase(|e| (e.supplier_id, e.supply_check) = (Some(gone), Some(supply.clone())));
        let x = a.assess(Uuid::now_v7(), &p);
        assert_eq!((x.need, x.supplier_ok, x.at_risk()), (Level::Standard, true, false));
        assert_eq!(a.verified_on(&x, &p), Some(d("2026-10-20")));
    }

    /// A profile whose name and TRN were replaced by its successor's: the checks stay those of the supplier they were made
    /// of. Its old bills keep them, a bill of the successor needs one of its own.
    #[test]
    fn a_check_belongs_to_the_supplier_it_was_made_of() {
        let id = Uuid::now_v7();
        let at = OffsetDateTime::UNIX_EPOCH;
        let supplier = |name: &str, trn: &str| crate::suppliers::SupplierData {
            name: name.into(),
            trn: Some(trn.into()),
            ..Default::default()
        };
        let (old, new) = ("100000000001003", "100000000002003");
        let of = |name: &str, trn: Option<&str>| {
            let mut c = check(id, "2026-10-01", false);
            (c.data.supplier_name, c.data.supplier_trn) = (name.into(), trn.map(Into::into));
            c
        };
        let assessor = |checks: Vec<Check>| Assessor {
            profiles: vec![Profile { id, data: supplier("Beta LLC", new), created_at: at, updated_at: at }],
            checks,
            volumes: HashMap::new(),
            group_days: vec![],
        };
        let bill = |name: &str, trn: Option<&str>| {
            purchase(|e| {
                (e.supplier_id, e.supplier_name, e.supplier_trn) = (Some(id), name.into(), trn.map(Into::into));
            })
        };
        let ok = |a: &Assessor, d: &ExpenseData| a.assess(Uuid::now_v7(), d).supplier_ok;
        let a = assessor(vec![of("Alpha LLC", Some(old))]);
        assert!(ok(&a, &bill("Alpha LLC", Some(old))), "the old supplier's bill keeps its check");
        assert!(!ok(&a, &bill("Beta LLC", Some(new))), "the successor was never checked");
        assert!(!ok(&a, &bill("Alpha LLC", Some(new))), "another TRN is another supplier, whatever its name");
        let today = d("2026-10-20");
        assert!(a.cover(&a.profiles[0], today).level.is_none(), "nor does its page show the old check");
        let a = assessor(vec![of("Alpha LLC", Some(old)), of("Beta LLC", Some(new))]);
        assert!(ok(&a, &bill("Alpha LLC", Some(old))) && ok(&a, &bill("Beta LLC", Some(new))));
        // Checked before it had a TRN, and billed under a trading name: the profile still names it.
        let a = assessor(vec![of("Beta LLC", None)]);
        assert!(ok(&a, &bill("Beta Trading", Some(new))));
    }

    /// Above AED 375,000 the enhanced check is what counts (Art. 3(4)): a newer standard one does not hide that the
    /// enhanced one ends soon.
    #[test]
    fn the_check_the_supplier_needs_is_the_one_that_expires() {
        let id = Uuid::now_v7();
        let at = OffsetDateTime::UNIX_EPOCH;
        let profile = |expected: Option<Decimal>| {
            let data = crate::suppliers::SupplierData {
                name: "Delta Trading".into(),
                expected_annual_aed: expected,
                ..Default::default()
            };
            Profile { id, data, created_at: at, updated_at: at }
        };
        let checks = vec![check(id, "2026-10-01", true), check(id, "2026-12-31", false)];
        let enhanced_id = checks[0].id;
        let large = profile(Some(aed("400000")));
        let a = Assessor {
            profiles: vec![profile(Some(aed("400000")))],
            checks,
            volumes: HashMap::new(),
            group_days: vec![],
        };
        let s = a.state(&large, d("2027-09-15"));
        assert_eq!((s["sufficient"].as_bool(), s["valid_until"].as_str()), (Some(true), Some("2027-09-30")), "{s}");
        assert_eq!(s["due_soon"], true);
        let due = a.expiring_on(d("2027-09-15"));
        assert_eq!(due.len(), 1);
        assert_eq!((due[0].0.id, due[0].1), (enhanced_id, d("2027-09-30")));
        let s = a.state(&large, d("2027-10-01"));
        assert_eq!((s["sufficient"].as_bool(), s["valid_until"].as_str()), (Some(false), Some("2027-12-30")), "{s}");
        // A supplier that needs the standard checks only: the later check is what ends its cover.
        let s = a.state(&profile(None), d("2027-09-15"));
        assert_eq!((s["valid_until"].as_str(), s["due_soon"].as_bool()), (Some("2027-12-30"), Some(false)), "{s}");
    }
}
