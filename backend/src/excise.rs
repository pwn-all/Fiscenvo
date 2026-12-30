//! UAE Excise Tax (docs/EXCISE.md): the company's excise profile, excise goods and their tax, the taxable
//! events and deductions derived from stock movements, transfers and invoices, the monthly return figures
//! in the EX201 layout (filed through the workflow in `filings.rs`), ledger postings, the excise period
//! lock, and digital tax stamp records with the stamp rule on releases and sales.
//!
//! Nothing is stored twice: like stock, excise is derived from the documents every time, so the return,
//! the ledger and the FTA Audit File always agree. Only a registered company has excise events; for
//! everyone else the excise a supplier charged is simply part of the purchase cost.
use std::collections::{HashMap, HashSet};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, Month, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::filings::{self, Period};
use crate::inventory::{self, Location};
use crate::invoices::{self, Stored};
use crate::items::{self, Event, EventKind, Item};
use crate::ledger::{PostLine, Posting, acct};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "excise_settings.data",
        aad: "excise_settings",
        select: "SELECT company_id AS id, data FROM excise_settings WHERE company_id = $1",
        update: "UPDATE excise_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "excise_stamps.data",
        aad: "excise_stamps",
        select: "SELECT id, data FROM excise_stamps WHERE company_id = $1",
        update: "UPDATE excise_stamps SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Profile
// ---------------------------------------------------------------------------

/// Why the company is registered (Federal Decree-Law No. 7 of 2017, Art. 4, 5 and 8).
pub const ACTIVITIES: [&str; 4] = ["importer", "producer", "stockpiler", "warehouse_keeper"];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Profile {
    pub registered: bool,
    /// The excise TRN from the registration certificate.
    pub trn: Option<String>,
    /// Effective date of the excise registration: events before it are not the company's excise.
    pub registered_from: Option<String>,
    pub activities: Vec<String>,
    /// A judgement the app cannot make: the company keeps the proof of export the Executive Regulation
    /// asks for before excise paid on exported goods can be deducted. Off: exports are listed, not deducted.
    pub export_evidence: bool,
}

impl Profile {
    fn normalize(&mut self) {
        self.trn = self
            .trn
            .take()
            .map(|t| t.chars().filter(char::is_ascii_digit).collect())
            .filter(|t: &String| !t.is_empty());
        self.activities.sort();
        self.activities.dedup();
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if self.registered {
            match &self.trn {
                None => e.add("trn", "required"),
                Some(t) if t.len() != 15 || !t.starts_with('1') => e.add("trn", "invalid"),
                _ => {}
            }
            match self.registered_from.as_deref() {
                None => e.add("registered_from", "required"),
                Some(d) if v::parse_date(d).is_none() => e.add("registered_from", "invalid_date"),
                _ => {}
            }
            if self.activities.is_empty() {
                e.add("activities", "required");
            }
        }
        if self.activities.iter().any(|a| !ACTIVITIES.contains(&a.as_str())) {
            e.add("activities", "invalid");
        }
        e.finish()
    }

    /// Registered on `d` (events before the registration are not counted).
    pub fn active_on(&self, d: Date) -> bool {
        self.registered && self.registered_from.as_deref().and_then(v::parse_date).is_some_and(|f| f <= d)
    }
}

pub async fn load_profile(st: &AppState, ctx: &CompanyCtx) -> AppResult<Profile> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM excise_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    match row {
        Some(d) => open_doc(&ctx.dek, "excise_settings", ctx.id, &d),
        None => Ok(Profile::default()),
    }
}

// ---------------------------------------------------------------------------
// Excise goods and rates
// ---------------------------------------------------------------------------

/// Excise goods (Cabinet Decision No. 197 of 2025, Art. 2 and 10). `carbonated` is kept for periods
/// before 2026: Cabinet Decision No. 52 of 2019 taxed carbonated drinks at 50% until 31 December 2025.
pub const CATEGORIES: [&str; 7] =
    ["cigarettes", "tobacco", "e_liquid", "e_device", "energy", "sweetened", "carbonated"];

/// Categories with a minimum excise price per cigarette, gram or ml (`minimum_price`): their content is required.
pub const CONTENT_CATEGORIES: [&str; 3] = ["cigarettes", "tobacco", "e_liquid"];

/// What an item needs for its tax (encrypted with the item).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ExciseItem {
    /// `CATEGORIES`
    pub category: String,
    /// Designated retail sales price per unit: the higher of the recommended retail price and the
    /// average market retail price, both net of VAT and including the excise (CD 197/2025, Art. 12).
    pub retail_price: Decimal,
    /// The FTA standard price list's price per unit, when the item is on it (CD 197/2025, Art. 11(1)(a)).
    pub standard_price: Option<Decimal>,
    /// Cigarettes, grams of tobacco or ml of liquid per unit: the minimum excise price from 1 September
    /// 2026 (Cabinet Decision No. 137 of 2026, Art. 2).
    pub content: Option<Decimal>,
    /// Litres of ready-to-drink volume per unit (sweetened drinks, CD 197/2025, Art. 10(2)).
    pub volume_l: Option<Decimal>,
    /// Sugar and other sweeteners in grams per 100 ml of the ready-to-drink product (FTA Decision No. 10 of 2025).
    pub sugar_g: Option<Decimal>,
    pub lab_report: Option<LabReport>,
    #[serde(skip)]
    pub evidence_from: Option<Date>,
    /// The goods must carry digital tax stamps (Cabinet Decision No. 42 of 2018; FTA Decision No. 3 of 2021).
    pub stamps: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LabReport {
    pub file_id: Uuid,
    pub version_id: Uuid,
    pub accepted_on: String,
    pub accredited: bool,
}

impl ExciseItem {
    pub async fn check_report(&self, st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
        if let Some(r) = &self.lab_report {
            let exists = crate::files::visible(st, ctx, r.file_id, false).await?
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM file_versions WHERE file_id = $1 AND id = $2 AND company_id = $3)",
                )
                .bind(r.file_id)
                .bind(r.version_id)
                .bind(ctx.id)
                .fetch_one(&st.db)
                .await?;
            if !exists
                || !r.accredited
                || v::parse_date(&r.accepted_on).is_none()
                || self.sugar_g.is_none()
                || !matches!(self.category.as_str(), "sweetened" | "carbonated")
            {
                return Err(AppError::field("excise.lab_report", "invalid"));
            }
        }
        Ok(())
    }

    pub fn check(&self, e: &mut Errors) {
        let max = Decimal::from(1_000_000_000);
        if !CATEGORIES.contains(&self.category.as_str()) {
            e.add("excise.category", "invalid");
        }
        if self.retail_price <= Decimal::ZERO {
            e.add("excise.retail_price", "required"); // every declaration names the designated price
        } else {
            e.decimal("excise.retail_price", self.retail_price, Decimal::ZERO, max, 4);
        }
        if let Some(p) = self.standard_price {
            e.decimal("excise.standard_price", p, Decimal::ZERO, max, 4);
        }
        if let Some(c) = self.content {
            e.decimal("excise.content", c, Decimal::new(1, 4), Decimal::from(1_000_000), 4);
        }
        if let Some(l) = self.volume_l {
            e.decimal("excise.volume_l", l, Decimal::new(1, 4), Decimal::from(100_000), 4);
        }
        if let Some(s) = self.sugar_g {
            e.decimal("excise.sugar_g", s, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
        }
        // Drinks are taxed per litre from 2026, so the volume is needed; sugar is optional (Art. 13(4)).
        if matches!(self.category.as_str(), "sweetened" | "carbonated") && self.volume_l.is_none() {
            e.add("excise.volume_l", "required");
        }
        // Without it the minimum excise price would be nil (CD 55/2019 and CD 137/2026, Art. 2).
        if CONTENT_CATEGORIES.contains(&self.category.as_str()) && self.content.is_none() {
            e.add("excise.content", "required");
        }
    }

    /// Saved before the content was required: a taxable event on `date` would miss the minimum price.
    pub fn content_missing(&self, date: Date) -> bool {
        CONTENT_CATEGORIES.contains(&self.category.as_str())
            && self.content.is_none()
            && date >= minimum_price_from(&self.category)
    }
}

/// The rate that applies on a date.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rate {
    /// Percent of the excise price.
    Percent(Decimal),
    /// AED per litre of ready-to-drink volume.
    PerLitre(Decimal),
}

impl Rate {
    /// The figure the FAF Stock File shows as ExciseRate (percent, or AED per litre).
    pub fn figure(self) -> Decimal {
        match self {
            Rate::Percent(p) | Rate::PerLitre(p) => p,
        }
    }
}

fn day(y: i32, m: Month, d: u8) -> Date {
    Date::from_calendar_date(y, m, d).expect("valid date")
}

/// Cabinet Decision No. 197 of 2025 (the sugar bands) takes effect on 1 January 2026.
pub fn sugar_model_from() -> Date {
    day(2026, Month::January, 1)
}

/// Minimum excise prices: cigarettes and tobacco since 1 December 2019 (Cabinet Decision No. 55 of 2019,
/// Art. 2), e-liquids since 1 September 2026 (Cabinet Decision No. 137 of 2026, Art. 2, which replaced it).
pub fn minimum_price_from(category: &str) -> Date {
    if category == "e_liquid" { day(2026, Month::September, 1) } else { day(2019, Month::December, 1) }
}

/// The rate of an excise good on `date` (CD 197/2025, Art. 10(1); before 2026 CD 52/2019, Art. 12).
pub fn rate(item: &ExciseItem, date: Date) -> Rate {
    let pct = |p: i64| Rate::Percent(Decimal::from(p));
    match item.category.as_str() {
        "carbonated" | "sweetened" if date >= sugar_model_from() => {
            // Carbonated drinks are no longer a category: taxed only as sweetened drinks, by their sugar.
            // CD 197/2025 Art. 13(4). Protected pre-upgrade periods retain their recorded band.
            let accepted = item.evidence_from.is_some_and(|from| date < from)
                || item
                    .lab_report
                    .as_ref()
                    .is_some_and(|r| r.accredited && v::parse_date(&r.accepted_on).is_some_and(|on| on <= date));
            let sugar = item.sugar_g.filter(|_| accepted).unwrap_or(Decimal::from(8));
            Rate::PerLitre(if sugar >= Decimal::from(8) {
                Decimal::new(109, 2)
            } else if sugar >= Decimal::from(5) {
                Decimal::new(79, 2)
            } else {
                Decimal::ZERO
            })
        }
        "carbonated" | "sweetened" => pct(50),
        _ => pct(100),
    }
}

/// The minimum excise price of one unit on `date` (CD 55/2019 and CD 137/2026, Art. 2): AED 0.4 per
/// cigarette, 0.1 per gram of water-pipe and similar tobacco, 1 per ml of e-liquid.
fn minimum_price(item: &ExciseItem, date: Date) -> Decimal {
    let per = match item.category.as_str() {
        "cigarettes" => Decimal::new(4, 1),
        "tobacco" => Decimal::new(1, 1),
        "e_liquid" => Decimal::ONE,
        _ => return Decimal::ZERO,
    };
    if date < minimum_price_from(&item.category) { Decimal::ZERO } else { per * item.content.unwrap_or_default() }
}

/// Excise on one unit, rounded to four decimals as the FTA registers it (CD 197/2025, Art. 10(4)), half away from
/// zero like VAT ("simple arithmetic rules", RD Appendix 2); `half_up` false keeps the midpoint-to-even rounding the
/// returns approved before that change were made with (`Books::half_up`). The excise price is the higher of the
/// standard price and the designated retail sales price less the tax included in it (Art. 11), and not below the
/// minimum price.
pub fn unit_tax(item: &ExciseItem, date: Date, half_up: bool) -> Decimal {
    let price = |included: Decimal| {
        item.standard_price.unwrap_or_default().max(item.retail_price - included).max(minimum_price(item, date))
    };
    let exact = match rate(item, date) {
        Rate::Percent(p) => {
            let r = p / Decimal::ONE_HUNDRED;
            price(item.retail_price * r / (Decimal::ONE + r)) * r
        }
        Rate::PerLitre(aed) => item.volume_l.unwrap_or_default() * aed,
    };
    if half_up {
        exact.round_dp_with_strategy(4, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
    } else {
        exact.round_dp(4)
    }
}

/// `(value, tax)` of `quantity` units on `date`, in fils: the value is at the designated retail sales
/// price, as the FTA's declarations show it.
pub fn tax(item: &ExciseItem, date: Date, quantity: Decimal, half_up: bool) -> (Decimal, Decimal) {
    (round2(item.retail_price * quantity), round2(unit_tax(item, date, half_up) * quantity))
}

// ---------------------------------------------------------------------------
// Movement events
// ---------------------------------------------------------------------------

/// What a stock movement of excise goods is for excise. Receipts: an import or production (else a
/// purchase of duty-paid goods). Negative adjustments: `input` (used to make other excise goods),
/// `consumed` (used up inside a designated zone), `lost` (a shortage the FTA did not excuse) and
/// `destroyed` (destroyed with the FTA's approval, a notified shortage, or a natural one within a valid laboratory report and
/// declared: docs/EXCISE.md "Natural shortage").
pub const RECEIPT_EVENTS: [&str; 2] = ["import", "production"];
pub const ADJUSTMENT_EVENTS: [&str; 4] = ["input", "consumed", "lost", "destroyed"];

pub fn movement_event_ok(kind: &str, quantity: Decimal, event: &str) -> bool {
    match kind {
        "receipt" => RECEIPT_EVENTS.contains(&event),
        "adjustment" => quantity < Decimal::ZERO && ADJUSTMENT_EVENTS.contains(&event),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Taxable events and deductions
// ---------------------------------------------------------------------------

fn ymd<S: serde::Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(d)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Declaration {
    pub per_unit: Decimal,
    pub file: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<Uuid>,
}

impl Declaration {
    pub async fn validate(
        &self,
        st: &AppState,
        ctx: &CompanyCtx,
        item: &Item,
        m: &items::MovementData,
    ) -> AppResult<Uuid> {
        // Opening stock carries the duty paid before the books started here, with its evidence, like a purchase.
        if !matches!(m.kind.as_str(), "receipt" | "opening") || m.excise.is_some() || item.data.excise.is_none() {
            return Err(AppError::field("supplier_excise_declaration", "invalid"));
        }
        let mut errors = Errors::default();
        errors.decimal(
            "supplier_excise_declaration.per_unit",
            self.per_unit,
            Decimal::new(1, 4),
            Decimal::from(1_000_000_000),
            4,
        );
        errors.finish()?;
        if !crate::files::visible(st, ctx, self.file, false).await? {
            return Err(AppError::field("supplier_excise_declaration.file", "invalid"));
        }
        sqlx::query_scalar(
            "SELECT id FROM file_versions WHERE company_id=$1 AND file_id=$2
            AND ($3::uuid IS NULL OR id=$3) ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(ctx.id)
        .bind(self.file)
        .bind(self.version_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::field("supplier_excise_declaration.file", "invalid"))
    }

    /// The file row serialises a receipt with trashing its declaration. Either the receipt keeps the
    /// proof or the file has already gone to the trash and the receipt fails in the same transaction.
    pub(crate) async fn retain(&self, db: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
        let held = sqlx::query("UPDATE files SET excise_evidence=true WHERE company_id=$1 AND id=$2
            AND deleted_at IS NULL AND EXISTS (SELECT 1 FROM file_versions WHERE company_id=$1 AND file_id=$2 AND id=$3)")
            .bind(ctx.id).bind(self.file).bind(self.version_id).execute(db).await?;
        if held.rows_affected() != 1 {
            return Err(AppError::field("supplier_excise_declaration.file", "invalid"));
        }
        Ok(())
    }
}

/// The purge runs without company keys. Keep potential evidence until a visit can read the legacy
/// declarations. The flag only changes from unknown to known, or to true when a receipt is posted.
pub(crate) async fn index_declarations(db: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    let pending: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM files WHERE company_id=$1 AND excise_evidence IS NULL)")
            .bind(ctx.id)
            .fetch_one(&mut *db)
            .await?;
    if pending {
        let ids: Vec<_> = items::every_movement(db, ctx)
            .await?
            .iter()
            .filter_map(|m| m.data.supplier_excise_declaration.as_ref().map(|d| d.file))
            .collect();
        sqlx::query("UPDATE files SET excise_evidence = id = ANY($2) WHERE company_id=$1 AND excise_evidence IS NULL")
            .bind(ctx.id)
            .bind(&ids)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Verify evidence against the company's original versions in one read. A receipt predating version
/// references uses the version that was current when it was recorded, never a later replacement.
async fn check_versions(st: &AppState, ctx: &CompanyCtx, movements: &mut [items::StoredMovement]) -> AppResult<()> {
    let mut ids = Vec::new();
    let mut files = Vec::new();
    let mut versions = Vec::new();
    for m in movements.iter() {
        if let Some(d) = &m.data.supplier_excise_declaration {
            ids.push(m.id);
            files.push(d.file);
            versions.push(d.version_id);
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    let valid: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT m.id, v.id FROM unnest($2::uuid[], $3::uuid[], $4::uuid[]) AS u(movement, file, version)
         JOIN stock_movements m ON m.company_id=$1 AND m.id=u.movement
         JOIN files f ON f.company_id=$1 AND f.id=u.file AND f.deleted_at IS NULL
         CROSS JOIN LATERAL (
             SELECT id FROM file_versions WHERE company_id=$1 AND file_id=f.id
             AND (id=u.version OR (u.version IS NULL AND created_at<=m.created_at))
             ORDER BY created_at DESC, id DESC LIMIT 1
         ) v",
    )
    .bind(ctx.id)
    .bind(&ids)
    .bind(&files)
    .bind(&versions)
    .fetch_all(&st.db)
    .await?;
    let found: HashMap<_, _> = valid.into_iter().collect();
    for m in movements {
        if let Some(d) = &mut m.data.supplier_excise_declaration {
            d.version_id = found.get(&m.id).copied();
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
struct PaidLayer {
    receipt: Uuid,
    lot: Option<String>,
    quantity: Decimal,
    tax: Decimal,
    /// Its part of the tax an approved EX203D charged on the units on hand the day a rate rose (`Raised`).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    stockpile_tax: Decimal,
    file: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version_id: Option<Uuid>,
    supported: bool,
}

/// A line of an approved EX203D: the tax it charged on `units` of an item on hand as `date` began.
#[derive(Clone, Debug)]
pub struct Raised {
    date: Date,
    item_id: Uuid,
    units: Decimal,
    tax: Decimal,
    /// Units the schedule left out: they paid none of its tax, and nothing says which they are.
    excluded: Decimal,
}

impl Raised {
    /// The lines of a schedule as `schedule` writes them.
    pub fn of(lines: &[Value]) -> impl Iterator<Item = Self> + '_ {
        let num = |v: &Value| v.as_str()?.parse::<Decimal>().ok();
        lines.iter().filter_map(move |l| {
            Some(Self {
                date: v::parse_date(l["date"].as_str()?)?,
                item_id: l["item_id"].as_str()?.parse().ok()?,
                units: num(&l["on_hand"])?,
                tax: num(&l["tax"])?,
                excluded: num(&l["excluded"]).unwrap_or_default(),
            })
        })
    }
}

/// A transfer owns its layers between dispatch and arrival. A local sale reserves its own layers
/// for a possible return. Neither makes paid units available to another warehouse.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Place {
    Warehouse(Uuid),
    InTransit(Uuid),
    Sold(Uuid),
}

fn take_layers(pool: &mut Vec<PaidLayer>, lot: &Option<String>, qty: &mut Decimal, out: &mut Vec<PaidLayer>) {
    for layer in pool.iter_mut().filter(|l| lot.is_none() || l.lot == *lot) {
        if *qty <= Decimal::ZERO {
            break;
        }
        let n = (*qty).min(layer.quantity);
        // Keep a balance in fils so the last part receives precisely the remaining duty.
        let part = |tax: Decimal| if n == layer.quantity { tax } else { round2(tax * n / layer.quantity) };
        let (amount, stockpile_tax) = (part(layer.tax), part(layer.stockpile_tax));
        layer.tax -= amount;
        layer.stockpile_tax -= stockpile_tax;
        layer.quantity -= n;
        *qty -= n;
        out.push(PaidLayer { tax: amount, stockpile_tax, quantity: n, ..layer.clone() });
    }
    pool.retain(|l| l.quantity > Decimal::ZERO);
}

/// Shares the tax of a schedule over the units of its item on hand, those on their way between warehouses too: the goods
/// it was charged on bear it from then on, and an export of them gives it back (Excise ER Art. 16(2)). Units the layers do
/// not hold (bought before the registration) keep theirs.
fn raise(stock: &mut HashMap<(Uuid, Place), Vec<PaidLayer>>, r: &Raised) {
    let held = |k: &&(Uuid, Place)| k.0 == r.item_id && !matches!(k.1, Place::Sold(_));
    let mut places: Vec<_> = stock.keys().filter(held).copied().collect();
    places.sort();
    let (mut units, mut tax) = (r.units, r.tax);
    for place in places {
        for l in stock.get_mut(&place).into_iter().flatten().filter(|l| l.quantity > Decimal::ZERO) {
            let n = l.quantity.min(units);
            if n <= Decimal::ZERO {
                return;
            }
            let part = if n == units { tax } else { round2(tax * n / units) };
            l.stockpile_tax += part;
            (units, tax) = (units - n, tax - part);
        }
    }
}

/// Excise ER Art. 16(2)–(4): only duty previously paid on the same goods. Allocation also follows
/// untaxed transfers and sales, omitted from the declarations once their layers have moved.
/// `raised`: the approved schedules, by day, and the day from which a deduction gives their tax back.
fn replay_layers(
    events: &mut [Ev],
    paid_from: Option<Date>,
    locations: bool,
    invoices: &[Stored],
    (raised, raised_from): (&[Raised], Option<Date>),
) {
    let returns: HashMap<Uuid, &Stored> =
        invoices.iter().filter(|s| s.doc.input.credit_note.is_some()).map(|s| (s.id, s)).collect();
    let sent = invoices::dispatches(invoices);
    let mut stock: HashMap<(Uuid, Place), Vec<PaidLayer>> = HashMap::new();
    events.sort_by_key(|e| {
        let rank = if !locations {
            u8::from(!e.incoming())
        } else if e.source == "transfer" {
            1
        } else if e.incoming() {
            0
        } else {
            2
        };
        // The legs of transfers in the order they took place, as stock costing replays them (`items::value_with`).
        (e.date, rank, e.leg.filter(|_| locations), e.source_id)
    });
    let mut raised = raised.iter().peekable();
    for e in events.iter_mut() {
        while let Some(r) = raised.next_if(|r| r.date <= e.date) {
            raise(&mut stock, r);
        }
        let incoming = e.incoming();
        let here = Place::Warehouse(if locations { e.location_id } else { Uuid::nil() });
        let transit = Place::InTransit(e.source_id);
        let source = if locations && matches!(e.kind, "release" | "arrival" | "enter_zone") { transit } else { here };
        let target = match e.kind {
            "dispatch" => Some(transit),
            "arrival" | "return" => Some(here),
            "issue" if locations && e.source == "invoice" => Some(Place::Sold(e.source_id)),
            _ => None,
        };
        if !incoming && e.box_id != "7" && e.kind != "issue" && target.is_none() {
            continue;
        }
        let mut left = e.quantity;
        let mut tax = e.tax;
        let mut parts: Vec<_> = e.lots.iter().map(|l| (l.lot.clone(), l.quantity)).collect();
        let rest = left - parts.iter().map(|l| l.1).sum::<Decimal>();
        if rest > Decimal::ZERO {
            parts.push((None, rest));
        }
        for (lot, mut qty) in parts {
            if incoming {
                let part = if qty == left { tax } else { round2(tax * qty / left) };
                let supported = e.kind != "purchase" || e.file.is_some() && (!locations || e.version_id.is_some());
                stock.entry((e.item_id, source)).or_default().push(PaidLayer {
                    receipt: e.source_id,
                    lot,
                    quantity: qty,
                    tax: if supported { part } else { Decimal::ZERO },
                    stockpile_tax: Decimal::ZERO,
                    file: e.file,
                    version_id: if locations { e.version_id } else { None },
                    supported,
                });
                tax -= part;
                left -= qty;
                continue;
            }
            if e.kind == "return" {
                // A credit may name several invoices. Take their unreturned units in reference order.
                if let Some(note) = returns.get(&e.source_id) {
                    for id in invoices::credits::references(note) {
                        let id = sent.get(&id).copied().unwrap_or(id);
                        if let Some(pool) = stock.get_mut(&(e.item_id, Place::Sold(id))) {
                            take_layers(pool, &lot, &mut qty, &mut e.paid);
                        }
                    }
                }
            } else if let Some(pool) = stock.get_mut(&(e.item_id, source)) {
                take_layers(pool, &lot, &mut qty, &mut e.paid);
            }
            if qty > Decimal::ZERO {
                e.missing = true;
                // Unmatched units still travel in FIFO order. They cannot acquire another receipt's duty.
                if target.is_some() {
                    e.paid.push(PaidLayer {
                        receipt: e.source_id,
                        lot,
                        quantity: qty,
                        tax: Decimal::ZERO,
                        stockpile_tax: Decimal::ZERO,
                        file: None,
                        version_id: None,
                        supported: false,
                    });
                }
            }
        }
        if let Some(dest) = target {
            stock.entry((e.item_id, dest)).or_default().append(&mut e.paid);
        } else if e.box_id == "7" {
            // Deductions of days closed or approved before the rule keep the receipts' duty alone.
            if raised_from.is_some_and(|d| e.date < d) {
                e.paid.iter_mut().for_each(|l| l.stockpile_tax = Decimal::ZERO);
            }
            if paid_from.is_none_or(|d| e.date >= d) {
                e.missing |= e.paid.iter().any(|l| !l.supported);
                e.tax = -e.paid.iter().map(|l| l.tax + l.stockpile_tax).sum::<Decimal>();
            } else {
                e.missing = false;
            }
        }
    }
}

fn allocate(
    events: &mut Vec<Ev>,
    paid_from: Option<Date>,
    movements_from: Option<Date>,
    invoices: &[Stored],
    raised: (&[Raised], Option<Date>),
) {
    replay_layers(events, paid_from, true, invoices, raised);
    if let Some(from) = movements_from {
        // Reconstruct the frozen declarations under their original pooled FIFO. Replaying all physical
        // movements above still locates the remaining stock and any sales that can be returned.
        let mut old: Vec<_> = events
            .iter()
            .filter(|e| e.date < from && !matches!(e.kind, "dispatch" | "arrival" | "return"))
            .cloned()
            .collect();
        let mut remaining = HashMap::new();
        for e in &mut old {
            if e.incoming() {
                *remaining.entry((e.item_id, e.source_id)).or_insert(Decimal::ZERO) += e.tax;
            }
            e.paid.clear();
            e.missing = false;
        }
        replay_layers(&mut old, paid_from, false, &[], (&[], None));
        // If a closed claim used a different warehouse's receipt, never deduct that duty twice.
        for e in old.iter().filter(|e| e.box_id == "7") {
            for l in &e.paid {
                *remaining.entry((e.item_id, l.receipt)).or_default() -= l.tax;
            }
        }
        events.retain(|e| e.date >= from);
        for e in events.iter_mut().filter(|e| e.box_id == "7") {
            for l in &mut e.paid {
                if let Some(balance) = remaining.get_mut(&(e.item_id, l.receipt)) {
                    let allowed = l.tax.min((*balance).max(Decimal::ZERO));
                    if allowed < l.tax {
                        e.missing = true;
                        e.tax += l.tax - allowed;
                        l.tax = allowed;
                        l.supported = false;
                    }
                    *balance -= allowed;
                }
            }
        }
        events.extend(old);
    }
    events.retain(|e| !e.box_id.is_empty());
    events.sort_by_key(|e| (e.date, e.source_id));
}

impl Ev {
    fn incoming(&self) -> bool {
        self.kind == "purchase" || (self.capitalise && self.box_id != "7")
    }
}

/// One excise event: tax due (`tax` ≥ 0, boxes 1–4 of the EX200 return) or deductible (`tax` ≤ 0, box 7).
#[derive(Serialize, Clone, Debug)]
pub struct Ev {
    pub tax_paid_per_unit: Option<Decimal>,
    lots: Vec<items::LotLine>,
    paid: Vec<PaidLayer>,
    file: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version_id: Option<Uuid>,
    missing: bool,
    /// A transfer's leg: its place among the company's (`inventory::TransferDoc::sent_order`).
    #[serde(skip)]
    leg: Option<i64>,
    #[serde(serialize_with = "ymd")]
    pub date: Date,
    pub item_id: Uuid,
    /// Due: `import`, `production`, `release`, `consumed`, `lost`. Deductible: `export`, `input`, `enter_zone`.
    pub kind: &'static str,
    /// EX200 box: 1 import, 2 production, 3 release from a zone without customs clearance, 4 with customs
    /// clearance, 7 deductible.
    #[serde(rename = "box")]
    pub box_id: &'static str,
    pub quantity: Decimal,
    /// Value at the designated retail sales price (AED).
    pub value: Decimal,
    pub tax: Decimal,
    pub location_id: Uuid,
    pub source: &'static str,
    pub source_id: Uuid,
    pub reference: String,
    /// The goods stay in the company's stock: the tax is part of their cost (IAS 2.11).
    pub capitalise: bool,
}

/// What the events are derived from.
pub struct Books {
    pub profile: Profile,
    /// Stock-tracked excise goods.
    pub items: HashMap<Uuid, Item>,
    pub locations: Vec<Location>,
    pub movements: Vec<items::StoredMovement>,
    pub transfers: Vec<inventory::Stored<inventory::TransferDoc>>,
    /// Issued invoices and credit notes (empty when only stock events are needed).
    pub invoices: Vec<Stored>,
    /// From this day excise per unit rounds half away from zero (`unit_tax`); `None`: always (migration 0097).
    pub half_up_from: Option<Date>,
    paid_from: Option<Date>,
    movements_from: Option<Date>,
    /// From this day the legs of transfers replay in the order they took place, before it in the order the transfers were
    /// drafted (`ledger::Rules::credited`); `None`: always.
    legs_from: Option<Date>,
    /// The tax of approved EX203D schedules, by day, which deductions give back from `legs_from` on. The return, the ledger
    /// and the audit file read it (`events`): box 5 is in no stock cost, so neither is what comes back of it (`cost_events`).
    raised: Vec<Raised>,
}

impl Books {
    /// Everything for a registered company; `None` when the company is not registered for excise.
    pub async fn load(st: &AppState, ctx: &CompanyCtx, with_invoices: bool) -> AppResult<Option<Books>> {
        let profile = load_profile(st, ctx).await?;
        if !profile.registered {
            return Ok(None);
        }
        Ok(Some(Self::load_with(st, ctx, with_invoices, profile).await?))
    }

    async fn load_with(st: &AppState, ctx: &CompanyCtx, with_invoices: bool, profile: Profile) -> AppResult<Books> {
        let (evidence_from, paid_from, half_up_from, movements_from) = sqlx::query_as(
            "SELECT excise_evidence_from, excise_paid_from, excise_half_up_from, excise_movements_from FROM companies WHERE id=$1"
        ).bind(ctx.id).fetch_one(&st.db).await?;
        let items = items::load_items(st, ctx)
            .await?
            .into_iter()
            .filter(|i| i.data.excise.is_some() && i.data.track_stock)
            .map(|mut i| {
                if let Some(x) = &mut i.data.excise {
                    x.evidence_from = evidence_from;
                }
                (i.id, i)
            })
            .collect();
        let invoices = if with_invoices {
            invoices::load_all(st, ctx).await?.into_iter().filter(|s| s.issued() && s.imported.is_none()).collect()
        } else {
            Vec::new()
        };
        let mut movements = items::load_movements(st, ctx).await?;
        check_versions(st, ctx, &mut movements).await?;
        Ok(Books {
            profile,
            items,
            locations: inventory::load_locations(st, ctx).await?,
            movements,
            transfers: inventory::load_transfers(st, ctx).await?,
            invoices,
            paid_from,
            half_up_from,
            movements_from,
            legs_from: crate::ledger::rules(st, ctx).await?.credited,
            raised: Vec::new(),
        })
    }

    fn raise(&mut self, mut raised: Vec<Raised>) {
        raised.sort_by_key(|r| (r.date, r.item_id));
        self.raised = raised;
    }

    /// Whether excise per unit rounds half away from zero on `date` (`unit_tax`).
    pub fn half_up(&self, date: Date) -> bool {
        self.half_up_from.is_none_or(|from| date >= from)
    }

    /// The designated zone a location is, if it is one.
    pub fn zone(&self, location: Uuid) -> Option<&Location> {
        self.locations.iter().find(|l| l.id == location && l.data.designated_zone.is_some())
    }

    pub fn main(&self) -> Uuid {
        inventory::main_location(&self.locations)
    }

    pub fn excise(&self, item: Uuid) -> Option<(&Item, &ExciseItem)> {
        let i = self.items.get(&item)?;
        Some((i, i.data.excise.as_ref()?))
    }

    /// EX200 box of a release from `zone`: 4 when the zone's releases go through customs.
    fn release_box(&self, zone: Uuid) -> &'static str {
        if self.zone(zone).is_some_and(|l| l.data.zone_customs) { "4" } else { "3" }
    }
}

/// Excise ER Arts. 12 and 14: a billing address does not establish that goods left the State.
/// The deliver-to address takes precedence. An export without a separate address uses the declared
/// export's overseas buyer. Earlier locked books keep the old country test (migration 0521).
pub fn destination<'a>(b: &Books, s: &'a Stored) -> Option<&'a str> {
    let i = &s.doc.input;
    let buyer = s.doc.customer.as_ref().map(|c| c.data.address.country.as_str());
    let country = if legacy_movement(b, s) {
        buyer
    } else if let Some(address) = i.delivery.as_ref().and_then(|d| d.address.as_ref()) {
        Some(address.country.as_str())
    } else if i.flag(crate::pint_ae::FLAG_EXPORT) || invoices::goods_export(s) && export_deducted(b, s) {
        buyer
    } else {
        None
    };
    country.filter(|c| !c.is_empty() && *c != "AE")
}

fn legacy_movement(b: &Books, s: &Stored) -> bool {
    v::parse_date(invoices::stock_day(s)).zip(b.movements_from).is_some_and(|(day, from)| day < from)
}

/// Goods change hands (`invoices::goods_move`, frozen on the document when it is issued); price and tax
/// corrections move nothing, so they are no excise event and need no stamps. Stock uses the same answer.
/// Documents issued before the decision was recorded keep their old meaning: every credit note took goods
/// back, so filed periods never change.
pub fn moves_goods(s: &Stored) -> bool {
    match s.doc.moves_goods {
        Some(m) => m,
        None if s.issued() => s.doc.input.debit_note.is_none(),
        None => invoices::goods_move(&s.kind, &s.doc.input),
    }
}

/// What an issued invoice of excise goods is for excise: a sale in the UAE from a designated zone
/// releases the goods (Executive Regulation Art. 12); an export of duty-paid goods is deductible when the
/// company keeps the proof of export (Law Art. 16(1)(a), Executive Regulation Art. 16). Exports from a
/// zone stay suspended (Law Art. 12–13), duty-paid UAE sales owe nothing more, and credit notes change
/// nothing (see the return's checks).
pub fn invoice_kind(b: &Books, s: &Stored) -> Option<&'static str> {
    // Goods billed again on a copy were released, or exported, once (`InvoiceDoc::dispatched_by`).
    if s.kind != "invoice" || !moves_goods(s) || s.doc.dispatched_by.is_some() {
        return None;
    }
    let zone = b.zone(s.doc.input.location_id.unwrap_or(b.main())).is_some();
    let abroad = destination(b, s).is_some();
    match (zone, abroad) {
        (true, true) if legacy_movement(b, s) || export_deducted(b, s) => None,
        (true, _) => Some("release"),
        (false, true) if export_deducted(b, s) => Some("export"),
        _ => None,
    }
}

/// An export's excise is deducted (on its date) once its own evidence was complete while that date's excise period was
/// open (`ExportEvidence::excise_deducted`, invoices issued from per-export evidence on); documents issued before, when
/// the company keeps the proof of its exports (`Profile::export_evidence`).
pub fn export_deducted(b: &Books, s: &Stored) -> bool {
    // A customs suspension alone proves a zone export (Art. 14), not a deduction of paid duty
    // under Art. 16(6), which requires the evidence of physical export.
    if !legacy_movement(b, s)
        && s.doc.export_evidence.as_ref().is_some_and(|e| e.suspension)
        && b.zone(s.doc.input.location_id.unwrap_or(b.main())).is_none()
    {
        return false;
    }
    match s.doc.export_evidence_required {
        true => s.doc.export_evidence.as_ref().is_some_and(|e| e.excise_deducted),
        false => b.profile.export_evidence,
    }
}

/// Every excise event of the company from its registration on (docs/EXCISE.md "Taxable events").
pub fn derive(b: &Books) -> Vec<Ev> {
    let mut out = Vec::new();
    let main = b.main();
    let mut push = |date: Date,
                    item: &ExciseItem,
                    item_id,
                    kind,
                    box_id,
                    qty: Decimal,
                    loc,
                    source,
                    id,
                    reference: &str,
                    lots: &[items::LotLine],
                    declaration: Option<&Declaration>,
                    frozen: Option<Decimal>,
                    leg: Option<i64>| {
        if !b.profile.active_on(date) || qty.is_zero() {
            return;
        }
        // A report accepted after entry can reclassify an open receipt from its effective date.
        // ensure_item_unchanged compares the resulting events before allowing a change.
        let frozen = frozen.filter(|_| {
            date < sugar_model_from()
                || !matches!(item.category.as_str(), "sweetened" | "carbonated")
                || item.evidence_from.is_some_and(|from| date < from)
        });
        let (value, mut t) = tax(item, date, qty, b.half_up(date));
        let per_unit = if kind == "purchase" {
            let per = declaration.map(|d| d.per_unit);
            t = round2(per.unwrap_or_default() * qty);
            per
        } else {
            if let Some(rate) = frozen {
                t = round2(rate * qty);
            }
            (box_id != "7").then(|| frozen.unwrap_or_else(|| unit_tax(item, date, b.half_up(date))))
        };
        out.push(Ev {
            tax_paid_per_unit: per_unit,
            lots: lots.to_vec(),
            file: declaration.map(|d| d.file),
            version_id: declaration.and_then(|d| d.version_id),
            paid: Vec::new(),
            missing: false,
            leg: leg.filter(|_| b.legs_from.is_none_or(|from| date >= from)),
            date,
            item_id,
            kind,
            box_id,
            quantity: qty,
            value,
            tax: if box_id == "7" { -t } else { t },
            location_id: loc,
            source,
            source_id: id,
            reference: reference.to_string(),
            capitalise: matches!(kind, "import" | "production" | "enter_zone")
                || (kind == "release" && source == "transfer"),
        });
    };
    for m in &b.movements {
        let Some((_, x)) = b.excise(m.item_id) else { continue };
        let Some(date) = v::parse_date(&m.data.date) else { continue };
        let loc = m.data.location_id.unwrap_or(main);
        let zone = b.zone(loc).is_some();
        let (kind, box_id) = match (m.data.kind.as_str(), m.data.excise.as_deref(), zone) {
            // Imported into or produced in a designated zone: suspended until released (Law Art. 13).
            ("receipt", Some("import"), false) => ("import", "1"),
            // Produced goods are released when ready for retail sale (Executive Regulation Art. 12).
            ("receipt", Some("production"), false) => ("production", "2"),
            // Tax paid on goods that became part of other excise goods is deductible (Law Art. 16(1)(b)).
            ("adjustment", Some("input"), false) => ("input", "7"),
            // Consumption in a zone and shortages the FTA did not excuse are releases (Executive Regulation
            // Art. 12); goods destroyed with approval, or a notified or natural shortage, are not.
            ("adjustment", Some(k @ ("consumed" | "lost")), true) => {
                // Nothing crosses customs here, so box 3 even in a customs zone (EX202A, EX203B).
                (if k == "lost" { "lost" } else { "consumed" }, "3")
            }
            ("receipt" | "opening" | "adjustment", _, false) if m.data.quantity > Decimal::ZERO => ("purchase", ""),
            ("adjustment", _, false) => ("issue", ""),
            _ => continue,
        };
        let reference = m.data.permit_no.clone().or_else(|| m.data.reason.clone()).unwrap_or_default();
        push(
            date,
            x,
            m.item_id,
            kind,
            box_id,
            m.data.quantity.abs(),
            loc,
            "stock",
            m.id,
            &reference,
            &m.data.lots,
            m.data.supplier_excise_declaration.as_ref(),
            m.data.tax_paid_per_unit,
            None,
        );
    }
    for t in b.transfers.iter().filter(|t| t.status == "sent" || t.status == "received") {
        let d = &t.doc;
        let (from_zone, to_zone) =
            (b.zone(d.input.from_location_id).is_some(), b.zone(d.input.to_location_id).is_some());
        // Leaving a zone for a duty-paid location releases the goods on the day they leave; duty-paid goods
        // entering a zone are deductible when they arrive (EX202A "Enter DZ"); zone to zone is suspended
        // (Law Art. 14).
        if from_zone && to_zone {
            continue;
        }
        let from = d.input.from_location_id;
        let to = d.input.to_location_id;
        let legs = [
            if from_zone {
                ("release", b.release_box(from), &d.sent_date, from, d.sent_order)
            } else {
                ("dispatch", "", &d.sent_date, from, d.sent_order)
            },
            if to_zone {
                ("enter_zone", "7", &d.received_date, to, d.received_order)
            } else {
                ("arrival", "", &d.received_date, to, d.received_order)
            },
        ];
        for (kind, box_id, day, loc, leg) in legs {
            let Some(date) = day.as_deref().and_then(v::parse_date) else { continue };
            for l in &d.input.lines {
                let Some((_, x)) = b.excise(l.item_id) else { continue };
                push(
                    date,
                    x,
                    l.item_id,
                    kind,
                    box_id,
                    l.quantity,
                    loc,
                    "transfer",
                    t.id,
                    &t.number,
                    &l.lots,
                    None,
                    d.release_tax.get(&l.item_id).copied(),
                    leg,
                );
            }
        }
    }
    for s in &b.invoices {
        let Some(date) = v::parse_date(invoices::stock_day(s)) else { continue };
        let loc = s.doc.input.location_id.unwrap_or(main);
        let (kind, box_id) = match invoice_kind(b, s) {
            Some("release") => ("release", b.release_box(loc)),
            Some(k) => (k, "7"),
            None if s.kind == "invoice" && moves_goods(s) && b.zone(loc).is_none() => ("issue", ""),
            None if s.kind == "credit_note" && moves_goods(s) && b.zone(loc).is_none() => ("return", ""),
            _ => continue,
        };
        let number = s.number.clone().unwrap_or_default();
        for l in &s.doc.input.lines {
            let Some(id) = l.item_id else { continue };
            let Some((_, x)) = b.excise(id) else { continue };
            push(date, x, id, kind, box_id, l.quantity, loc, "invoice", s.id, &number, &l.lots, None, None, None);
        }
    }
    allocate(&mut out, b.paid_from, b.movements_from, &b.invoices, (&b.raised, b.legs_from));
    out
}

/// The events with the tax of the approved schedules in their deductions, for the ledger and the audit file. The return of a
/// month adds its own schedule as it stands (`figures`).
pub(crate) async fn events(st: &AppState, ctx: &CompanyCtx, b: &mut Books) -> AppResult<Vec<Ev>> {
    let events = derive(b);
    if !events.iter().any(|e| e.box_id == "7") {
        return Ok(events);
    }
    b.raise(filings::excise_schedules(st, ctx, None).await?);
    Ok(if b.raised.is_empty() { events } else { derive(b) })
}

/// The first month whose filed return would no longer agree with the ledger, or whose closed books would change, if the
/// schedule `lines` of the return starting on `start` began or stopped counting.
pub(crate) async fn closed_month_moved(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    lines: &Value,
) -> AppResult<Option<Date>> {
    let own: Vec<Raised> = Raised::of(lines.as_array().map_or(&[][..], Vec::as_slice)).collect();
    let mut shut: Vec<(Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'excise' \
         AND status IN ('submitted', 'filed') AND period_start > $2",
    )
    .bind(ctx.id)
    .bind(start)
    .fetch_all(&st.db)
    .await?;
    shut.extend(filings::books_closed_until(&st.db, ctx.id).await?.filter(|d| *d >= start).map(|d| (Date::MIN, d)));
    if own.is_empty() || shut.is_empty() {
        return Ok(None);
    }
    let Some(mut b) = Books::load(st, ctx, true).await? else { return Ok(None) };
    let mut raised = filings::excise_schedules(st, ctx, Some(start)).await?;
    b.raise(raised.clone());
    let without = derive(&b);
    raised.extend(own);
    b.raise(raised);
    let with = derive(&b);
    // The same events in the same order: only the deductions differ.
    let moved = without.iter().zip(&with).filter(|(x, y)| x.tax != y.tax).map(|(x, _)| x.date);
    let first = moved.filter(|d| shut.iter().any(|(from, to)| from <= d && d <= to)).min();
    Ok(first.and_then(|d| d.replace_day(1).ok()))
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Excise payable and excise cost (see `registry::module_postings`): tax due is Dr 5150 Excise tax /
/// Cr 2150 Excise tax payable, a deduction the reverse. Tax on goods that stay in stock then moves from
/// 5150 into Inventory through the valuation (`cost_events`), like the cost of digital tax stamps.
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let Some(mut b) = Books::load(st, ctx, true).await? else { return Ok(Vec::new()) };
    Ok(events(st, ctx, &mut b)
        .await?
        .iter()
        .filter(|e| !e.tax.is_zero())
        .map(|e| {
            let name = b.items.get(&e.item_id).map_or("", |i| i.data.name.as_str());
            let (debit, credit) = if e.tax > Decimal::ZERO {
                (acct::EXCISE_TAX, acct::EXCISE_PAYABLE)
            } else {
                (acct::EXCISE_PAYABLE, acct::EXCISE_TAX)
            };
            Posting {
                date: e.date,
                source: "excise",
                source_id: Some(e.source_id),
                reference: e.reference.clone(),
                memo: format!("Excise {}: {name}", e.kind),
                lines: vec![PostLine::debit(debit, e.tax.abs()), PostLine::credit(credit, e.tax.abs())],
            }
        })
        .collect())
}

/// Value-only stock events for the valuation: excise on goods that stay in stock, and the cost of the
/// digital tax stamps applied to them (both IAS 2.10–11). Empty unless the company is registered.
// shortcut: reloads the items, movements and transfers the valuation already decrypted; pass them in when
// valuations of excise-registered companies become a hot path.
pub async fn cost_events(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Event)>> {
    let Some(b) = Books::load(st, ctx, true).await? else { return Ok(Vec::new()) };
    let by_units: HashSet<Uuid> = b.movements.iter().filter(|m| m.data.excise_by_units).map(|m| m.id).collect();
    let mut out: Vec<(Uuid, Event)> = derive(&b)
        .into_iter()
        .filter(|e| e.capitalise && !e.tax.is_zero())
        .map(|e| {
            let ev = Event {
                date: e.date,
                kind: EventKind::Excise,
                quantity: Decimal::ZERO,
                unit_cost: Some(e.tax),
                written_to: None,
                location: e.location_id,
                source_id: e.source_id,
                reference: e.reference,
                expense_linked: false,
                produced: false,
                transfer_order: None,
                // A transfer's own units carry the duty, including while they are in transit (IAS 2.11).
                // So do a receipt's, those already sold short as an expense (IAS 2.34).
                receipt: match e.source {
                    "transfer" => b.movements_from.is_none_or(|from| e.date >= from),
                    _ => by_units.contains(&e.source_id),
                }
                .then_some(items::LandedReceipt { id: e.source_id, largest_remainder: true }),
                dims: Default::default(),
                lots: Vec::new(),
            };
            (e.item_id, ev)
        })
        .collect();
    let main = b.main();
    for (id, r) in load_ranges(st, ctx).await? {
        let (Some(cost), Some(date)) = (r.cost.filter(|c| !c.is_zero()), v::parse_date(&r.date)) else { continue };
        let location = r
            .movement_id
            .and_then(|m| b.movements.iter().find(|x| x.id == m))
            .and_then(|m| m.data.location_id)
            .unwrap_or(main);
        let ev = Event {
            date,
            kind: EventKind::Stamps,
            quantity: Decimal::ZERO,
            unit_cost: Some(cost),
            written_to: None,
            location,
            source_id: id,
            reference: r.order_ref.clone().unwrap_or_default(),
            expense_linked: false,
            produced: false,
            transfer_order: None,
            receipt: None,
            dims: Default::default(),
            lots: Vec::new(),
        };
        out.push((r.item_id, ev));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Periods and the period lock
// ---------------------------------------------------------------------------

/// The excise tax period containing `d`: a calendar month, the return and payment due on the 15th day
/// after it ends (docs/EXCISE.md "Return"), moved to the next Business Day.
pub fn period(d: Date, h: &filings::Holidays) -> Period {
    let start = d.replace_day(1).expect("valid date");
    let next = if start.month() == Month::December {
        day(start.year() + 1, Month::January, 1)
    } else {
        day(start.year(), start.month().next(), 1)
    };
    let end = next - Duration::days(1);
    Period { start, end, due: filings::business_day(h, end + Duration::days(15)) }
}

/// Filed excise periods and, as one range, closed books: excise events post to the ledger (`postings`).
pub async fn filed_periods(db: &sqlx::PgPool, company: Uuid) -> AppResult<Vec<(Date, Date)>> {
    let rows = sqlx::query(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'excise' AND status = 'filed'",
    )
    .bind(company)
    .fetch_all(db)
    .await?;
    let mut out: Vec<(Date, Date)> = rows.iter().map(|r| (r.get("period_start"), r.get("period_end"))).collect();
    out.extend(filings::books_closed_until(db, company).await?.map(|d| (Date::MIN, d)));
    Ok(out)
}

/// Issue checks one day. A partial backup can span many periods, so read the
/// catalogue only once for all restored documents that reach a filed period.
#[derive(Default)]
pub(crate) struct FiledGoods {
    periods: Vec<(Date, Date)>,
    items: HashSet<Uuid>,
}

impl FiledGoods {
    pub(crate) async fn load(st: &AppState, ctx: &CompanyCtx, day: Option<Date>) -> AppResult<Self> {
        let mut periods = filed_periods(&st.db, ctx.id).await?;
        if let Some(date) = day {
            periods.retain(|(start, end)| *start <= date && date <= *end);
        }
        if periods.is_empty() {
            return Ok(Self::default());
        }
        let items = items::load_items(st, ctx)
            .await?
            .into_iter()
            .filter(|item| item.data.excise.is_some())
            .map(|item| item.id)
            .collect();
        Ok(Self { periods, items })
    }

    pub(crate) fn contains(&self, date: Date, mut ids: impl Iterator<Item = Uuid>) -> bool {
        self.periods.iter().any(|(start, end)| *start <= date && date <= *end) && ids.any(|id| self.items.contains(&id))
    }
}

/// Refuses a change to excise goods dated in a filed excise period (`409 period_locked`), and, for a registered company,
/// one dated from the start of their minimum price while their content is missing (`422 excise.content`: the tax would
/// miss the minimum; such goods saved before it was required are listed by the `excise_content_missing` check).
pub async fn ensure_open(st: &AppState, ctx: &CompanyCtx, date: Date, item_ids: &[Uuid]) -> AppResult<()> {
    if item_ids.is_empty() {
        return Ok(());
    }
    if FiledGoods::load(st, ctx, Some(date)).await?.contains(date, item_ids.iter().copied()) {
        return Err(AppError::conflict("period_locked", "This date is in a filed excise period or in closed books"));
    }
    if load_profile(st, ctx).await?.active_on(date) {
        for (k, id) in item_ids.iter().enumerate() {
            if item_ids[..k].contains(id) {
                continue;
            }
            // An unknown id is the caller's own field error.
            let Ok(item) = items::load_item(st, ctx, *id).await else { continue };
            if item.data.excise.as_ref().is_some_and(|x| x.content_missing(date)) {
                return Err(AppError::field("excise.content", "required"));
            }
        }
    }
    Ok(())
}

/// The tax of goods already in a filed return cannot change: the filed figures and the ledger of that
/// period would move. A new designated price is a new item, as on EmaraTax, where each registered item code
/// carries its price. The stamp flag is not part of the tax and stays editable. Making an item excise goods
/// (or tracking its stock) is a change too when its earlier movements and sales would land in a filed return.
pub async fn ensure_item_unchanged(
    st: &AppState,
    ctx: &CompanyCtx,
    item: &Item,
    new: &items::ItemData,
) -> AppResult<()> {
    let item_id = item.id;
    let taxed = |x: &Option<ExciseItem>| x.clone().map(|x| ExciseItem { stamps: false, ..x });
    if item.data.excise.is_some()
        && (!new.track_stock || taxed(&item.data.excise) != taxed(&new.excise))
        && filings::excise_stockpile_in_use(st, ctx, item_id).await?
    {
        return Err(AppError::conflict(
            "excise_filed",
            "This item is in an approved stockpiling schedule. Add a new item for the new excise data.",
        ));
    }
    let filed = filed_periods(&st.db, ctx.id).await?;
    if filed.is_empty() {
        return Ok(());
    }
    let Some(mut b) = Books::load(st, ctx, true).await? else { return Ok(()) };
    // The books only hold stock-tracked excise goods.
    let old = b.items.get(&item_id).and_then(|i| taxed(&i.data.excise));
    let mut now = taxed(&new.excise).filter(|_| new.track_stock);
    if let Some(x) = &mut now {
        x.evidence_from = old.as_ref().and_then(|o| o.evidence_from)
    }
    if old == now {
        return Ok(());
    }
    // Completing the content of goods saved before it was required (`content_missing`) is refused only when a filed
    // event's tax would move (a price below the minimum it now applies).
    let completing = old.as_ref().zip(now.as_ref()).is_some_and(|(o, n)| {
        o.content.is_none() && n.content.is_some() && ExciseItem { content: None, ..n.clone() } == *o
    });
    let evidence = old
        .as_ref()
        .zip(now.as_ref())
        .is_some_and(|(o, n)| ExciseItem { lab_report: o.lab_report.clone(), sugar_g: o.sugar_g, ..n.clone() } == *o);
    if completing || evidence {
        let filed_events = |b: &Books| -> Vec<(Date, &'static str, Decimal, Decimal, Decimal)> {
            derive(b)
                .into_iter()
                .filter(|e| e.item_id == item_id && filed.iter().any(|(s, end)| *s <= e.date && e.date <= *end))
                .map(|e| (e.date, e.kind, e.quantity, e.value, e.tax))
                .collect()
        };
        let before = filed_events(&b);
        if let Some(i) = b.items.get_mut(&item_id) {
            i.data = new.clone();
            i.data.excise = now;
        }
        if filed_events(&b) == before {
            return Ok(());
        }
        return Err(AppError::conflict(
            "excise_filed",
            "Its content changes the excise of a filed return or closed books: add a new item for the new excise data",
        ));
    }
    let in_filed = |b: &Books| {
        derive(b).iter().any(|e| e.item_id == item_id && filed.iter().any(|(s, end)| *s <= e.date && e.date <= *end))
    };
    let mut changed = in_filed(&b);
    if !changed && now.is_some() {
        let mut item = match b.items.remove(&item_id) {
            Some(i) => i,
            None => items::load_item(st, ctx, item_id).await?,
        };
        item.data = new.clone();
        b.items.insert(item_id, item);
        changed = in_filed(&b);
    }
    if changed {
        return Err(AppError::conflict(
            "excise_filed",
            "This item is in a filed excise return or closed books: add a new item for the new excise data",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Return (EX200) and declarations
// ---------------------------------------------------------------------------

/// EX203D change in liability per stock unit. Exclusions cover paid, exempt, returned or deferred
/// stock and goods not for domestic resale. Designated zones are already outside the calculation.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Stockpile {
    pub item_id: Uuid,
    pub date: String,
    pub previous_duty: Decimal,
    #[serde(default)]
    pub excluded: Decimal,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub audited: bool,
}

// Excise ER Art. 11(2)-(5): above two months of sales, that test supersedes average stock.
fn excess(stock: Decimal, balances: Decimal, sales: Decimal, audited: bool) -> Decimal {
    if !audited {
        return stock;
    }
    let floor = if stock * Decimal::from(6) > sales { sales / Decimal::from(6) } else { balances / Decimal::from(12) };
    (stock - floor).max(Decimal::ZERO)
}

#[derive(Default)]
struct Schedule {
    lines: Vec<Value>,
    categories: std::collections::BTreeMap<String, (Decimal, Decimal)>,
}

/// The day-by-day changes of the stock of `item` in free circulation, in date order: what each movement outside the
/// designated zones takes or brings, goods on their way between two of the company's warehouses included (Executive
/// Regulation Art. 11: they stay its own). A transfer out of a zone brings them on dispatch, the day they are released for
/// consumption; one into a zone takes them on arrival.
fn free_stock(b: &Books, item: Uuid, history: &[items::Applied]) -> Vec<(Date, EventKind, Decimal)> {
    let mut out: Vec<_> = history
        .iter()
        .filter(|a| a.kind != EventKind::Transfer && b.zone(a.location_id).is_none())
        .map(|a| (a.date, a.kind, a.quantity))
        .collect();
    for t in b.transfers.iter().filter(|t| t.status == "sent" || t.status == "received") {
        let zoned = |l: Uuid| b.zone(l).is_some();
        let (day, sign) = match (zoned(t.doc.input.from_location_id), zoned(t.doc.input.to_location_id)) {
            (true, false) => (&t.doc.sent_date, Decimal::ONE),
            (false, true) => (&t.doc.received_date, Decimal::NEGATIVE_ONE),
            _ => continue,
        };
        let Some(day) = day.as_deref().and_then(v::parse_date) else { continue };
        let units: Decimal = t.doc.input.lines.iter().filter(|l| l.item_id == item).map(|l| l.quantity).sum();
        out.push((day, EventKind::Transfer, sign * units));
    }
    out.sort_by_key(|x| x.0);
    out
}

async fn schedule(st: &AppState, ctx: &CompanyCtx, b: &Books, p: &Period, rows: &[Stockpile]) -> AppResult<Schedule> {
    let mut schedule = Schedule::default();
    if rows.is_empty() {
        return Ok(schedule);
    }
    let mut selected = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if rows.len() > 200 {
        return Err(AppError::field("stockpile", "too_long"));
    }
    for r in rows {
        if !seen.insert((r.item_id, &r.date)) {
            return Err(AppError::field("stockpile", "duplicate"));
        }
        let (i, _) = b.excise(r.item_id).ok_or_else(|| AppError::field("stockpile.item_id", "invalid"))?;
        selected.push(i.clone());
    }
    let vals = items::valuations_at(st, ctx, &selected, Some(p.end)).await?;
    for r in rows {
        let date = v::parse_date(&r.date)
            .filter(|d| *d >= p.start && *d <= p.end)
            .ok_or_else(|| AppError::field("stockpile.date", "invalid_date"))?;
        let (item, x) = b.excise(r.item_id).expect("checked above");
        let duty = unit_tax(x, date, b.half_up(date));
        let mut e = Errors::default();
        e.decimal("stockpile.previous_duty", r.previous_duty, Decimal::ZERO, duty, 4);
        e.text("stockpile.reason", r.reason.trim(), usize::from(!r.excluded.is_zero() || !r.audited), 300);
        let history = free_stock(b, r.item_id, &vals[&r.item_id].history);
        let mut pool = Decimal::ZERO;
        let mut balances = Decimal::ZERO;
        let mut acquired = Decimal::ZERO;
        let mut sold = Decimal::ZERO;
        let cutoff = |n| {
            let m = date.year() * 12 + date.month() as i32 - 1 - n;
            let first = filings::first_of(m);
            first.replace_day(date.day()).unwrap_or_else(|_| filings::last_of(m))
        };
        let mut moves = history.into_iter().filter(|(day, ..)| *day < date).peekable();
        for n in (0..=12).rev() {
            let until = cutoff(n);
            while let Some((_, kind, quantity)) = moves.next_if(|(day, ..)| *day < until) {
                pool += quantity;
                if n < 12 {
                    match kind {
                        EventKind::Receipt | EventKind::Assembly if quantity > Decimal::ZERO => acquired += quantity,
                        EventKind::Sale | EventKind::Return | EventKind::Delivery => sold -= quantity,
                        _ => {}
                    }
                }
            }
            if n < 12 {
                balances += pool.max(Decimal::ZERO)
            }
        }
        e.decimal("stockpile.excluded", r.excluded, Decimal::ZERO, pool, 4);
        e.finish()?;
        let qty = excess(pool - r.excluded, balances, sold.max(Decimal::ZERO), r.audited);
        let net = round2(qty * x.retail_price);
        let due = round2(qty * (duty - r.previous_duty));
        let total = schedule.categories.entry(x.category.clone()).or_default();
        total.0 += net;
        total.1 += due;
        schedule.lines.push(json!({
            "date": r.date, "item_id": item.id, "item_name": item.data.name, "item_code": code(item), "kind": x.category,
            "designated_price": x.retail_price, "on_hand": pool, "acquired": acquired, "sold": sold,
            "average_stock": (balances / Decimal::from(12)).round_dp(4), "previous_duty": r.previous_duty,
            "unit_duty": duty, "excluded": r.excluded, "reason": r.reason, "audited": r.audited, "quantity": qty,
            "value": net, "tax": due,
        }));
    }
    Ok(schedule)
}

/// Return rows the user enters: stockpiling (box 5, value and tax, from the EX203D computation) and
/// deductible tax the app does not derive (box 7: a rate fall, tax paid in error, the 2026 sugar transition).
pub const ADJUSTABLE: [&str; 3] = ["5_value", "5", "7"];
pub const CHECKLIST: [&str; 5] =
    ["movements_complete", "zones_reconciled", "deductions_evidenced", "stockpiling_reviewed", "figures_reconciled"];
/// EX200 rows with a value and a tax column; 6 is the total of 1–5, 8 the net (6 − 7).
const BOXES: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];

fn code(i: &Item) -> String {
    i.data.sku.clone().unwrap_or_else(|| i.data.name.clone())
}

fn line(b: &Books, e: &Ev) -> Value {
    let (i, x) = b.excise(e.item_id).expect("events are of excise goods");
    json!({
        "date": e.date.to_string(), "item_id": e.item_id, "item_code": code(i), "item_name": i.data.name,
        "designated_price": x.retail_price, "quantity": e.quantity, "value": e.value, "tax": e.tax.abs(),
        "tax_paid_per_unit":e.tax_paid_per_unit,"paid_layers":e.paid,
        "kind": e.kind, "box": e.box_id, "zone": b.zone(e.location_id).and_then(|l| l.data.designated_zone.clone()),
        "source": e.source, "source_id": e.source_id, "reference": e.reference,
    })
}

/// The movements of excise goods in and out of the company's designated zones in `[from, to]`, as the
/// warehouse keeper reports them on EX202A (Executive Regulation Art. 15(9)).
fn zone_movements(b: &Books, from: Date, to: Date) -> Vec<Value> {
    let main = b.main();
    let mut out = Vec::new();
    let mut add = |date: Option<Date>,
                   item: Uuid,
                   zone: Uuid,
                   movement: &str,
                   qty: Decimal,
                   other: Option<Uuid>,
                   reference: &str| {
        let (Some(date), Some((i, x)), Some(z)) = (date, b.excise(item), b.zone(zone)) else { return };
        if date < from || date > to || !b.profile.active_on(date) {
            return;
        }
        out.push(json!({
            "date": date.to_string(), "zone": z.data.designated_zone, "location_id": zone, "movement": movement,
            "item_id": item, "item_code": code(i), "item_name": i.data.name, "designated_price": x.retail_price,
            "quantity": qty.abs(), "other_zone": other.and_then(|o| b.zone(o)).and_then(|l| l.data.designated_zone.clone()),
            "reference": reference,
        }));
    };
    for m in &b.movements {
        let loc = m.data.location_id.unwrap_or(main);
        let movement = match (m.data.kind.as_str(), m.data.excise.as_deref()) {
            ("receipt", Some("import")) => "import_to_zone",
            ("receipt", Some("production")) => "production_in_zone",
            ("receipt" | "opening", _) => "receipt",
            ("adjustment", Some(k)) => k,
            _ => "adjustment",
        };
        add(
            v::parse_date(&m.data.date),
            m.item_id,
            loc,
            movement,
            m.data.quantity,
            None,
            m.data.reason.as_deref().unwrap_or(""),
        );
    }
    for t in b.transfers.iter().filter(|t| t.status == "sent" || t.status == "received") {
        let d = &t.doc;
        let (from_l, to_l) = (d.input.from_location_id, d.input.to_location_id);
        let sent = d.sent_date.as_deref().and_then(v::parse_date);
        let received = d.received_date.as_deref().and_then(v::parse_date);
        for l in &d.input.lines {
            match (b.zone(from_l).is_some(), b.zone(to_l).is_some()) {
                (true, true) => {
                    add(sent, l.item_id, from_l, "transfer_to_zone", l.quantity, Some(to_l), &t.number);
                    add(received, l.item_id, to_l, "transfer_from_zone", l.quantity, Some(from_l), &t.number);
                }
                (true, false) => add(sent, l.item_id, from_l, "release", l.quantity, None, &t.number),
                (false, true) => add(received, l.item_id, to_l, "enter_zone", l.quantity, None, &t.number),
                _ => {}
            }
        }
    }
    for s in b.invoices.iter().filter(|s| moves_goods(s)) {
        let loc = s.doc.input.location_id.unwrap_or(main);
        let movement = match (s.kind.as_str(), invoice_kind(b, s)) {
            ("invoice", Some("release")) => "release",
            ("invoice", _) => "export",
            _ => "return",
        };
        for l in &s.doc.input.lines {
            if let Some(id) = l.item_id {
                add(
                    v::parse_date(invoices::stock_day(s)),
                    id,
                    loc,
                    movement,
                    l.quantity,
                    None,
                    s.number.as_deref().unwrap_or(""),
                );
            }
        }
    }
    out.sort_by(|a, b| a["date"].as_str().cmp(&b["date"].as_str()));
    out
}

/// Excise Decree-Law Arts. 15 and 20: only excess deductible tax carries to the next period.
/// Use the same signed balance on an EX200 and on each subsequent disclosure.
pub(crate) fn settlement(due: Decimal, deductible: Decimal) -> (Decimal, Option<Decimal>) {
    let payable = round2(due - deductible);
    (payable, (payable < Decimal::ZERO).then(|| -payable))
}

/// The return for a period: the EX200 boxes, the declarations behind them and the automatic checks.
pub async fn figures(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    adj: &std::collections::BTreeMap<String, Decimal>,
    corrections: &[filings::Correction],
    stockpile: &[Stockpile],
) -> AppResult<(Value, Vec<filings::Check>)> {
    let Some(mut b) = Books::load(st, ctx, true).await? else {
        return Err(AppError::conflict("excise_not_registered", "Set up the excise registration first"));
    };
    // This return's own schedule counts as it stands: its deductions are approved with it.
    let Schedule { lines, categories } = schedule(st, ctx, &b, p, stockpile).await?;
    let mut raised = filings::excise_schedules(st, ctx, Some(p.start)).await?;
    raised.extend(Raised::of(&lines));
    b.raise(raised);
    let events: Vec<Ev> = derive(&b).into_iter().filter(|e| p.start <= e.date && e.date <= p.end).collect();
    let a = |k: &str| adj.get(k).copied().unwrap_or_default();
    let mut rows: HashMap<&str, (Decimal, Decimal)> = BOXES.iter().map(|b| (*b, Default::default())).collect();
    for e in &events {
        let r = rows.get_mut(e.box_id).expect("known box");
        (r.0, r.1) = (r.0 + e.value, r.1 + e.tax.abs());
    }
    let value = categories.values().map(|t| t.0).sum::<Decimal>();
    let tax = categories.values().map(|t| t.1).sum::<Decimal>();
    rows.insert("5", (a("5_value") + value, a("5") + tax));
    // Errors of earlier months corrected here, in the box they belong to (B096; Executive Regulation of the Tax
    // Procedures Law Art. 10(1)(b): up to AED 10,000 of tax for one month either way, else a voluntary disclosure, as
    // `filings::over_limit`). By month: rows saved before `filings::update` asked for its first day.
    let mut by_month: std::collections::BTreeMap<String, Decimal> = std::collections::BTreeMap::new();
    for c in corrections {
        if let Some(r) = rows.get_mut(c.box_id.as_str()) {
            (r.0, r.1) = (r.0 + c.amount, r.1 + c.vat);
            let month = v::parse_date(&c.period).and_then(|d| d.replace_day(1).ok()).map(|d| d.to_string());
            *by_month.entry(month.unwrap_or_else(|| c.period.clone())).or_default() +=
                if c.box_id == "7" { -c.vat } else { c.vat };
        }
    }
    let total = ["1", "2", "3", "4", "5"]
        .iter()
        .fold((Decimal::ZERO, Decimal::ZERO), |t, k| (t.0 + rows[k].0, t.1 + rows[k].1));
    rows.insert("6", total);
    let deductible = rows["7"].1 + a("7");
    rows.insert("7", (rows["7"].0, deductible));
    let (payable, carry) = settlement(total.1, deductible);
    rows.insert("8", (Decimal::ZERO, payable));
    let boxes: Vec<Value> = BOXES
        .iter()
        .map(|k| {
            let (value, t) = rows[k];
            let adjustment = match *k {
                "5" => Some(a("5")),
                "7" => Some(a("7")),
                _ => None,
            };
            json!({ "box": k, "value": round2(value), "tax": round2(t), "adjustment": adjustment.map(round2),
                    "value_adjustment": (*k == "5").then(|| round2(a("5_value"))) })
        })
        .collect();
    let pick = |f: &dyn Fn(&Ev) -> bool| events.iter().filter(|e| f(e)).map(|e| line(&b, e)).collect::<Vec<_>>();

    // Checks: things the app cannot decide that change the figures.
    let mut checks = Vec::new();
    let mut check = |code: &str, severity: &str, refs: Vec<String>| {
        if !refs.is_empty() {
            checks.push(filings::Check {
                code: code.into(),
                severity: severity.into(),
                count: refs.len(),
                refs,
                detail: None,
            });
        }
    };
    check(
        "excise_deduction_evidence_missing",
        "warning",
        events.iter().filter(|e| e.missing).map(|e| e.source_id.to_string()).collect(),
    );
    // shortcut: a schedule's tax is shared over all units on hand, those it left out too; keep them by batch on the
    // schedule once somebody exports excluded goods apart from the others.
    let left_out = |e: &&Ev| {
        e.paid.iter().any(|l| !l.stockpile_tax.is_zero())
            && b.raised.iter().any(|r| r.item_id == e.item_id && r.date <= e.date && !r.excluded.is_zero())
    };
    check(
        "excise_excluded_units_deducted",
        "warning",
        events
            .iter()
            .filter(left_out)
            .map(|e| e.item_id.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect(),
    );
    let mut over = Vec::new();
    for (month, tax) in by_month {
        let before = match v::parse_date(&month) {
            Some(m) => crate::disclosures::corrected_in_returns(st, ctx, "excise", m, p.end, &[]).await?,
            None => Decimal::ZERO,
        };
        if filings::over_limit(tax, before) {
            over.push(month);
        }
    }
    check("excise_correction_needs_voluntary_disclosure", "error", over);
    let in_period = |d: &str| v::parse_date(d).is_some_and(|d| p.start <= d && d <= p.end);
    let has_excise = |s: &Stored| s.doc.input.lines.iter().any(|l| l.item_id.is_some_and(|i| b.excise(i).is_some()));
    check(
        "excise_credit_notes",
        "warning",
        b.invoices
            .iter()
            .filter(|s| s.kind == "credit_note" && moves_goods(s) && in_period(invoices::stock_day(s)) && has_excise(s))
            .map(|s| s.id.to_string())
            .collect(),
    );
    let drafts: Vec<String> = invoices::load_all(st, ctx)
        .await?
        .iter()
        .filter(|s| s.status == "draft" && in_period(invoices::stock_day(s)) && has_excise(s))
        .map(|s| s.id.to_string())
        .collect();
    check("excise_drafts", "warning", drafts);
    // Goods from a supplier abroad received without saying who paid their excise: an import is in box 1 (Excise
    // Decree-Law 7/2017 Arts. 2, 4 and 10).
    let unsaid = |po: &crate::purchasing::Po| {
        let excise =
            |i: usize| po.doc.input.lines.get(i).and_then(|l| l.item_id).is_some_and(|id| b.excise(id).is_some());
        let dated = |d: &str| in_period(d) && v::parse_date(d).is_some_and(|d| b.profile.active_on(d));
        po.doc.receipts.iter().any(|r| dated(&r.date) && r.lines.iter().any(|l| l.excise.is_none() && excise(l.line)))
    };
    let foreign = |po: &crate::purchasing::Po| po.doc.input.supplier.country != "AE" && unsaid(po);
    let received = crate::purchasing::load_where(st, ctx, foreign).await?;
    check("excise_foreign_receipts", "warning", received.iter().map(|po| po.id.to_string()).collect());
    // Goods saved before their content was required: their tax lacks the minimum price (CD 137/2026 Art. 2).
    let mut incomplete: Vec<String> = b
        .items
        .values()
        .filter(|i| {
            i.data
                .excise
                .as_ref()
                .is_some_and(|x| CONTENT_CATEGORIES.contains(&x.category.as_str()) && x.content.is_none())
        })
        .map(|i| i.id.to_string())
        .collect();
    incomplete.sort();
    check("excise_content_missing", "warning", incomplete);
    check(
        "excise_exports_not_deducted",
        "info",
        b.invoices
            .iter()
            .filter(|s| {
                s.kind == "invoice"
                    && s.doc.dispatched_by.is_none()
                    && destination(&b, s).is_some()
                    && in_period(invoices::stock_day(s))
                    && has_excise(s)
                    && !export_deducted(&b, s)
            })
            .map(|s| s.id.to_string())
            .collect(),
    );
    let sources: Vec<Uuid> = b.invoices.iter().filter(|s| in_period(invoices::stock_day(s))).map(|s| s.id).collect();
    check(
        "excise_stamp_overrides",
        "info",
        load_overrides(st, ctx)
            .await?
            .iter()
            .filter(|(_, o)| {
                sources.contains(&o.source_id)
                    || b.transfers
                        .iter()
                        .any(|t| t.id == o.source_id && t.doc.sent_date.as_deref().is_some_and(in_period))
            })
            .map(|(_, o)| o.source_id.to_string())
            .collect(),
    );

    let mut figures = json!({
        "boxes": boxes,
        "payable": payable,
        "carried_forward": carry,
        "excise_trn": b.profile.trn,
        "declarations": {
            "imports": pick(&|e| e.box_id == "1" || e.box_id == "4"),
            "production": pick(&|e| e.box_id == "2"),
            "releases": pick(&|e| e.box_id == "3"),
            "deductible": pick(&|e| e.box_id == "7"),
            "zone_movements": zone_movements(&b, p.start, p.end),
        },
    });
    if !lines.is_empty() {
        figures["stockpile_categories"] = json!(
            categories
                .into_iter()
                .map(|(category, (value, tax))| json!({ "category": category, "value": value, "tax": tax }))
                .collect::<Vec<_>>()
        );
        figures["declarations"]["stockpile"] = json!(lines)
    }
    Ok((figures, checks))
}

/// Deductible tax (box 7) is corrected down when a deduction exceeded the tax paid (Executive Regulation
/// Art. 16: the deduction is the tax paid), but never below zero.
pub async fn check_adjustments(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &Period,
    adj: &std::collections::BTreeMap<String, Decimal>,
    corrections: &[filings::Correction],
    stockpile: &[Stockpile],
) -> AppResult<()> {
    let (fig, _) = figures(st, ctx, p, adj, corrections, stockpile).await?;
    if deductible_negative(&fig) {
        return Err(AppError::field("adjustments.7", "out_of_range"));
    }
    Ok(())
}

/// Box 7 of computed figures is below zero (also checked at approval: the derived deductions under a
/// negative correction can shrink after it was saved).
pub fn deductible_negative(fig: &Value) -> bool {
    deductible_tax(fig) < Decimal::ZERO
}

pub(crate) fn deductible_tax(fig: &Value) -> Decimal {
    let box7 = fig["boxes"].as_array().and_then(|b| b.iter().find(|x| x["box"] == "7")).map(|x| &x["tax"]);
    box7.and_then(Value::as_str).and_then(|t| t.parse::<Decimal>().ok()).unwrap_or_default()
}

/// The return as a table (CSV, XLSX or PDF): the EX200 boxes, then every declaration line.
pub const RETURN_TITLE: &str = "Excise Tax Return (EX200)";

/// The EX200 return and its declarations as a table: `(notes, header, rows)`, exported sealed (`return_file::table`).
pub fn return_table(period: &Period, figures: &Value) -> (Vec<String>, Vec<String>, Vec<Vec<String>>) {
    let t = |v: &Value| match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut rows: Vec<Vec<String>> = figures["boxes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| {
            let k = b["box"].as_str().unwrap_or_default();
            let label = BOX_LABELS.iter().find(|(id, _)| *id == k).map_or("", |(_, l)| *l);
            vec![
                "EX200".into(),
                k.into(),
                label.into(),
                String::new(),
                String::new(),
                String::new(),
                t(&b["value"]),
                t(&b["tax"]),
                String::new(),
                String::new(),
            ]
        })
        .collect();
    for (key, form) in [
        ("imports", "EX201"),
        ("production", "EX202B"),
        ("releases", "EX202A"),
        ("deductible", "EX203"),
        ("stockpile", "EX203D"),
    ] {
        for l in figures["declarations"][key].as_array().into_iter().flatten() {
            rows.push(vec![
                form.into(),
                t(&l["kind"]),
                t(&l["item_name"]),
                t(&l["item_code"]),
                t(&l["designated_price"]),
                t(&l["quantity"]),
                t(&l["value"]),
                t(&l["tax"]),
                t(&l["date"]),
                t(&l["zone"]),
            ]);
        }
    }
    for l in figures["declarations"]["zone_movements"].as_array().into_iter().flatten() {
        rows.push(vec![
            "EX202A".into(),
            t(&l["movement"]),
            t(&l["item_name"]),
            t(&l["item_code"]),
            t(&l["designated_price"]),
            t(&l["quantity"]),
            String::new(),
            String::new(),
            t(&l["date"]),
            t(&l["zone"]),
        ]);
    }
    let header = [
        "Form",
        "Box / movement",
        "Description",
        "Item code",
        "Designated price (AED)",
        "Quantity",
        "Value (AED)",
        "Excise tax (AED)",
        "Date",
        "Designated zone",
    ]
    .map(String::from)
    .to_vec();
    let notes = vec![format!("Tax period {} – {}", period.start, period.end), format!("Due {}", period.due)];
    (notes, header, rows)
}

/// EX200 row labels as EmaraTax shows them.
pub const BOX_LABELS: [(&str, &str); 8] = [
    ("1", "Excise Tax due on the import of excise goods"),
    ("2", "Excise Tax due on the production of excise goods"),
    ("3", "Excise Tax due on the release of excise goods from a designated zone (not requiring customs clearance)"),
    ("4", "Excise Tax due on the release of excise goods from a designated zone (requiring customs clearance)"),
    ("5", "Excise Tax due on the stockpiling of excise goods"),
    ("6", "Total Excise Tax due during the period"),
    ("7", "Deductible Excise Tax"),
    ("8", "Excise Tax payable"),
];

// ---------------------------------------------------------------------------
// Digital tax stamps
// ---------------------------------------------------------------------------

/// Stamps applied to a batch of goods (sealed in `excise_stamps`, kind `range`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct StampRange {
    pub item_id: Uuid,
    /// The batch: the receipt, production or opening stock the stamps went on.
    pub movement_id: Option<Uuid>,
    /// First and last serial: the same prefix and a numeric tail of the same length.
    pub first: String,
    pub last: String,
    /// Stamps in the range (computed from the serials).
    pub quantity: Decimal,
    /// The stamp order on the stamp operator's portal.
    pub order_ref: Option<String>,
    /// When the stamps were applied.
    pub date: String,
    /// AED paid for these stamps: capitalised into the item's stock value (IAS 2.10–11).
    pub cost: Option<Decimal>,
    /// The purchase that paid for them (expense category `tax_stamps`).
    pub expense_id: Option<Uuid>,
    pub notes: Option<String>,
    pub recorded_by: Option<String>,
    pub recorded_at: Option<String>,
}

/// An owner's or admin's permission to issue or send one document without enough stamps recorded.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct StampOverride {
    pub source_id: Uuid,
    pub reason: String,
    pub by: String,
    pub at: String,
}

/// `(prefix, number, width)` of a serial: the prefix is everything before the trailing digits.
fn serial(s: &str) -> Option<(&str, u128, usize)> {
    let tail = s.len() - s.bytes().rev().take_while(u8::is_ascii_digit).count();
    let digits = &s[tail..];
    if digits.is_empty() || digits.len() > 30 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some((&s[..tail], digits.parse().ok()?, digits.len()))
}

/// The serials of a range as `(prefix, first, last)`, when they form one.
fn span(first: &str, last: &str) -> Option<(String, u128, u128)> {
    let (p1, a, w1) = serial(first)?;
    let (p2, b, w2) = serial(last)?;
    (p1 == p2 && w1 == w2 && a <= b).then(|| (p1.to_string(), a, b))
}

/// Does the range hold this serial?
fn holds(r: &StampRange, s: &str) -> bool {
    match (span(&r.first, &r.last), serial(s)) {
        (Some((p, a, b)), Some((q, n, w))) => p == q && w == r.first.len() - p.len() && a <= n && n <= b,
        _ => false,
    }
}

async fn load_stamps(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<(Uuid, Vec<u8>, OffsetDateTime)>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at FROM excise_stamps WHERE company_id = $1 AND kind = $2 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .bind(kind)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().map(|r| (r.get("id"), r.get("data"), r.get("created_at"))).collect())
}

pub async fn load_ranges(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, StampRange)>> {
    load_stamps(st, ctx, "range")
        .await?
        .into_iter()
        .map(|(id, data, _)| Ok((id, open_doc(&ctx.dek, "excise_stamps", id, &data)?)))
        .collect()
}

async fn load_overrides(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, StampOverride)>> {
    load_stamps(st, ctx, "override")
        .await?
        .into_iter()
        .map(|(id, data, _)| Ok((id, open_doc(&ctx.dek, "excise_stamps", id, &data)?)))
        .collect()
}

/// A document that is about to put goods on the UAE market (checked before it is issued or sent).
pub enum Pending<'a> {
    Invoice(&'a Stored),
    Transfer(&'a inventory::TransferDoc),
}

mod stamps;

/// The stamp rule (docs/EXCISE.md "Digital tax stamps"): goods that need stamps are released or sold
/// only while the stamps recorded for the item cover every unit put on the market, unless an owner or
/// admin allowed this document (`stamp_override`). `409 stamps_missing` otherwise. Runs in the transaction
/// that issues or sends the document, which holds the stamp lock until it commits.
pub async fn check_stamps(
    st: &AppState,
    ctx: &CompanyCtx,
    conn: &mut sqlx::PgConnection,
    source_id: Uuid,
    pending: Pending<'_>,
) -> AppResult<()> {
    if !load_profile(st, ctx).await?.registered {
        return Ok(());
    }
    let ids: Vec<Uuid> = match &pending {
        Pending::Invoice(s) => s.doc.input.lines.iter().filter_map(|l| l.item_id).collect(),
        Pending::Transfer(d) => d.input.lines.iter().map(|l| l.item_id).collect(),
    };
    let catalogue = items::load_items(st, ctx).await?;
    let stamped: Vec<&Item> = catalogue
        .iter()
        .filter(|i| ids.contains(&i.id) && i.data.track_stock && i.data.excise.as_ref().is_some_and(|x| x.stamps))
        .collect();
    if stamped.is_empty() {
        return Ok(());
    }
    // Also for an allowed document: the units it puts on the market count against the next one.
    lock_stamps(conn, ctx).await?;
    if load_overrides(st, ctx).await?.iter().any(|(_, o)| o.source_id == source_id) {
        return Ok(());
    }
    let Some(b) = Books::load(st, ctx, true).await? else { return Ok(()) };
    let ranges = load_ranges(st, ctx).await?;
    for i in stamped {
        let short = stamps::shortage(&b, i.id, &ranges, Some((source_id, &pending)));
        // A release covered by its own batch, a return or an export cannot be
        // held up by a shortfall from an earlier document allowed by an admin.
        if short > Decimal::ZERO && short > stamps::shortage(&b, i.id, &ranges, None) {
            return Err(AppError::conflict(
                "stamps_missing",
                format!(
                    "{}: {} more units need digital tax stamps. Record the stamp range applied to them, or ask an owner or admin to allow this document.",
                    i.data.name,
                    short.normalize()
                ),
            ));
        }
    }
    Ok(())
}

/// The company's stamp lock, held until `conn`'s transaction ends: stamps are used up (an invoice issued,
/// a transfer sent) or recorded (a range) one document at a time, each seeing the ones committed before.
async fn lock_stamps(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("excise_stamps:{}", ctx.id))
        .execute(conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/excise/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/excise/stamps", get(list_stamps).post(add_range))
        .route("/api/companies/{cid}/excise/stamps/override", post(add_override))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Profile>> {
    Ok(Json(load_profile(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut p): Input<Profile>,
) -> AppResult<Json<Profile>> {
    ctx.require(Role::Admin)?;
    p.normalize();
    p.validate()?;
    // Registration, its date and the export evidence decide every excise event: once a return is filed
    // they may change only where no filed period's events move.
    let filed = filed_periods(&st.db, ctx.id).await?;
    if !filed.is_empty() {
        let in_filed = |b: &Books| {
            let events: Vec<Ev> =
                derive(b).into_iter().filter(|e| filed.iter().any(|(s, end)| *s <= e.date && e.date <= *end)).collect();
            json!(events)
        };
        // Registering from an earlier date adds events too: the books are read either way.
        let old = load_profile(&st, &ctx).await?;
        if old.registered || p.registered {
            let mut b = Books::load_with(&st, &ctx, true, old).await?;
            let before = in_filed(&b);
            b.profile = p.clone();
            if in_filed(&b) != before {
                return Err(AppError::conflict(
                    "excise_filed",
                    "Excise returns are filed or the books are closed: this change would alter them",
                ));
            }
        }
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO excise_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "excise_settings", ctx.id, &p))
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "excise.settings_updated", json!({ "registered": p.registered })).await?;
    tx.commit().await?;
    Ok(Json(p))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StampQuery {
    /// A serial (finds the range that holds it), an order reference or text in the notes.
    q: Option<String>,
    item_id: Option<Uuid>,
    format: Option<String>,
}

async fn list_stamps(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<StampQuery>) -> AppResult<Response> {
    let catalogue = items::load_items(&st, &ctx).await?;
    let name = |id: Uuid| catalogue.iter().find(|i| i.id == id).map_or(String::new(), |i| i.data.name.clone());
    let needle = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_lowercase);
    let ranges: Vec<(Uuid, StampRange)> = load_ranges(&st, &ctx)
        .await?
        .into_iter()
        .filter(|(_, r)| q.item_id.is_none_or(|i| i == r.item_id))
        .filter(|(_, r)| {
            needle.as_deref().is_none_or(|n| {
                holds(r, &n.to_uppercase())
                    || holds(r, n)
                    || [&r.order_ref, &r.notes]
                        .iter()
                        .any(|t| t.as_deref().is_some_and(|t| t.to_lowercase().contains(n)))
            })
        })
        .collect();
    if let Some(format) = q.format {
        let header = ["Item", "First serial", "Last serial", "Stamps", "Order", "Applied on", "Cost (AED)", "Notes"]
            .map(String::from)
            .to_vec();
        let rows = ranges
            .iter()
            .map(|(_, r)| {
                vec![
                    name(r.item_id),
                    r.first.clone(),
                    r.last.clone(),
                    r.quantity.normalize().to_string(),
                    r.order_ref.clone().unwrap_or_default(),
                    r.date.clone(),
                    r.cost.map(|c| round2(c).to_string()).unwrap_or_default(),
                    r.notes.clone().unwrap_or_default(),
                ]
            })
            .collect();
        ctx.audit(&st.db, "excise.stamps_exported", json!({ "format": format })).await;
        return crate::io::table(&format, "digital-tax-stamps", "Digital tax stamps", Vec::new(), header, rows).await;
    }
    let overrides = if ctx.role >= Role::Admin { load_overrides(&st, &ctx).await? } else { Vec::new() };
    Ok(Json(json!({
        "ranges": ranges.iter().map(|(id, r)| {
            let mut v = json!(r);
            v["id"] = json!(id);
            v["item_name"] = json!(name(r.item_id));
            v
        }).collect::<Vec<_>>(),
        "overrides": overrides.iter().map(|(id, o)| { let mut v = json!(o); v["id"] = json!(id); v }).collect::<Vec<_>>(),
    }))
    .into_response())
}

async fn add_range(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut r): Input<StampRange>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Accountant)?;
    r.first = r.first.trim().to_uppercase();
    r.last = r.last.trim().to_uppercase();
    r.order_ref = r.order_ref.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut e = Errors::default();
    let catalogue = items::load_items(&st, &ctx).await?;
    if !catalogue.iter().any(|i| i.id == r.item_id && i.data.excise.as_ref().is_some_and(|x| x.stamps)) {
        e.add("item_id", "invalid"); // only goods marked as needing stamps
    }
    e.text("first", &r.first, 1, 40);
    e.text("last", &r.last, 1, 40);
    let range = span(&r.first, &r.last);
    match &range {
        None if serial(&r.first).is_none() => e.add("first", "invalid"),
        None => e.add("last", "invalid"),
        Some((_, a, b)) if b - a >= 10_000_000 => e.add("last", "out_of_range"),
        _ => {}
    }
    match v::parse_date(&r.date) {
        None => e.add("date", if r.date.is_empty() { "required" } else { "invalid_date" }),
        Some(d) if d > filings::today() => e.add("date", "out_of_range"),
        _ => {}
    }
    e.opt_text("order_ref", &r.order_ref, 50);
    e.opt_text("notes", &r.notes, 500);
    if let Some(c) = r.cost {
        e.decimal("cost", c, Decimal::ZERO, Decimal::from(1_000_000_000), 2);
    }
    e.finish()?;
    // The cost is capitalised into stock on this date (`cost_events`) and is in every later cost of sales.
    if r.cost.is_some_and(|c| !c.is_zero())
        && let Some(d) = v::parse_date(&r.date)
    {
        items::ensure_after_locked(&st, &ctx, d).await?;
    }
    let (prefix, a, b) = range.expect("checked");
    r.quantity = Decimal::from_i128_with_scale((b - a + 1) as i128, 0);
    let mut tx = ctx.begin(&st.db).await?;
    lock_stamps(&mut tx, &ctx).await?;
    let existing = load_ranges(&st, &ctx).await?;
    // Every stamp code is unique: two ranges never share a serial.
    let overlaps = existing.iter().any(|(_, x)| {
        span(&x.first, &x.last)
            .is_some_and(|(p, xa, xb)| p == prefix && x.first.len() == r.first.len() && xa <= b && a <= xb)
    });
    if overlaps {
        return Err(AppError::field("first", "overlaps"));
    }
    if let Some(m) = r.movement_id {
        // The batch: a receipt or opening stock of this item, holding at least as many units as stamps.
        let batch = items::load_movements(&st, &ctx)
            .await?
            .into_iter()
            .find(|x| x.id == m && x.item_id == r.item_id && (x.data.kind == "receipt" || x.data.kind == "opening"))
            .ok_or_else(|| AppError::field("movement_id", "invalid"))?;
        let on_batch: Decimal =
            existing.iter().filter(|(_, x)| x.movement_id == Some(m)).map(|(_, x)| x.quantity).sum::<Decimal>()
                + r.quantity;
        if on_batch > batch.data.quantity {
            return Err(AppError::field("last", "exceeds_batch"));
        }
    }
    if let Some(eid) = r.expense_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM expenses WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL)",
        )
        .bind(eid)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
        if !exists {
            return Err(AppError::field("expense_id", "invalid"));
        }
    }
    r.recorded_by = Some(ctx.auth.name.clone());
    r.recorded_at = Some(rfc3339(OffsetDateTime::now_utc()));
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO excise_stamps (id, company_id, kind, data) VALUES ($1, $2, 'range', $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "excise_stamps", id, &r))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "excise.stamps_recorded", json!({ "range_id": id, "item_id": r.item_id })).await?;
    tx.commit().await?;
    let mut out = json!(r);
    out["id"] = json!(id);
    Ok((StatusCode::CREATED, Json(out)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OverrideIn {
    source_id: Uuid,
    reason: String,
}

/// Lets one draft invoice or credit note, or one transfer not sent yet, go out without enough stamps
/// recorded. The reason is sealed with the company data; the audit log names only the ids.
async fn add_override(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<OverrideIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    e.text("reason", &req.reason, 5, 500);
    e.finish()?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM invoices WHERE id = $1 AND company_id = $2 AND status = 'draft' AND deleted_at IS NULL) \
         OR EXISTS (SELECT 1 FROM stock_transfers WHERE id = $1 AND company_id = $2 AND status = 'draft')",
    )
    .bind(req.source_id)
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    if !pending {
        return Err(AppError::field("source_id", "invalid"));
    }
    let o = StampOverride {
        source_id: req.source_id,
        reason: req.reason,
        by: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO excise_stamps (id, company_id, kind, data) VALUES ($1, $2, 'override', $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "excise_stamps", id, &o))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "excise.stamp_override", json!({ "override_id": id, "source_id": o.source_id })).await?;
    tx.commit().await?;
    let mut out = json!(o);
    out["id"] = json!(id);
    Ok((StatusCode::CREATED, Json(out)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn good(category: &str, retail: &str) -> ExciseItem {
        ExciseItem { category: category.into(), retail_price: d(retail), ..Default::default() }
    }

    #[test]
    fn ad_valorem_tax_is_half_the_designated_price_at_100_percent() {
        // CD 197/2025 Art. 11(2): at 100% the tax is half the designated retail sales price.
        let energy = good("energy", "10");
        assert_eq!(unit_tax(&energy, date!(2026 - 10 - 01), true), d("5"));
        assert_eq!(tax(&energy, date!(2026 - 10 - 01), d("100"), true), (d("1000.00"), d("500.00")));
        // A higher FTA standard price wins (Art. 11(1)(a)).
        let listed = ExciseItem { standard_price: Some(d("6")), ..energy.clone() };
        assert_eq!(unit_tax(&listed, date!(2026 - 10 - 01), true), d("6"));
        // Before 2026, sweetened and carbonated drinks were 50% (CD 52/2019): 3 × 0.5 / 1.5 = 1.
        let cola = ExciseItem { volume_l: Some(d("0.33")), sugar_g: Some(d("10.6")), ..good("carbonated", "3") };
        assert_eq!(rate(&cola, date!(2025 - 12 - 31)), Rate::Percent(d("50")));
        assert_eq!(unit_tax(&cola, date!(2025 - 12 - 31), true), d("1"));
    }

    #[test]
    fn stockpile_sales_override_and_audit() {
        assert_eq!(excess(d("20"), d("180"), d("120"), true), d("5"));
        assert_eq!(excess(d("20.01"), d("180"), d("120"), true), d("0.01"));
        assert_eq!(excess(d("15"), d("180"), d("120"), true), d("0"));
        assert_eq!(excess(d("15"), d("180"), d("120"), false), d("15"));
    }
    #[test]
    fn sweetened_drinks_pay_per_litre_by_sugar_band_from_2026() {
        let report = LabReport {
            file_id: Uuid::nil(),
            version_id: Uuid::nil(),
            accredited: true,
            accepted_on: "2026-01-01".into(),
        };
        let drink = |sugar: &str| ExciseItem {
            volume_l: Some(d("0.33")),
            sugar_g: Some(d(sugar)),
            lab_report: Some(report.clone()),
            ..good("sweetened", "3")
        };
        let day = date!(2026 - 01 - 01);
        let mut low = drink("4");
        low.lab_report = None;
        assert_eq!(rate(&low, day), Rate::PerLitre(d("1.09")));
        low.lab_report = Some(LabReport { accepted_on: "2026-01-02".into(), ..report.clone() });
        assert_eq!(rate(&low, day), Rate::PerLitre(d("1.09")));
        assert_eq!(rate(&low, day.next_day().unwrap()), Rate::PerLitre(Decimal::ZERO));
        // Days before the rule (filed or closed when it came: `excise_evidence_from`) keep the recorded band.
        low.lab_report = None;
        low.evidence_from = Some(date!(2026 - 02 - 01));
        assert_eq!(rate(&low, date!(2026 - 01 - 31)), Rate::PerLitre(Decimal::ZERO));
        assert_eq!(rate(&low, date!(2026 - 02 - 01)), Rate::PerLitre(d("1.09")));
        assert_eq!(rate(&drink("8"), day), Rate::PerLitre(d("1.09")), "8 g or more");
        assert_eq!(rate(&drink("7.99"), day), Rate::PerLitre(d("0.79")), "5 g to under 8 g");
        assert_eq!(rate(&drink("5"), day), Rate::PerLitre(d("0.79")));
        assert_eq!(
            rate(&drink("4.99"), day),
            Rate::PerLitre(Decimal::ZERO),
            "under 5 g, or artificial sweeteners only"
        );
        // Four decimals per unit, then fils on the total (Art. 10(4)): 0.33 × 1.09 = 0.3597.
        assert_eq!(unit_tax(&drink("9"), day, true), d("0.3597"));
        assert_eq!(tax(&drink("9"), day, d("24"), true).1, d("8.63"));
        assert_eq!(tax(&drink("6"), day, d("1000"), true).1, d("260.70"));
        // A midpoint rounds half away from zero, as VAT does: 0.355 × 0.79 = 0.28045 → 0.2805. Movements of the
        // returns approved before that change keep midpoint-to-even (0.2804), so their figures do not move.
        let can = ExciseItem { volume_l: Some(d("0.355")), ..drink("6") };
        assert_eq!((unit_tax(&can, day, true), unit_tax(&can, day, false)), (d("0.2805"), d("0.2804")));
        // No accepted lab report (no sugar entered): the highest band (CD 197/2025, Art. 13(4)).
        let unreported = ExciseItem { volume_l: Some(d("0.33")), ..good("carbonated", "3") };
        assert_eq!(rate(&unreported, day), Rate::PerLitre(d("1.09")));
        // Carbonated drinks are taxed as sweetened drinks only, by their sugar.
        let cola = ExciseItem {
            volume_l: Some(d("1")),
            sugar_g: Some(d("6")),
            lab_report: Some(report),
            ..good("carbonated", "3")
        };
        assert_eq!(rate(&cola, day), Rate::PerLitre(d("0.79")));
    }

    #[test]
    fn minimum_excise_price_for_tobacco_since_2019_and_e_liquids_since_september_2026() {
        // CD 55/2019 (from 1 December 2019): 20 cigarettes at AED 0.4 → at least AED 8 excise price.
        let cheap = ExciseItem { content: Some(d("20")), ..good("cigarettes", "10") };
        assert_eq!(unit_tax(&cheap, date!(2019 - 11 - 30), true), d("5"), "before: half of 10");
        assert_eq!(unit_tax(&cheap, date!(2019 - 12 - 01), true), d("8"));
        assert_eq!(unit_tax(&cheap, date!(2026 - 08 - 31), true), d("8"));
        let shisha = ExciseItem { content: Some(d("250")), ..good("tobacco", "30") };
        assert_eq!(unit_tax(&shisha, date!(2020 - 06 - 01), true), d("25"), "250 g × 0.1");
        // CD 137/2026 (from 1 September 2026) adds e-liquids at AED 1 per ml.
        let liquid = ExciseItem { content: Some(d("10")), ..good("e_liquid", "12") };
        assert_eq!(unit_tax(&liquid, date!(2026 - 08 - 31), true), d("6"), "no minimum yet");
        assert_eq!(unit_tax(&liquid, date!(2026 - 09 - 01), true), d("10"), "10 ml × 1");
        assert_eq!(unit_tax(&good("e_device", "100"), date!(2026 - 09 - 01), true), d("50"), "no minimum for devices");
        // 10 ml at a designated price of AED 6: the AED 10 minimum from 1 September 2026, half of 6 the day before.
        let low = ExciseItem { content: Some(d("10")), ..good("e_liquid", "6") };
        assert_eq!(
            (unit_tax(&low, date!(2026 - 08 - 31), true), unit_tax(&low, date!(2026 - 09 - 01), true)),
            (d("3"), d("10"))
        );
        // Saved without its content, an e-liquid misses that minimum from 1 September 2026; a device never has one.
        let blank = good("e_liquid", "6");
        assert!(!blank.content_missing(date!(2026 - 08 - 31)) && blank.content_missing(date!(2026 - 09 - 01)));
        assert!(good("cigarettes", "10").content_missing(date!(2019 - 12 - 01)));
        assert!(!good("e_device", "100").content_missing(date!(2026 - 09 - 01)));
    }

    #[test]
    fn items_need_what_their_rate_needs() {
        let mut e = Errors::default();
        good("sweetened", "3").check(&mut e);
        good("carbonated", "3").check(&mut e);
        let fields: Vec<&str> = e.0.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(fields, ["excise.volume_l", "excise.volume_l"], "litres for both; sugar is optional");
        // Cigarettes, tobacco and e-liquids need their content for the minimum price; devices do not.
        let mut e = Errors::default();
        for c in ["cigarettes", "tobacco", "e_liquid", "e_device"] {
            good(c, "10").check(&mut e);
        }
        assert_eq!(e.0.iter().filter(|(f, _)| f == "excise.content").count(), 3, "{:?}", e.0);
        let mut e = Errors::default();
        good("wine", "0").check(&mut e);
        assert_eq!(e.0.len(), 2, "unknown category and no designated price: {:?}", e.0);
    }

    #[test]
    fn monthly_periods_due_on_the_15th() {
        let none = filings::Holidays::default();
        let p = period(date!(2026 - 02 - 10), &none);
        assert_eq!((p.start, p.end), (date!(2026 - 02 - 01), date!(2026 - 02 - 28)));
        assert_eq!(p.due, date!(2026 - 03 - 16), "15 March 2026 is a Sunday");
        let holiday = filings::Holidays::of([date!(2026 - 03 - 16)]);
        assert_eq!(period(date!(2026 - 02 - 10), &holiday).due, date!(2026 - 03 - 17), "and the Monday a holiday");
        let dec = period(date!(2026 - 12 - 31), &none);
        assert_eq!(
            (dec.start, dec.end, dec.due),
            (date!(2026 - 12 - 01), date!(2026 - 12 - 31), date!(2027 - 01 - 15))
        );
    }

    #[test]
    fn movement_events_fit_the_movement() {
        assert!(movement_event_ok("receipt", d("10"), "import"));
        assert!(!movement_event_ok("receipt", d("10"), "lost"));
        assert!(movement_event_ok("adjustment", d("-1"), "lost"));
        assert!(!movement_event_ok("adjustment", d("1"), "input"), "only units going out");
        assert!(!movement_event_ok("opening", d("1"), "import"));
    }

    #[test]
    fn named_batches_split_declared_duty_to_the_last_fils() {
        let file = Uuid::now_v7();
        let event = |day, kind: &'static str, lot: Option<&str>, q: &str, tax: &str| {
            let quantity = d(q);
            Ev {
                date: Date::from_calendar_date(2026, time::Month::January, day).unwrap(),
                item_id: Uuid::nil(),
                kind,
                box_id: if kind == "purchase" { "" } else { "7" },
                quantity,
                value: Decimal::ZERO,
                tax: d(tax),
                location_id: Uuid::nil(),
                source: "stock",
                source_id: Uuid::now_v7(),
                reference: String::new(),
                capitalise: false,
                missing: false,
                leg: None,
                paid: vec![],
                file: Some(file),
                version_id: Some(Uuid::now_v7()),
                tax_paid_per_unit: None,
                lots: lot
                    .map(|l| items::LotLine { lot: Some(l.into()), quantity, ..Default::default() })
                    .into_iter()
                    .collect(),
            }
        };
        let mut events = vec![event(1, "purchase", Some("A"), "1", "3"), event(2, "purchase", Some("B"), "3", "1")];
        for day in 3..=6 {
            events.push(event(day, "export", Some("B"), "1", "-2"));
        }
        events.push(event(7, "export", None, "1", "-2"));
        let mut legacy = events.clone();
        let cut = events[3].date;
        allocate(&mut legacy, Some(cut), None, &[], (&[], None));
        assert_eq!((legacy[0].tax, legacy[1].tax), (d("-2"), d("-0.34")));
        allocate(&mut events, None, None, &[], (&[], None));
        assert_eq!(events.iter().map(|e| e.tax).collect::<Vec<_>>(), ["-0.33", "-0.34", "-0.33", "0", "-3"].map(d));
        assert_eq!(events[0].paid[0].file, Some(file));
        assert!(events[3].missing);

        // Before warehouse tracking the first export from B used A's receipt.
        // Preserve that filed figure, but don't claim A's duty a second time.
        let b = Uuid::now_v7();
        let mut history = vec![
            event(1, "purchase", None, "1", "5"),
            Ev { location_id: b, ..event(2, "purchase", None, "1", "2") },
            Ev { location_id: b, ..event(3, "export", None, "1", "-2") },
            event(4, "export", None, "1", "-5"),
        ];
        let day = history[3].date;
        allocate(&mut history, None, Some(day), &[], (&[], None));
        assert_eq!((history[0].tax, history[1].tax), (d("-5"), Decimal::ZERO));
        assert!(history[1].missing);
        assert_eq!(history[0].paid[0].receipt, history[1].paid[0].receipt);

        // A schedule of 21 on the 3 units on hand as the 3rd begins: 7 each. What left before does not bear it, and a
        // deduction of a day before the rule keeps the duty paid on receipt alone.
        let bought = event(1, "purchase", None, "4", "8");
        let raised = Raised {
            date: event(3, "export", None, "1", "0").date,
            item_id: bought.item_id,
            units: d("3"),
            tax: d("21"),
            excluded: Decimal::ZERO,
        };
        let events = || {
            vec![
                bought.clone(),
                event(2, "export", None, "1", "0"),
                event(3, "export", None, "1", "0"),
                event(4, "export", None, "2", "0"),
            ]
        };
        for (from, taxes) in [(None, ["-2", "-9", "-18"]), (Some(4), ["-2", "-2", "-18"])] {
            let from = from.map(|day| event(day, "export", None, "1", "0").date);
            let mut events = events();
            allocate(&mut events, None, None, &[], (std::slice::from_ref(&raised), from));
            assert_eq!(events.iter().map(|e| e.tax).collect::<Vec<_>>(), taxes.map(d));
        }
    }

    #[test]
    fn stamp_serials_form_ranges() {
        assert_eq!(span("AE000100", "AE000199"), Some(("AE".into(), 100, 199)));
        assert_eq!(span("AE000199", "AE000100"), None, "backwards");
        assert_eq!(span("AE0100", "AB0199"), None, "different prefix");
        assert_eq!(span("AE0100", "AE01999"), None, "different width");
        assert_eq!(serial("AE-"), None);
        let r = StampRange { first: "AE000100".into(), last: "AE000199".into(), ..Default::default() };
        assert!(holds(&r, "AE000150") && holds(&r, "AE000199"));
        assert!(!holds(&r, "AE000200") && !holds(&r, "AE00150") && !holds(&r, "XX000150"));
    }
}
