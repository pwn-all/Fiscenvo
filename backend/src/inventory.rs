//! Inventory across locations: warehouses and shops, transfers between them, stock counts with
//! approval, reorder points with purchase-order suggestions, and the stock valuation report.
//!
//! Stock keeps one weighted moving average per item for the whole company (`items::value`): locations
//! split the quantity, not the cost. Transfers therefore have no ledger effect, units sent but not yet
//! received are "in transit", and the 1200 Inventory balance stays equal to the valuation. Everything
//! recorded before locations existed belongs to the company's main location (created on first use).
use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::items::{self, Event, EventKind, Item, Valuation};
use crate::purchasing::{self, PoInput, PoLine, Supplier};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, invoices, rfc3339};

const MAX: i64 = 1_000_000_000;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "stock_locations.data",
        aad: "stock_locations",
        select: "SELECT id, data FROM stock_locations WHERE company_id = $1",
        update: "UPDATE stock_locations SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "stock_transfers.data",
        aad: "stock_transfers",
        select: "SELECT id, data FROM stock_transfers WHERE company_id = $1",
        update: "UPDATE stock_transfers SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "stock_counts.data",
        aad: "stock_counts",
        select: "SELECT id, data FROM stock_counts WHERE company_id = $1",
        update: "UPDATE stock_counts SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "inventory_settings.data",
        aad: "inventory_settings",
        select: "SELECT company_id AS id, data FROM inventory_settings WHERE company_id = $1",
        update: "UPDATE inventory_settings SET data = $2 WHERE company_id = $1",
    },
];

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

// ---------------------------------------------------------------------------
// Locations and defaults
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct LocationData {
    /// Empty for the main location until it is renamed (the app shows "Main location").
    pub name: String,
    /// Tracking dimension values (B115) of what is sold from here (the till's sales, invoices naming it) and of its
    /// stock adjustments, when their lines name none: a branch, say.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    pub code: Option<String>,
    pub address: Option<String>,
    pub archived: bool,
    /// The FTA identifier of the designated zone this location is (excise goods held here are duty
    /// suspended, docs/EXCISE.md); `None` for an ordinary, duty-paid location.
    pub designated_zone: Option<String>,
    /// Releases from this designated zone go through customs (a fenced free zone): EX200 box 4, not 3.
    pub zone_customs: bool,
    /// Bins (shelves, racks) inside the location that stock can be put away to and picked from; optional.
    pub bins: Vec<String>,
    /// The emirate of this establishment (Executive Regulation Art. 72(2)): sales made from it go in its VAT 201
    /// box 1a-1g. `None`: the company's emirate.
    pub emirate: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Location {
    pub id: Uuid,
    pub main: bool,
    #[serde(flatten)]
    pub data: LocationData,
    pub updated_at: String,
}

impl Location {
    pub fn label(&self) -> String {
        if self.data.name.is_empty() { "Main location".into() } else { self.data.name.clone() }
    }
}

async fn select_locations(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Location>> {
    let rows = sqlx::query(
        "SELECT id, main, data, updated_at FROM stock_locations WHERE company_id = $1 ORDER BY main DESC, created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Location {
                id,
                main: r.get("main"),
                data: open_doc(&ctx.dek, "stock_locations", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                updated_at: rfc3339(r.get("updated_at")),
            })
        })
        .collect()
}

/// Every location, the main one first; creates the main location on first use.
pub async fn load_locations(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Location>> {
    let list = select_locations(st, ctx).await?;
    if list.iter().any(|l| l.main) {
        return Ok(list);
    }
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    // A concurrent request may create it first: the unique index keeps one.
    sqlx::query(
        "INSERT INTO stock_locations (id, company_id, main, data) VALUES ($1, $2, true, $3) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "stock_locations", id, &LocationData::default()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    select_locations(st, ctx).await
}

pub fn main_location(list: &[Location]) -> Uuid {
    list.iter().find(|l| l.main).map(|l| l.id).expect("load_locations creates the main location")
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Settings {
    /// Where sales and receipts go when nothing else is chosen (default: the main location).
    pub default_location_id: Option<Uuid>,
    /// Member (user id) → their own default, e.g. the shop a salesperson works in.
    pub member_locations: BTreeMap<Uuid, Uuid>,
    /// From this date each location keeps its own average cost (`items::value_with`); before it, one average
    /// for the company. Set through `/stock/options`.
    pub location_costing_from: Option<String>,
    /// How stock values and existing write-downs were shared when the company switched to location costing.
    pub largest_remainder: bool,
    /// Batches expiring within this many days are flagged (default 30).
    pub expiry_warning_days: Option<i64>,
}

impl Settings {
    pub fn warning_days(&self) -> i64 {
        self.expiry_warning_days.unwrap_or(30)
    }
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM inventory_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map_or_else(|| Ok(Settings::default()), |d| open_doc(&ctx.dek, "inventory_settings", ctx.id, &d))
}

/// The location a document uses: `explicit` when given (it must be active), else the member's default,
/// else the company's, else the main location. Archived defaults are skipped.
pub fn resolve(list: &[Location], s: &Settings, user: Uuid, explicit: Option<Uuid>) -> AppResult<Uuid> {
    let active = |id: &Uuid| list.iter().any(|l| l.id == *id && !l.data.archived);
    if let Some(id) = explicit {
        return if active(&id) { Ok(id) } else { Err(AppError::field("location_id", "invalid")) };
    }
    Ok([s.member_locations.get(&user).copied(), s.default_location_id]
        .into_iter()
        .flatten()
        .find(active)
        .unwrap_or_else(|| main_location(list)))
}

/// Where a sale, return or receipt by this member happens. The entry point for other modules: a POS
/// register passes its own location as `explicit`; invoices, purchase orders and receipts pass the one
/// chosen on the document (or `None`).
pub async fn location_for(st: &AppState, ctx: &CompanyCtx, explicit: Option<Uuid>) -> AppResult<Uuid> {
    let list = load_locations(st, ctx).await?;
    let s = if explicit.is_some() { Settings::default() } else { settings(st, ctx).await? };
    resolve(&list, &s, ctx.auth.user_id, explicit)
}

/// A location by id, or by exact (case-insensitive) name or code (agent tools).
pub async fn find_location(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Uuid> {
    let list = load_locations(st, ctx).await?;
    let k = key.trim().to_lowercase();
    list.iter()
        .find(|l| {
            l.id.to_string() == k
                || l.label().to_lowercase() == k
                || l.data.code.as_deref().is_some_and(|c| c.to_lowercase() == k)
        })
        .map(|l| l.id)
        .ok_or_else(|| AppError::field("location", "invalid"))
}

impl LocationData {
    fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        self.code = self.code.take().map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        self.address = self.address.take().map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
        self.designated_zone = self.designated_zone.take().map(|z| z.trim().to_string()).filter(|z| !z.is_empty());
        self.zone_customs &= self.designated_zone.is_some();
        self.emirate = self.emirate.take().map(|e| e.trim().to_ascii_uppercase()).filter(|e| !e.is_empty());
        let mut bins: Vec<String> = Vec::new();
        for b in self.bins.drain(..).map(|b| b.trim().to_string()).filter(|b| !b.is_empty()) {
            if !bins.contains(&b) {
                bins.push(b);
            }
        }
        self.bins = bins;
    }

    fn validate(&self, main: bool) -> AppResult<()> {
        let mut e = Errors::default();
        e.text("name", &self.name, if main { 0 } else { 1 }, 100);
        e.opt_text("code", &self.code, 20);
        e.opt_text("address", &self.address, 500);
        e.opt_text("designated_zone", &self.designated_zone, 20); // FAF WarehouseID is String[20]
        if self.emirate.as_deref().is_some_and(|em| !v::EMIRATES.contains(&em)) {
            e.add("emirate", "invalid");
        }
        if main && self.archived {
            e.add("archived", "invalid"); // everything without a location belongs to it
        }
        if self.bins.len() > 500 {
            e.add("bins", "too_many");
        }
        for (i, b) in self.bins.iter().enumerate() {
            if b.chars().count() > 20 || b.chars().any(char::is_control) {
                e.add(format!("bins.{i}"), "invalid");
            }
        }
        e.finish()
    }
}

async fn list_locations(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let list = load_locations(&st, &ctx).await?;
    let s = settings(&st, &ctx).await?;
    Ok(Json(json!({
        "locations": list,
        // The member's own default: what new documents start with.
        "default_location_id": resolve(&list, &s, ctx.auth.user_id, None)?,
    })))
}

async fn create_location(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut d): Input<LocationData>,
) -> AppResult<(StatusCode, Json<Location>)> {
    ctx.require(Role::Admin)?;
    d.normalize();
    d.validate(false)?;
    crate::dimensions::check_default(&st, &ctx, &d.dims, None, "dims").await?;
    load_locations(&st, &ctx).await?; // the main location comes first
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let at = sqlx::query_scalar(
        "INSERT INTO stock_locations (id, company_id, data) VALUES ($1, $2, $3) RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "stock_locations", id, &d))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "stock.location_created", json!({ "location_id": id })).await;
    Ok((StatusCode::CREATED, Json(Location { id, main: false, data: d, updated_at: rfc3339(at) })))
}

async fn update_location(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut d, seen): Edit<LocationData>,
) -> AppResult<Json<Location>> {
    ctx.require(Role::Admin)?;
    let list = load_locations(&st, &ctx).await?;
    let old = list.iter().find(|l| l.id == id).ok_or_else(AppError::not_found)?;
    let main = old.main;
    d.normalize();
    d.validate(main)?;
    crate::dimensions::check_default(&st, &ctx, &d.dims, Some(&old.data.dims), "dims").await?;
    // Duty status (and whether a zone clears customs: EX200 box 3 or 4) is read from the flags for the whole
    // history: they cannot flip once excise returns are filed.
    if (old.data.designated_zone.is_some(), old.data.zone_customs) != (d.designated_zone.is_some(), d.zone_customs)
        && !crate::excise::filed_periods(&st.db, ctx.id).await?.is_empty()
    {
        return Err(AppError::conflict(
            "excise_filed",
            "Excise returns are filed or the books are closed: add a new location for the designated zone instead of \
             converting this one",
        ));
    }
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "stock_locations", ctx.id, id, seen).await?;
    let at = sqlx::query_scalar(
        "UPDATE stock_locations SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2 RETURNING updated_at",
    )
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "stock_locations", id, &d))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "stock.location_updated",
        json!({ "location_id": id, "archived": d.archived, "designated_zone": d.designated_zone.is_some() }),
    )
    .await;
    Ok(Json(Location { id, main, data: d, updated_at: rfc3339(at) }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    Ok(Json(settings(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(s): Input<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    let list = load_locations(&st, &ctx).await?;
    let members: Vec<Uuid> = sqlx::query_scalar("SELECT user_id FROM memberships WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let active = |id: &Uuid| list.iter().any(|l| l.id == *id && !l.data.archived);
    let held = settings(&st, &ctx).await?;
    let mut e = Errors::default();
    if v::new_refs(s.default_location_id, held.default_location_id).iter().any(|id| !active(id)) {
        e.add("default_location_id", "invalid");
    }
    // One set before stays, also once its member has left or its location is archived (`resolve` passes over it).
    for (user, loc) in s.member_locations.iter().filter(|(user, loc)| held.member_locations.get(user) != Some(loc)) {
        if !members.contains(user) || !active(loc) {
            e.add(format!("member_locations.{user}"), "invalid");
        }
    }
    e.finish()?;
    let mut s = s;
    let mut tx = ctx.begin(&st.db).await?;
    // The options keep their own endpoint (`put_options`): read them under the row lock and keep them.
    let old = locked_settings(&mut tx, &ctx).await?;
    (s.location_costing_from, s.expiry_warning_days) = (old.location_costing_from, old.expiry_warning_days);
    s.largest_remainder = old.largest_remainder;
    store_settings(&mut tx, &ctx, &s).await?;
    ctx.audit_tx(&mut tx, "stock.settings_updated", json!({ "members": s.member_locations.len() })).await?;
    tx.commit().await?;
    Ok(Json(s))
}

/// The settings as stored, locked until the transaction ends (two saves never overwrite each other's part).
async fn locked_settings(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Settings> {
    let data: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT data FROM inventory_settings WHERE company_id = $1 FOR UPDATE")
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
    data.map_or_else(|| Ok(Settings::default()), |d| open_doc(&ctx.dek, "inventory_settings", ctx.id, &d))
}

async fn store_settings(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &Settings) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO inventory_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "inventory_settings", ctx.id, s))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct OptionsIn {
    location_costing_from: Option<String>,
    expiry_warning_days: Option<i64>,
}

async fn get_options(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let s = settings(&st, &ctx).await?;
    Ok(Json(json!({ "location_costing_from": s.location_costing_from, "expiry_warning_days": s.warning_days() })))
}

/// Per-location costing changes every cost of sales from its date on, so the date (old and new) must be
/// after every closed period (`409 period_locked`).
async fn put_options(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<OptionsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    let from = req.location_costing_from.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
    let date = from.as_deref().map(v::parse_date);
    if date == Some(None) {
        e.add("location_costing_from", "invalid_date");
    }
    let from = date.flatten().map(|d| d.to_string());
    let days = req.expiry_warning_days.unwrap_or(30);
    if !(0..=3650).contains(&days) {
        e.add("expiry_warning_days", "out_of_range");
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = locked_settings(&mut tx, &ctx).await?;
    if s.location_costing_from != from {
        let dates = [s.location_costing_from.as_deref().and_then(v::parse_date), date.flatten()];
        if let Some(earliest) = dates.into_iter().flatten().min() {
            items::ensure_after_locked(&st, &ctx, earliest).await?;
        }
    }
    let changed = s.location_costing_from != from;
    if changed {
        s.largest_remainder = true;
    }
    (s.location_costing_from, s.expiry_warning_days) = (from, Some(days));
    store_settings(&mut tx, &ctx, &s).await?;
    ctx.audit_tx(
        &mut tx,
        "stock.options_updated",
        json!({ "location_costing": s.location_costing_from.is_some(), "costing_changed": changed }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "location_costing_from": s.location_costing_from, "expiry_warning_days": s.warning_days() })))
}

// ---------------------------------------------------------------------------
// Numbered documents (transfers and counts share the table shape)
// ---------------------------------------------------------------------------

pub struct Stored<T> {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub doc: T,
    pub created_at: OffsetDateTime,
    /// The version it was loaded at: `save` writes only over that one.
    pub updated_at: OffsetDateTime,
}

impl<T: Serialize> Stored<T> {
    pub(crate) fn to_json(&self) -> Value {
        let mut out = serde_json::to_value(&self.doc).expect("document serialises");
        out["id"] = json!(self.id);
        out["number"] = json!(self.number);
        out["status"] = json!(self.status);
        out["created_at"] = json!(rfc3339(self.created_at));
        out["updated_at"] = json!(rfc3339(self.updated_at));
        out
    }
}

const COLUMNS: &str = "id, number, status, data, created_at, updated_at";

fn decode<T: DeserializeOwned>(ctx: &CompanyCtx, table: &str, r: &sqlx::postgres::PgRow) -> AppResult<Stored<T>> {
    let id: Uuid = r.get("id");
    Ok(Stored {
        id,
        number: r.get("number"),
        status: r.get("status"),
        doc: open_doc(&ctx.dek, table, id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

// `table` is always one of our constants, never user input.
/// Newest first; `limit` only for lists people read, never for what the valuation and the books use.
pub(crate) async fn load_all<T: DeserializeOwned>(
    st: &AppState,
    ctx: &CompanyCtx,
    table: &str,
    limit: Option<i64>,
) -> AppResult<Vec<Stored<T>>> {
    let limit = limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default();
    let sql = format!("SELECT {COLUMNS} FROM {table} WHERE company_id = $1 ORDER BY created_at DESC{limit}");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(ctx.id).fetch_all(&st.db).await?;
    rows.iter().map(|r| decode(ctx, table, r)).collect()
}

pub(crate) async fn load_one<T: DeserializeOwned>(
    st: &AppState,
    ctx: &CompanyCtx,
    table: &str,
    id: Uuid,
) -> AppResult<Stored<T>> {
    let sql = format!("SELECT {COLUMNS} FROM {table} WHERE id = $1 AND company_id = $2");
    let r = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, table, &r)
}

async fn insert<T: Serialize>(
    st: &AppState,
    ctx: &CompanyCtx,
    table: &str,
    seq: &str,
    prefix: &str,
    doc: T,
) -> AppResult<Stored<T>> {
    let mut tx = ctx.begin(&st.db).await?;
    let out = insert_in(&mut tx, ctx, table, seq, prefix, "draft", doc).await?;
    tx.commit().await?;
    Ok(out)
}

/// Numbers and stores a document on the caller's transaction (`seq` and `table` are our constants).
pub(crate) async fn insert_in<T: Serialize>(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    table: &str,
    seq: &str,
    prefix: &str,
    status: &str,
    doc: T,
) -> AppResult<Stored<T>> {
    let id = Uuid::now_v7();
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE companies SET {seq} = {seq} + 1 WHERE id = $1 RETURNING {seq}"
    )))
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let number = format!("{prefix}{n:05}");
    let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {table} (id, company_id, number, status, data) VALUES ($1, $2, $3, $4, $5) \
         RETURNING created_at, updated_at"
    )))
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(status)
    .bind(seal_doc(&ctx.dek, table, id, &doc))
    .fetch_one(&mut *tx)
    .await?;
    Ok(Stored { id, number, status: status.into(), doc, created_at, updated_at })
}

/// Saves a document that was in status `from` when loaded, unless it changed since (its version, `updated_at`): the
/// change made meanwhile wins (409).
pub(crate) async fn save<T: Serialize>(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    table: &str,
    s: &Stored<T>,
    from: &str,
) -> AppResult<OffsetDateTime> {
    let sql = format!(
        "UPDATE {table} SET status = $3, data = $4, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND status = $5 AND updated_at = $6 RETURNING updated_at"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(s.id)
        .bind(ctx.id)
        .bind(&s.status)
        .bind(seal_doc(&ctx.dek, table, s.id, &s.doc))
        .bind(from)
        .bind(s.updated_at)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::conflict("status", "It changed meanwhile; reload and try again"))
}

pub(crate) fn not_allowed(status: &str) -> AppError {
    AppError::conflict("status", format!("Not possible while it is {status}"))
}

/// A date from a request (default today) for actions on transfers and counts.
pub(crate) fn action_date(date: Option<String>) -> AppResult<Date> {
    match date.filter(|d| !d.is_empty()) {
        None => Ok(invoices::today()),
        Some(d) => v::parse_date(&d).ok_or_else(|| AppError::field("date", "invalid_date")),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ActionIn {
    date: Option<String>,
}

// ---------------------------------------------------------------------------
// Transfers
// ---------------------------------------------------------------------------

const TRANSFERS: &str = "stock_transfers";

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TransferLine {
    pub item_id: Uuid,
    pub quantity: Decimal,
    /// Batches, serials and bins taken from the source (resolved when the transfer is sent).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<items::LotLine>,
    /// The bin of the destination the units are put away to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_bin: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TransferInput {
    pub from_location_id: Uuid,
    pub to_location_id: Uuid,
    pub lines: Vec<TransferLine>,
    pub notes: Option<String>,
    /// The FTA's reference for a movement in or out of a designated zone (its transfer or licence reference): the
    /// Excise FAF's TransferID (FTA Requirements Document, Appendix 2 and 6).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fta_reference: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TransferDoc {
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub release_tax: HashMap<Uuid, Decimal>,
    #[serde(flatten)]
    pub input: TransferInput,
    /// Units leave the source on this date…
    pub sent_date: Option<String>,
    /// …and reach the destination on this one; in between they are in transit.
    pub received_date: Option<String>,
    /// Commit order of each leg on its business date. Older transfers replay in draft order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_order: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_order: Option<i64>,
    pub created_by: Option<String>,
}

impl TransferInput {
    fn checked(mut self, locations: &[Location], catalogue: &[Item]) -> AppResult<Self> {
        self.notes = self.notes.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        self.fta_reference = self.fta_reference.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        let mut e = Errors::default();
        let active = |id: Uuid| locations.iter().any(|l| l.id == id && !l.data.archived);
        if !active(self.from_location_id) {
            e.add("from_location_id", "invalid");
        }
        if !active(self.to_location_id) || self.to_location_id == self.from_location_id {
            e.add("to_location_id", "invalid");
        }
        if self.lines.is_empty() {
            e.add("lines", "required");
        }
        if self.lines.len() > 200 {
            e.add("lines", "too_many");
        }
        let bins = |id: Uuid| locations.iter().find(|l| l.id == id).map(|l| l.data.bins.clone()).unwrap_or_default();
        let (from_bins, to_bins) = (bins(self.from_location_id), bins(self.to_location_id));
        for (i, l) in self.lines.iter_mut().enumerate() {
            items::LotLine::normalize(&mut l.lots);
            items::LotLine::check(&l.lots, &mut e, &format!("lines.{i}.lots."));
            if items::LotLine::total(&l.lots) > l.quantity {
                e.add(format!("lines.{i}.lots"), "mismatch");
            }
            for (j, x) in l.lots.iter_mut().enumerate() {
                x.expiry = None;
                if x.bin.as_ref().is_some_and(|b| !from_bins.contains(b)) {
                    e.add(format!("lines.{i}.lots.{j}.bin"), "invalid");
                }
            }
            l.to_bin = l.to_bin.take().map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
            if l.to_bin.as_ref().is_some_and(|b| !to_bins.contains(b)) {
                e.add(format!("lines.{i}.to_bin"), "invalid");
            }
        }
        for (i, l) in self.lines.iter().enumerate() {
            if !catalogue.iter().any(|it| it.id == l.item_id && it.data.track_stock) {
                e.add(format!("lines.{i}.item_id"), "invalid");
            }
            if l.quantity <= Decimal::ZERO {
                e.add(format!("lines.{i}.quantity"), "out_of_range");
            } else {
                e.decimal(&format!("lines.{i}.quantity"), l.quantity, Decimal::ZERO, Decimal::from(MAX), 4);
            }
        }
        e.opt_text("notes", &self.notes, 1000);
        e.opt_text("fta_reference", &self.fta_reference, 50);
        e.finish()?;
        Ok(self)
    }
}

/// Every transfer (the excise module reads which leave a designated zone).
pub async fn load_transfers(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored<TransferDoc>>> {
    load_all(st, ctx, TRANSFERS, None).await
}

/// Transfer movements for the valuation: out of the source when sent, into the destination when received.
pub async fn transfer_events(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Event)>> {
    let list: Vec<Stored<TransferDoc>> = load_all(st, ctx, TRANSFERS, None).await?;
    let mut out = Vec::new();
    for t in list.iter().filter(|t| t.status == "sent" || t.status == "received") {
        let d = &t.doc;
        let legs = [
            (d.sent_date.as_deref(), d.input.from_location_id, -Decimal::ONE, d.sent_order),
            (d.received_date.as_deref(), d.input.to_location_id, Decimal::ONE, d.received_order),
        ];
        for (date, location, sign, transfer_order) in legs {
            let Some(date) = date.and_then(v::parse_date) else { continue };
            for l in &d.input.lines {
                // The units arrive as they left (same batches and serials), into the destination bin.
                let lots = match sign > Decimal::ZERO {
                    true => items::LotLine::into_bin(&l.lots, l.quantity, &l.to_bin),
                    false => l.lots.clone(),
                };
                let e = Event {
                    date,
                    kind: EventKind::Transfer,
                    transfer_order,
                    quantity: sign * l.quantity,
                    unit_cost: None,
                    written_to: None,
                    location,
                    source_id: t.id,
                    reference: t.number.clone(),
                    expense_linked: false,
                    produced: false,
                    receipt: None,
                    dims: Default::default(),
                    lots,
                };
                out.push((l.item_id, e));
            }
        }
    }
    Ok(out)
}

pub async fn create_transfer(st: &AppState, ctx: &CompanyCtx, input: TransferInput) -> AppResult<Stored<TransferDoc>> {
    ctx.require(Role::Accountant)?;
    let input = input.checked(&load_locations(st, ctx).await?, &items::load_items(st, ctx).await?)?;
    let doc = TransferDoc { input, created_by: Some(ctx.auth.name.clone()), ..Default::default() };
    let t = insert(st, ctx, TRANSFERS, "stock_transfer_seq", "TR-", doc).await?;
    ctx.audit(&st.db, "stock_transfer.created", json!({ "transfer_id": t.id, "number": t.number })).await;
    Ok(t)
}

async fn list_transfers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let list: Vec<Stored<TransferDoc>> = load_all(&st, &ctx, TRANSFERS, Some(1000)).await?;
    Ok(Json(list.iter().map(Stored::to_json).collect()))
}

async fn post_transfer(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(input): Input<TransferInput>,
) -> AppResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(create_transfer(&st, &ctx, input).await?.to_json())))
}

async fn get_transfer(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(load_one::<TransferDoc>(&st, &ctx, TRANSFERS, id).await?.to_json()))
}

async fn put_transfer(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(input, seen): Edit<TransferInput>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut t: Stored<TransferDoc> = load_one(&st, &ctx, TRANSFERS, id).await?;
    v::check_seen(seen, t.updated_at)?;
    let status = t.status.clone();
    if status == "sent" || status == "received" {
        // The FTA's reference often comes after the goods moved: it alone can still be entered.
        let reference = input.fta_reference.clone().map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        let rest = |i: TransferInput| serde_json::to_value(TransferInput { fta_reference: None, ..i }).ok();
        if rest(input) != rest(t.doc.input.clone()) {
            return Err(not_allowed(&status));
        }
        let mut e = Errors::default();
        e.opt_text("fta_reference", &reference, 50);
        e.finish()?;
        t.doc.input.fta_reference = reference;
    } else if status != "draft" {
        return Err(not_allowed(&status));
    } else {
        t.doc.input = input.checked(&load_locations(&st, &ctx).await?, &items::load_items(&st, &ctx).await?)?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    t.updated_at = save(&mut tx, &ctx, TRANSFERS, &t, &status).await?;
    ctx.audit_tx(&mut tx, "stock_transfer.updated", json!({ "transfer_id": id })).await?;
    tx.commit().await?;
    Ok(Json(t.to_json()))
}

/// send (draft → sent), receive (sent → received) or cancel (draft or sent → cancelled).
async fn transfer_action(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, action)): Path<(Uuid, Uuid, String)>,
    Edit(req, seen): Edit<ActionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut t: Stored<TransferDoc> = load_one(&st, &ctx, TRANSFERS, id).await?;
    v::check_seen(seen, t.updated_at)?;
    let from = t.status.clone();
    // Undoing a sent transfer changes what left a designated zone on its sent date.
    let was_sent = t.doc.sent_date.as_deref().and_then(v::parse_date);
    match (from.as_str(), action.as_str()) {
        ("draft", "send") => {
            t.doc.sent_date = Some(action_date(req.date)?.to_string());
            t.status = "sent".into();
        }
        ("sent", "receive") => {
            let date = action_date(req.date)?;
            if t.doc.sent_date.as_deref().and_then(v::parse_date).is_some_and(|s| date < s) {
                return Err(AppError::field("date", "out_of_range"));
            }
            t.doc.received_date = Some(date.to_string());
            t.status = "received".into();
        }
        ("draft" | "sent", "cancel") => t.status = "cancelled".into(),
        (_, "send" | "receive" | "cancel") => return Err(not_allowed(&from)),
        _ => return Err(AppError::not_found()),
    }
    let ids: Vec<Uuid> = t.doc.input.lines.iter().map(|l| l.item_id).collect();
    let day = match t.status.as_str() {
        "sent" => t.doc.sent_date.as_deref().and_then(v::parse_date),
        "received" => t.doc.received_date.as_deref().and_then(v::parse_date),
        _ => was_sent.filter(|_| from == "sent"),
    };
    if let Some(d) = day {
        crate::excise::ensure_open(&st, &ctx, d, &ids).await?;
        // It moves cost between averages kept per location, and decides which units a landed cost finds in stock
        // (`items::Fifo`): either changes a cost of sales, which a closed period must not see.
        items::ensure_after_locked(&st, &ctx, d).await?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    if t.status == "sent" {
        // The batches and serials leaving the source, frozen on the transfer.
        let date = day.expect("sent date");
        if load_locations(&st, &ctx)
            .await?
            .iter()
            .any(|l| l.id == t.doc.input.from_location_id && l.data.designated_zone.is_some())
        {
            for item in items::load_items(&st, &ctx).await? {
                if ids.contains(&item.id)
                    && let Some(x) = &item.data.excise
                {
                    t.doc.release_tax.insert(item.id, crate::excise::unit_tax(x, date, true));
                }
            }
        }
        let wants = t
            .doc
            .input
            .lines
            .iter_mut()
            .enumerate()
            .map(|(i, l)| crate::lots::Want {
                item_id: l.item_id,
                quantity: -l.quantity,
                lots: &mut l.lots,
                field: format!("lines.{i}.lots"),
            })
            .collect();
        crate::lots::resolve(&st, &ctx, &mut tx, t.doc.input.from_location_id, date, wants, false).await?;
        crate::excise::check_stamps(&st, &ctx, &mut tx, t.id, crate::excise::Pending::Transfer(&t.doc)).await?;
    }
    if matches!(t.status.as_str(), "sent" | "received") {
        // The next leg waits for this transaction to commit. A later reference edit cannot reorder it.
        let sequence: i64 = sqlx::query_scalar("UPDATE companies SET stock_transfer_leg_seq = stock_transfer_leg_seq + 1 WHERE id = $1 RETURNING stock_transfer_leg_seq")
            .bind(ctx.id).fetch_one(&mut *tx).await?;
        if t.status == "sent" {
            t.doc.sent_order = Some(sequence);
        } else {
            t.doc.received_order = Some(sequence);
        }
    }
    t.updated_at = save(&mut tx, &ctx, TRANSFERS, &t, &from).await?;
    ctx.audit_tx(&mut tx, &format!("stock_transfer.{}", t.status), json!({ "transfer_id": id })).await?;
    tx.commit().await?;
    Ok(Json(t.to_json()))
}

// ---------------------------------------------------------------------------
// Stock counts
// ---------------------------------------------------------------------------

pub(crate) const COUNTS: &str = "stock_counts";

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CountLine {
    pub item_id: Uuid,
    /// A batch or serial number: one line per item, bin and lot (none for untracked items).
    pub lot: Option<String>,
    pub bin: Option<String>,
    /// Units the books show at the location on the count date (refreshed until approval).
    pub expected: Decimal,
    /// What was counted; `None`: not counted, no adjustment.
    pub counted: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CountDoc {
    pub location_id: Uuid,
    pub date: String,
    /// Every stock item at the location, or only the chosen ones.
    pub full: bool,
    pub lines: Vec<CountLine>,
    pub notes: Option<String>,
    pub created_by: Option<String>,
    pub submitted_by: Option<String>,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    /// Adjustments recorded on approval.
    pub movements: Vec<Uuid>,
}

/// (item, bin, lot): one line of a count sheet.
type Place = (Uuid, Option<String>, Option<String>);
type Book = (HashMap<Place, Decimal>, HashMap<Uuid, Decimal>);

/// Book quantity per (item, bin, lot) at `location` at the end of `date`, and each stock item's average cost
/// there.
async fn book_at(st: &AppState, ctx: &CompanyCtx, catalogue: &[Item], location: Uuid, date: Date) -> AppResult<Book> {
    let vals = items::valuations_at(st, ctx, catalogue, Some(date)).await?;
    let mut qty = HashMap::new();
    let mut avg = HashMap::new();
    for (id, v) in vals {
        avg.insert(id, v.average_at(location));
        for ((l, bin, lot), q) in v.places {
            if l == location {
                qty.insert((id, bin, lot), q);
            }
        }
    }
    Ok((qty, avg))
}

fn line_key(l: &CountLine) -> Place {
    (l.item_id, l.bin.clone(), l.lot.clone())
}

/// The count with live book quantities (until approved) and the variance per line.
async fn count_json(st: &AppState, ctx: &CompanyCtx, mut c: Stored<CountDoc>) -> AppResult<Value> {
    let catalogue = items::load_items(st, ctx).await?;
    let date = v::parse_date(&c.doc.date).unwrap_or_else(invoices::today);
    let (book, avg) = book_at(st, ctx, &catalogue, c.doc.location_id, date).await?;
    if c.status != "approved" {
        for l in &mut c.doc.lines {
            l.expected = book.get(&line_key(l)).copied().unwrap_or_default();
        }
    }
    let mut out = c.to_json();
    let mut total = Decimal::ZERO;
    for (i, l) in c.doc.lines.iter().enumerate() {
        let item = catalogue.iter().find(|it| it.id == l.item_id);
        let variance = l.counted.map(|n| n - l.expected);
        let value = variance.map(|d| round2(d * avg.get(&l.item_id).copied().unwrap_or_default()));
        total += value.unwrap_or_default();
        let line = &mut out["lines"][i];
        line["name"] = json!(item.map(|it| it.data.name.clone()));
        line["sku"] = json!(item.and_then(|it| it.data.sku.clone()));
        line["unit_code"] = json!(item.map(|it| it.data.unit_code.clone()));
        line["tracking"] = json!(item.map(|it| it.data.tracking.clone()));
        line["variance"] = json!(variance);
        line["variance_value"] = json!(value);
    }
    out["variance_value"] = json!(round2(total));
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct NewCount {
    pub location_id: Uuid,
    pub date: Option<String>,
    /// Empty: a full count of every stock item at the location.
    pub item_ids: Vec<Uuid>,
    pub notes: Option<String>,
}

pub async fn create_count(st: &AppState, ctx: &CompanyCtx, req: NewCount) -> AppResult<Stored<CountDoc>> {
    ctx.require(Role::Accountant)?;
    let date = action_date(req.date)?;
    let mut e = Errors::default();
    if date > invoices::today() {
        e.add("date", "out_of_range");
    }
    if !load_locations(st, ctx).await?.iter().any(|l| l.id == req.location_id && !l.data.archived) {
        e.add("location_id", "invalid");
    }
    let notes = req.notes.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    e.opt_text("notes", &notes, 1000);
    let catalogue = items::load_items(st, ctx).await?;
    for (i, id) in req.item_ids.iter().enumerate() {
        if !catalogue.iter().any(|it| it.id == *id && it.data.track_stock) {
            e.add(format!("item_ids.{i}"), "invalid");
        }
    }
    e.finish()?;
    let (book, _) = book_at(st, ctx, &catalogue, req.location_id, date).await?;
    let full = req.item_ids.is_empty();
    let held = |id: Uuid| book.iter().any(|((i, _, _), q)| *i == id && !q.is_zero());
    // A full count lists active stock items and anything still held there (archived ones too).
    let mut chosen: Vec<&Item> = catalogue
        .iter()
        .filter(|it| it.data.track_stock)
        .filter(|it| if full { !it.data.archived || held(it.id) } else { req.item_ids.contains(&it.id) })
        .collect();
    chosen.sort_by_key(|it| it.data.name.to_lowercase());
    // One line per bin and batch or serial the books show there; an item held nowhere gets one empty line.
    let mut lines = Vec::new();
    for it in chosen {
        let mut places: Vec<(&Place, &Decimal)> =
            book.iter().filter(|((i, _, _), q)| *i == it.id && !q.is_zero()).collect();
        places.sort_by(|a, b| (&a.0.1, &a.0.2).cmp(&(&b.0.1, &b.0.2)));
        if places.is_empty() {
            lines.push(CountLine { item_id: it.id, ..Default::default() });
        }
        for ((_, bin, lot), q) in places {
            lines.push(CountLine { item_id: it.id, lot: lot.clone(), bin: bin.clone(), expected: *q, counted: None });
        }
    }
    let doc = CountDoc {
        location_id: req.location_id,
        date: date.to_string(),
        full,
        lines,
        notes,
        created_by: Some(ctx.auth.name.clone()),
        ..Default::default()
    };
    let c = insert(st, ctx, COUNTS, "stock_count_seq", "SC-", doc).await?;
    ctx.audit(&st.db, "stock_count.created", json!({ "count_id": c.id, "number": c.number })).await;
    Ok(c)
}

async fn list_counts(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let list: Vec<Stored<CountDoc>> = load_all(&st, &ctx, COUNTS, Some(1000)).await?;
    Ok(Json(
        list.iter()
            .map(|c| {
                let counted = c.doc.lines.iter().filter(|l| l.counted.is_some()).count();
                json!({ "id": c.id, "number": c.number, "status": c.status, "location_id": c.doc.location_id,
                        "date": c.doc.date, "full": c.doc.full, "lines": c.doc.lines.len(), "counted": counted,
                        "created_at": rfc3339(c.created_at) })
            })
            .collect(),
    ))
}

async fn post_count(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<NewCount>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let c = create_count(&st, &ctx, req).await?;
    Ok((StatusCode::CREATED, Json(count_json(&st, &ctx, c).await?)))
}

async fn get_count(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let c = load_one(&st, &ctx, COUNTS, id).await?;
    Ok(Json(count_json(&st, &ctx, c).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CountedIn {
    item_id: Uuid,
    lot: Option<String>,
    bin: Option<String>,
    counted: Option<Decimal>,
    /// An untouched quantity is blank. Clearing a nonblank one must name what the counter saw.
    previous_counted: Option<Decimal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CountSheetIn {
    lines: Vec<CountedIn>,
    notes: Option<String>,
}

/// Records counted quantities on a draft (lines left out keep theirs; `counted: null` clears one).
async fn put_count(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CountSheetIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM stock_counts WHERE id = $1 AND company_id = $2 FOR UPDATE"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut c: Stored<CountDoc> = decode(&ctx, COUNTS, &row)?;
    if c.status != "draft" {
        return Err(not_allowed(&c.status));
    }
    let mut e = Errors::default();
    let catalogue = items::load_items(&st, &ctx).await?;
    let bins = load_locations(&st, &ctx)
        .await?
        .into_iter()
        .find(|l| l.id == c.doc.location_id)
        .map(|l| l.data.bins)
        .unwrap_or_default();
    let code = |x: &Option<String>| x.as_ref().map(|y| y.trim().to_string()).filter(|y| !y.is_empty());
    for (i, l) in req.lines.iter().enumerate() {
        if let Some(n) = l.counted {
            e.decimal(&format!("lines.{i}.counted"), n, Decimal::ZERO, Decimal::from(MAX), 4);
        }
        let key = (l.item_id, code(&l.bin), code(&l.lot));
        if let Some(line) = c.doc.lines.iter_mut().find(|x| line_key(x) == key) {
            if line.counted != l.previous_counted && line.counted != l.counted {
                return Err(count_changed());
            }
            line.counted = l.counted;
            continue;
        }
        if l.previous_counted.is_some() {
            return Err(count_changed());
        }
        // A batch, serial or bin the books do not show here: counters add what they found.
        let item = catalogue.iter().find(|it| it.id == l.item_id && it.data.track_stock);
        let listed = c.doc.full || c.doc.lines.iter().any(|x| x.item_id == l.item_id);
        match item {
            Some(it) if listed => {
                if key.2.as_ref().is_some_and(|x| x.chars().count() > 40)
                    || (it.data.tracking == "none") == key.2.is_some()
                {
                    e.add(format!("lines.{i}.lot"), if key.2.is_none() { "required" } else { "invalid" });
                }
                if key.1.as_ref().is_some_and(|b| !bins.contains(b)) {
                    e.add(format!("lines.{i}.bin"), "invalid");
                }
                c.doc.lines.push(CountLine {
                    item_id: l.item_id,
                    bin: key.1,
                    lot: key.2,
                    expected: Decimal::ZERO,
                    counted: l.counted,
                });
            }
            _ => e.add(format!("lines.{i}.item_id"), "invalid"),
        }
    }
    if c.doc.lines.len() > 10_000 {
        e.add("lines", "too_many");
    }
    if let Some(notes) = req.notes {
        c.doc.notes = Some(notes.trim().to_string()).filter(|n| !n.is_empty());
    }
    e.opt_text("notes", &c.doc.notes, 1000);
    e.finish()?;
    c.updated_at = save(&mut tx, &ctx, COUNTS, &c, "draft").await?;
    ctx.audit_tx(&mut tx, "stock_count.updated", json!({ "count_id": id })).await?;
    tx.commit().await?;
    Ok(Json(count_json(&st, &ctx, c).await?))
}

/// Ends the reason of units a count found under another batch or bin of the same designated zone.
const REBATCHED: &str = ": found under another batch or bin";

/// Units that went missing from the company's designated zones in `[from, to]`, or were used up there: the item of each
/// (VAT treats them as imported, Executive Regulation Art. 51(9)). Excise records a shortage the FTA excused as `destroyed`
/// too, and VAT knows no excuse (Art. 51(9)(b)): those are named for a person to tell from goods really destroyed.
pub(crate) async fn zone_shortages(st: &AppState, ctx: &CompanyCtx, from: Date, to: Date) -> AppResult<Vec<Uuid>> {
    let locations = load_locations(st, ctx).await?;
    if locations.iter().all(|l| l.data.designated_zone.is_none()) {
        return Ok(Vec::new());
    }
    let main = main_location(&locations);
    let zoned =
        |id: Option<Uuid>| locations.iter().any(|l| l.id == id.unwrap_or(main) && l.data.designated_zone.is_some());
    let gone = |m: &items::MovementData| {
        m.kind == "adjustment"
            && m.quantity < Decimal::ZERO
            && m.excise.as_deref() != Some("input")
            && !m.reason.as_ref().is_some_and(|r| r.ends_with(REBATCHED))
            && v::parse_date(&m.date).is_some_and(|d| from <= d && d <= to)
            && zoned(m.location_id)
    };
    let mut out: Vec<Uuid> =
        items::load_movements(st, ctx).await?.iter().filter(|m| gone(&m.data)).map(|m| m.item_id).collect();
    out.sort();
    out.dedup();
    Ok(out)
}

fn count_changed() -> AppError {
    AppError::conflict("count_changed", "Someone changed the count. Reopen the sheet before changing it again")
}

#[derive(Deserialize, Default)]
struct CountActionIn {
    updated_at: Option<String>,
}

/// submit (draft → submitted), approve and reject (admins: submitted → approved or back to draft),
/// cancel (draft or submitted → cancelled). Approval records the differences as stock adjustments on
/// the count date at the location, valued at the average cost (Dr/Cr 1200 Inventory against 5100
/// Stock adjustments, `items::postings`).
async fn count_action(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, action)): Path<(Uuid, Uuid, String)>,
    v::InputOr(req): v::InputOr<CountActionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut c: Stored<CountDoc> = load_one(&st, &ctx, COUNTS, id).await?;
    if req.updated_at.is_some_and(|seen| seen != rfc3339(c.updated_at)) {
        return Err(count_changed());
    }
    let from = c.status.clone();
    let mut tx = None;
    match (from.as_str(), action.as_str()) {
        ("draft", "submit") => {
            if c.doc.lines.iter().all(|l| l.counted.is_none()) {
                return Err(AppError::field("lines", "required"));
            }
            c.doc.submitted_by = Some(ctx.auth.name.clone());
            c.status = "submitted".into();
        }
        ("submitted", "reject") => {
            ctx.require(Role::Admin)?;
            c.status = "draft".into();
        }
        ("submitted", "approve") => {
            ctx.require(Role::Admin)?;
            let date = v::parse_date(&c.doc.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
            // The adjustments reach the books on the count date.
            items::ensure_after_locked(&st, &ctx, date).await?;
            let ids: Vec<Uuid> = c.doc.lines.iter().map(|l| l.item_id).collect();
            crate::excise::ensure_open(&st, &ctx, date, &ids).await?;
            let catalogue = items::load_items(&st, &ctx).await?;
            // A shortage of excise goods in a designated zone is a release unless the FTA excused it (EXCISE.md).
            let zone = load_locations(&st, &ctx)
                .await?
                .iter()
                .any(|l| l.id == c.doc.location_id && l.data.designated_zone.is_some());
            let mut t = ctx.begin(&st.db).await?;
            // Book quantities under the lot lock, so no document naming batches or serials slips in between.
            crate::lots::lock(&mut t, &ctx).await?;
            let (book, avg) = book_at(&st, &ctx, &catalogue, c.doc.location_id, date).await?;
            let mut adjustments = Vec::new();
            // Units of an item found under another batch or bin of the zone never left it: only the rest is short.
            let mut found: HashMap<Uuid, Decimal> = HashMap::new();
            for l in c.doc.lines.iter().filter(|_| zone) {
                let over = l.counted.unwrap_or_default() - book.get(&line_key(l)).copied().unwrap_or_default();
                if l.counted.is_some() && over > Decimal::ZERO {
                    *found.entry(l.item_id).or_default() += over;
                }
            }
            for (i, l) in c.doc.lines.iter_mut().enumerate() {
                l.expected = book.get(&line_key(l)).copied().unwrap_or_default();
                let Some(variance) = l.counted.map(|n| n - l.expected).filter(|d| !d.is_zero()) else { continue };
                if !avg.contains_key(&l.item_id) {
                    continue; // stock tracking was turned off meanwhile
                }
                let kept = match found.get_mut(&l.item_id).filter(|_| variance < Decimal::ZERO) {
                    Some(found) => {
                        let kept = (*found).min(-variance);
                        *found -= kept;
                        -kept
                    }
                    None => Decimal::ZERO,
                };
                for (quantity, moved) in [(kept, true), (variance - kept, false)] {
                    if quantity.is_zero() {
                        continue;
                    }
                    // The difference is at the line's bin and batch or serial.
                    let lots = if l.lot.is_some() || l.bin.is_some() {
                        vec![items::LotLine {
                            lot: l.lot.clone(),
                            bin: l.bin.clone(),
                            quantity: quantity.abs(),
                            expiry: None,
                        }]
                    } else {
                        Vec::new()
                    };
                    let m = items::MovementData {
                        kind: "adjustment".into(),
                        date: c.doc.date.clone(),
                        quantity,
                        reason: Some(format!("Stock count {}{}", c.number, if moved { REBATCHED } else { "" })),
                        location_id: Some(c.doc.location_id),
                        excise: (zone
                            && !moved
                            && quantity < Decimal::ZERO
                            && catalogue.iter().any(|i| i.id == l.item_id && i.data.excise.is_some()))
                        .then(|| "lost".into()),
                        lots,
                        ..Default::default()
                    };
                    adjustments.push((i, l.item_id, m));
                }
            }
            // Units found are checked like any receipt (a serial once, in a unit of one; a batch item names its
            // batch) and a named batch or serial short must be there to leave; units without one stay at their
            // place, as untracked stock does.
            let wants = adjustments
                .iter_mut()
                .filter(|(_, _, m)| m.quantity > Decimal::ZERO || m.lots.iter().any(|x| x.lot.is_some()))
                .map(|(i, item, m)| crate::lots::Want {
                    item_id: *item,
                    quantity: m.quantity,
                    lots: &mut m.lots,
                    field: format!("lines.{i}.lots"),
                })
                .collect();
            crate::lots::resolve(&st, &ctx, &mut t, c.doc.location_id, date, wants, false).await?;
            for (_, item, m) in &adjustments {
                c.doc.movements.push(items::insert_movement(&mut t, &ctx, *item, m).await?);
            }
            c.doc.approved_by = Some(ctx.auth.name.clone());
            c.doc.approved_at = Some(now());
            c.status = "approved".into();
            tx = Some(t);
        }
        ("draft" | "submitted", "cancel") => c.status = "cancelled".into(),
        (_, "submit" | "approve" | "reject" | "cancel") => return Err(not_allowed(&from)),
        _ => return Err(AppError::not_found()),
    }
    let mut tx = match tx {
        Some(t) => t,
        None => ctx.begin(&st.db).await?,
    };
    c.updated_at = save(&mut tx, &ctx, COUNTS, &c, &from).await?;
    let audit = match action.as_str() {
        "reject" => "stock_count.rejected".to_string(),
        _ => format!("stock_count.{}", c.status),
    };
    ctx.audit_tx(&mut tx, &audit, json!({ "count_id": id, "adjustments": c.doc.movements.len() })).await?;
    tx.commit().await?;
    Ok(Json(count_json(&st, &ctx, c).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FormatQuery {
    format: String,
}

/// The count sheet to print or fill in a spreadsheet: book quantity, counted and difference per item.
async fn count_sheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<FormatQuery>,
) -> AppResult<Response> {
    let c: Stored<CountDoc> = load_one(&st, &ctx, COUNTS, id).await?;
    let (number, location) = (c.number.clone(), c.doc.location_id);
    let date = c.doc.date.clone();
    let out = count_json(&st, &ctx, c).await?;
    let locations = load_locations(&st, &ctx).await?;
    let place = locations.iter().find(|l| l.id == location).map(Location::label).unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let rows: Vec<Vec<String>> = out["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            vec![
                text(&l["name"]),
                text(&l["sku"]),
                text(&l["unit_code"]),
                text(&l["expected"]),
                text(&l["counted"]),
                text(&l["variance"]),
                text(&l["bin"]),
                text(&l["lot"]),
            ]
        })
        .collect();
    let header = ["Item", "SKU", "Unit", "Book quantity", "Counted", "Difference", "Bin", "Batch or serial"]
        .map(String::from)
        .to_vec();
    ctx.audit(&st.db, "stock_count.exported", json!({ "count_id": id, "format": q.format })).await;
    crate::io::table(
        &q.format,
        &format!("stock-count-{number}"),
        &format!("Stock count {number}"),
        vec![format!("Location: {place}"), format!("Date: {date}")],
        header,
        rows,
    )
    .await
}

// ---------------------------------------------------------------------------
// Reorder points and purchase orders
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
pub struct Suggestion {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_demand: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stock_out: Option<String>,
    pub item_id: Uuid,
    pub name: String,
    pub sku: Option<String>,
    pub unit_code: String,
    /// The reorder point's location; `None`: the overall point on all stock.
    pub location_id: Option<Uuid>,
    pub on_hand: Decimal,
    /// Of it, promised to customers on confirmed sales orders (`orders::reserved`).
    pub reserved: Decimal,
    /// Still to arrive on open purchase orders (drafts included).
    pub on_order: Decimal,
    pub level: Decimal,
    /// What to order now: zero when open orders already cover it.
    pub quantity: Decimal,
    /// AED per unit: the catalogue cost, else the current average.
    pub unit_cost: Decimal,
    pub supplier: Option<Supplier>,
}

/// Items whose stock, less what confirmed sales orders reserve, is at or below a reorder point. The quantity to order
/// is the rule's quantity (default: the level) and at least what brings that stock plus open orders back above the
/// level; nothing when open orders already do.
pub fn suggestions(
    catalogue: &[Item],
    vals: &HashMap<Uuid, Valuation>,
    on_order: &items::Units,
    reserved: &items::Units,
) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for item in catalogue {
        let Some(val) = vals.get(&item.id) else { continue };
        let today = invoices::today();
        let data = &item.data;
        let supplier = data.supplier.as_ref();
        let lead = data.lead_time_days.or_else(|| supplier?.lead_time_days);
        let safety = data.safety_days.or_else(|| supplier?.safety_days).unwrap_or_default();
        let mut rules = items::rules(item);
        let forecast_only = rules.is_empty();
        if forecast_only && lead.is_some() && data.track_stock && !data.archived {
            rules.push((None, Decimal::ZERO, None));
        }
        for (location, level, quantity) in rules {
            let on_hand = items::on_hand_at(val, location);
            let ordered = items::units_at(on_order, item.id, location);
            let reserved = items::units_at(reserved, item.id, location);
            let available = on_hand - reserved;
            let short = level - available - ordered;
            let low = !forecast_only && available <= level;
            let mut quantity =
                if low && short >= Decimal::ZERO { quantity.unwrap_or(level).max(short) } else { Decimal::ZERO };
            let (mut daily_demand, mut order_by, mut stock_out) = (None, None, None);
            if let Some(lead) = lead {
                let issued: Decimal = val
                    .history
                    .iter()
                    .filter(|a| {
                        matches!(a.kind, EventKind::Sale | EventKind::Delivery | EventKind::Adjustment)
                            && a.quantity < Decimal::ZERO
                            && location.is_none_or(|l| l == a.location_id)
                            && (0..90).contains(&(today - a.date).whole_days())
                    })
                    .map(|a| -a.quantity)
                    .sum();
                let horizon = i64::from(lead) + i64::from(safety);
                let stock = available + ordered;
                daily_demand = Some((issued / Decimal::from(90)).round_dp(6));
                if issued > Decimal::ZERO {
                    let coverage = stock * Decimal::from(90);
                    let need = issued * Decimal::from(horizon);
                    if coverage < need {
                        quantity = quantity.max((need / Decimal::from(90)).ceil() - stock);
                    }
                    if let Ok(days) = i64::try_from((coverage / issued).floor())
                        && days.abs_diff(0) < 3_000_000
                    {
                        let on = |n| today.checked_add(time::Duration::days(n)).map(|d| d.to_string());
                        order_by = on(days - horizon);
                        stock_out = on(days);
                    }
                }
            }
            if !low && quantity <= Decimal::ZERO {
                continue;
            }
            out.push(Suggestion {
                daily_demand,
                order_by,
                stock_out,
                item_id: item.id,
                name: item.data.name.clone(),
                sku: item.data.sku.clone(),
                unit_code: item.data.unit_code.clone(),
                location_id: location,
                on_hand,
                reserved,
                on_order: ordered,
                level,
                quantity,
                unit_cost: item.data.cost.unwrap_or(val.average),
                supplier: item.data.supplier.clone(),
            });
        }
    }
    out
}

/// Units still to arrive per (item, location) on purchase orders that still take goods (drafts too; a partly billed
/// or fully billed order still receives the rest), excluding closed and cancelled orders.
async fn on_order(st: &AppState, ctx: &CompanyCtx, main: Uuid) -> AppResult<items::Units> {
    let mut out = items::Units::new();
    for po in purchasing::load_where(st, ctx, |po| po.status == "draft" || po.can_receive()).await? {
        let location = po.doc.input.location_id.unwrap_or(main);
        for l in &po.doc.input.lines {
            if let Some(item) = l.item_id.filter(|_| l.quantity > l.received) {
                *out.entry((item, location)).or_default() += l.quantity - l.received;
            }
        }
    }
    Ok(out)
}

pub async fn reorder_list(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Suggestion>> {
    let catalogue = items::load_items(st, ctx).await?;
    if catalogue.iter().all(|i| {
        items::rules(i).is_empty()
            && i.data.lead_time_days.is_none()
            && i.data.supplier.as_ref().is_none_or(|s| s.lead_time_days.is_none())
    }) {
        return Ok(Vec::new());
    }
    let vals = items::valuations(st, ctx, &catalogue).await?;
    let main = main_location(&load_locations(st, ctx).await?);
    let reserved = crate::orders::reserved(st, ctx).await?;
    Ok(suggestions(&catalogue, &vals, &on_order(st, ctx, main).await?, &reserved))
}

/// How many items are at or below a reorder point (the dashboard alert).
pub async fn low_stock_count(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let mut ids: Vec<Uuid> = reorder_list(st, ctx).await?.iter().map(|s| s.item_id).collect();
    ids.dedup();
    Ok(ids.len())
}

async fn get_reorder(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "suggestions": reorder_list(&st, &ctx).await? })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct OrderLine {
    pub item_id: Uuid,
    /// Deliver to (default: the member's default location).
    pub location_id: Option<Uuid>,
    pub quantity: Decimal,
    /// Default: the item's preferred supplier.
    pub supplier: Option<Supplier>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OrdersIn {
    lines: Vec<OrderLine>,
}

/// Draft purchase orders from reorder suggestions: one per supplier and delivery location, at the
/// catalogue cost (else the average) in AED, through the purchasing module.
pub async fn create_orders(st: &AppState, ctx: &CompanyCtx, lines: Vec<OrderLine>) -> AppResult<Vec<purchasing::Po>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    if lines.is_empty() || lines.len() > 200 {
        e.add("lines", if lines.is_empty() { "required" } else { "too_many" });
    }
    let catalogue = items::load_items(st, ctx).await?;
    let vals = items::valuations(st, ctx, &catalogue).await?;
    let mut groups: BTreeMap<(String, Uuid), (Supplier, Vec<PoLine>)> = BTreeMap::new();
    for (i, l) in lines.into_iter().enumerate() {
        let f = |k: &str| format!("lines.{i}.{k}");
        let Some(item) = catalogue.iter().find(|it| it.id == l.item_id && it.data.track_stock) else {
            e.add(f("item_id"), "invalid");
            continue;
        };
        if l.quantity <= Decimal::ZERO {
            e.add(f("quantity"), "out_of_range");
        } else {
            e.decimal(&f("quantity"), l.quantity, Decimal::ZERO, Decimal::from(MAX), 4);
        }
        let mut supplier = l.supplier.or_else(|| item.data.supplier.clone()).unwrap_or_default();
        supplier.normalize();
        if supplier.name.is_empty() {
            e.add(f("supplier"), "required");
            continue;
        }
        let location = match location_for(st, ctx, l.location_id).await {
            Ok(id) => id,
            Err(_) => {
                e.add(f("location_id"), "invalid");
                continue;
            }
        };
        let cost = item.data.cost.or_else(|| vals.get(&item.id).map(|v| v.average)).unwrap_or_default();
        let line = PoLine {
            item_id: Some(item.id),
            description: item.data.description.clone().unwrap_or_else(|| item.data.name.clone()),
            quantity: l.quantity,
            unit_code: item.data.unit_code.clone(),
            unit_price: cost.round_dp(4),
            // As the order form does: what the item is sold at, standard-rated unless zero, exempt or out of scope.
            tax_category: if ["Z", "E", "O"].contains(&item.data.tax_category.as_str()) {
                item.data.tax_category.clone()
            } else {
                "S".into()
            },
            ..Default::default()
        };
        groups.entry((supplier.key(), location)).or_insert_with(|| (supplier, Vec::new())).1.push(line);
    }
    e.finish()?;
    let mut inputs = Vec::new();
    for ((_, location), (supplier, lines)) in groups {
        let input = PoInput {
            supplier,
            issue_date: invoices::today().to_string(),
            lines,
            location_id: Some(location),
            ..Default::default()
        };
        inputs.push(purchasing::checked(st, ctx, input).await?); // every order is valid before any is saved
    }
    let mut out = Vec::new();
    for input in inputs {
        out.push(purchasing::create_po(st, ctx, input).await?);
    }
    ctx.audit(
        &st.db,
        "stock.reorder_ordered",
        json!({ "purchase_order_ids": out.iter().map(|p| p.id).collect::<Vec<_>>() }),
    )
    .await;
    Ok(out)
}

async fn post_orders(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<OrdersIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let list = create_orders(&st, &ctx, req.lines).await?;
    Ok((StatusCode::CREATED, Json(json!({ "purchase_orders": list.iter().map(|p| p.summary()).collect::<Vec<_>>() }))))
}

// ---------------------------------------------------------------------------
// Valuation report
// ---------------------------------------------------------------------------

/// An item's value split by location: `(location, quantity, value)`, `None` for units in transit. Each
/// part is quantity × average; the rounding rest goes to the largest part, so the parts add up to the
/// item's value exactly.
pub fn split(val: &Valuation) -> Vec<(Option<Uuid>, Decimal, Decimal)> {
    if val.per_location {
        // Each location (and each transfer in transit) keeps its own value: the parts are the pools.
        let mut parts: Vec<(Option<Uuid>, Decimal, Decimal)> = Vec::new();
        for (k, p) in val.pools.iter().filter(|(_, p)| !(p.qty.is_zero() && p.val.is_zero())) {
            let at = if val.locations.contains_key(k) {
                Some(*k)
            } else if k.is_nil() {
                val.locations.keys().next().copied()
            } else {
                None
            };
            match parts.iter_mut().find(|x| x.0 == at) {
                Some(x) => (x.1, x.2) = (x.1 + p.qty, x.2 + p.val),
                None => parts.push((at, p.qty, p.val)),
            }
        }
        return parts;
    }
    let mut parts: Vec<(Option<Uuid>, Decimal, Decimal)> = val
        .locations
        .iter()
        .map(|(l, q)| (Some(*l), *q))
        .chain([(None, val.in_transit())])
        .filter(|(_, q)| !q.is_zero())
        .map(|(l, q)| (l, q, round2(q * val.average)))
        .collect();
    let rest = val.value - parts.iter().map(|p| p.2).sum::<Decimal>();
    if !rest.is_zero() {
        match parts.iter_mut().max_by_key(|p| p.1.abs()) {
            Some(p) => p.2 += rest,
            None => parts.push((val.locations.keys().next().copied(), Decimal::ZERO, rest)),
        }
    }
    parts
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ValuationQuery {
    /// YYYY-MM-DD, default today.
    date: Option<String>,
    location: Option<Uuid>,
    /// csv, xlsx or pdf: a download instead of JSON.
    format: Option<String>,
}

pub async fn valuation(st: &AppState, ctx: &CompanyCtx, date: Date, location: Option<Uuid>) -> AppResult<Value> {
    let catalogue = items::load_items(st, ctx).await?;
    let vals = items::valuations_at(st, ctx, &catalogue, Some(date)).await?;
    let locations = load_locations(st, ctx).await?;
    let mut rows = Vec::new();
    let mut by_location: BTreeMap<Option<Uuid>, Decimal> = BTreeMap::new();
    for item in &catalogue {
        let Some(val) = vals.get(&item.id) else { continue };
        for (loc, quantity, value) in split(val) {
            if location.is_some() && loc != location {
                continue;
            }
            *by_location.entry(loc).or_default() += value;
            // With averages per location, units in transit keep the cost they left with.
            let average = match loc {
                Some(l) => val.average_at(l),
                None if val.per_location && !quantity.is_zero() => (value / quantity).round_dp(4),
                None => val.average,
            };
            rows.push(json!({ "item_id": item.id, "name": item.data.name, "sku": item.data.sku,
                              "unit_code": item.data.unit_code, "location_id": loc, "quantity": quantity,
                              "average": average, "value": value }));
        }
    }
    let summary: Vec<Value> = locations
        .iter()
        .filter(|l| location.is_none_or(|x| x == l.id))
        .map(|l| json!({ "id": l.id, "name": l.label(), "value": round2(by_location.get(&Some(l.id)).copied().unwrap_or_default()) }))
        .collect();
    Ok(json!({
        "date": date.to_string(),
        "location_id": location,
        "rows": rows,
        "locations": summary,
        "in_transit": round2(by_location.get(&None).copied().unwrap_or_default()),
        "total_value": round2(by_location.values().copied().sum()),
    }))
}

async fn get_valuation(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ValuationQuery>,
) -> AppResult<Response> {
    let date = action_date(q.date)?;
    let mut report = valuation(&st, &ctx, date, q.location).await?;
    let Some(format) = q.format else {
        // What the books hold on 1200 beside it: a journal on that account (an opening one) makes them differ.
        if q.location.is_none() && ctx.reaches(crate::access::Area::Accounting, false) {
            let books =
                crate::bank::ledger_balances(&st, &ctx, &[crate::ledger::acct::INVENTORY.to_string()], date).await?;
            report["ledger"] = json!(round2(books.values().copied().sum()));
        }
        return Ok(Json(report).into_response());
    };
    let locations = load_locations(&st, &ctx).await?;
    let name = |v: &Value| {
        v.as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .and_then(|id| locations.iter().find(|l| l.id == id))
            .map_or_else(|| "In transit".to_string(), Location::label)
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut rows: Vec<Vec<String>> = report["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            vec![
                text(&r["name"]),
                text(&r["sku"]),
                name(&r["location_id"]),
                text(&r["quantity"]),
                text(&r["unit_code"]),
                text(&r["average"]),
                text(&r["value"]),
            ]
        })
        .collect();
    rows.push(vec![
        "Total".into(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        text(&report["total_value"]),
    ]);
    let per_location =
        settings(&st, &ctx).await?.location_costing_from.as_deref().and_then(v::parse_date).is_some_and(|d| d <= date);
    let method = if per_location { "Weighted average cost per location, AED" } else { "Weighted average cost, AED" };
    let mut notes = vec![format!("As at {date}"), method.into()];
    if let Some(l) = q.location {
        notes.push(format!("Location: {}", name(&json!(l))));
    }
    let header =
        ["Item", "SKU", "Location", "Quantity", "Unit", "Average cost (AED)", "Value (AED)"].map(String::from).to_vec();
    ctx.audit(&st.db, "stock.valuation_exported", json!({ "format": format })).await;
    crate::io::table(&format, &format!("stock-valuation-{date}"), "Stock valuation", notes, header, rows).await
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/stock/locations", get(list_locations).post(create_location))
        .route("/api/companies/{cid}/stock/locations/{id}", put(update_location))
        .route("/api/companies/{cid}/stock/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/stock/transfers", get(list_transfers).post(post_transfer))
        .route("/api/companies/{cid}/stock/transfers/{id}", get(get_transfer).put(put_transfer))
        .route("/api/companies/{cid}/stock/transfers/{id}/{action}", post(transfer_action))
        .route("/api/companies/{cid}/stock/counts", get(list_counts).post(post_count))
        .route("/api/companies/{cid}/stock/counts/{id}", get(get_count).put(put_count))
        .route("/api/companies/{cid}/stock/counts/{id}/sheet", get(count_sheet))
        .route("/api/companies/{cid}/stock/counts/{id}/{action}", post(count_action))
        .route("/api/companies/{cid}/stock/reorder", get(get_reorder))
        .route("/api/companies/{cid}/stock/reorder/orders", post(post_orders))
        .route("/api/companies/{cid}/stock/valuation", get(get_valuation))
        .route("/api/companies/{cid}/stock/options", get(get_options).put(put_options))
        .merge(crate::lots::routes())
        .merge(crate::assembly::routes())
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "get_stock_valuation",
        description: "Stock valuation (weighted average cost, AED) per item and location as at a date, with totals per location and in transit. Also lists the stock locations.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "date": { "type": "string", "description": "YYYY-MM-DD, default today" },
                        "location": { "type": "string", "description": "location id or name; default all" } }),
                &[],
            )
        },
    },
    Tool {
        name: "get_reorder_suggestions",
        description: "Items at or below a reorder point, with stock, open purchase orders, the quantity to order and the preferred supplier.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "trace_stock_lot",
        description: "Where a batch (lot) or serial number is and its history: receipts, transfers, sales, returns, adjustments. Pass the code, optionally the item (id, name or SKU); also finds which item a scanned code or serial belongs to.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "code": { "type": "string", "description": "batch or serial number, or a scanned GS1 code" },
                        "item": { "type": "string", "description": "item id, name or SKU (optional)" } }),
                &["code"],
            )
        },
    },
    Tool {
        name: "get_expiring_stock",
        description: "Batches in stock that have expired or expire within a number of days (default: the company's warning window), per location and bin, with quantity and value.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "days": { "type": "integer" }, "location": { "type": "string", "description": "location id or name" } }),
                &[],
            )
        },
    },
    Tool {
        name: "create_stock_transfer",
        description: "Create a draft transfer of stock between two locations. Sending and receiving it is done in the app.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "from": { "type": "string", "description": "source location id or name" },
                    "to": { "type": "string", "description": "destination location id or name" },
                    "lines": { "type": "array", "items": { "type": "object", "properties": {
                        "item": { "type": "string", "description": "item id, name or SKU" }, "quantity": { "type": "string" } },
                        "required": ["item", "quantity"] } },
                    "notes": { "type": "string" }
                }),
                &["from", "to", "lines"],
            )
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let result: AppResult<ToolOutput> = async {
        match name {
            "get_stock_valuation" => {
                let date = action_date(s("date"))?;
                let location = match s("location") {
                    Some(k) => Some(find_location(st, ctx, &k).await?),
                    None => None,
                };
                let mut out = valuation(st, ctx, date, location).await?;
                if let Some(rows) = out["rows"].as_array_mut() {
                    rows.truncate(200);
                }
                out["all_locations"] = json!(load_locations(st, ctx).await?);
                Ok((out, None))
            }
            "get_reorder_suggestions" => Ok((json!({ "suggestions": reorder_list(st, ctx).await? }), None)),
            "trace_stock_lot" => {
                let code = s("code").ok_or_else(|| AppError::field("code", "required"))?;
                let matches = crate::lots::lookup(st, ctx, &code, false).await?;
                let wanted = match s("item") {
                    Some(k) => Some(items::find_item(st, ctx, &k).await?.id),
                    None => None,
                };
                let mut traces = Vec::new();
                for m in matches.iter().filter(|m| wanted.is_none_or(|w| m["item_id"] == json!(w))) {
                    let (Some(id), Some(lot)) = (m["item_id"].as_str().and_then(|x| x.parse().ok()), m["lot"].as_str())
                    else {
                        continue;
                    };
                    let item = items::load_item(st, ctx, id).await?;
                    let v =
                        items::valuations(st, ctx, std::slice::from_ref(&item)).await?.remove(&id).unwrap_or_default();
                    let mut t = crate::lots::trace(&item, &v, lot);
                    if let Some(list) = t["movements"].as_array_mut() {
                        list.truncate(100);
                    }
                    traces.push(t);
                }
                Ok((json!({ "matches": matches, "traces": traces, "locations": load_locations(st, ctx).await? }), None))
            }
            "get_expiring_stock" => {
                let days = match &input["days"] {
                    Value::Number(n) => n.as_i64(),
                    v => v.as_str().and_then(|x| x.trim().parse().ok()),
                };
                let days = days.unwrap_or(settings(st, ctx).await?.warning_days()).clamp(0, 3650);
                let location = match s("location") {
                    Some(k) => Some(find_location(st, ctx, &k).await?),
                    None => None,
                };
                let catalogue = items::load_items(st, ctx).await?;
                let vals = items::valuations(st, ctx, &catalogue).await?;
                let mut rows = crate::lots::expiring_rows(&catalogue, &vals, invoices::today(), days, location);
                rows.truncate(200);
                Ok((json!({ "days": days, "rows": rows, "locations": load_locations(st, ctx).await? }), None))
            }
            "create_stock_transfer" => {
                let mut lines = Vec::new();
                for l in input["lines"].as_array().into_iter().flatten() {
                    let item = items::find_item(st, ctx, l["item"].as_str().unwrap_or_default()).await?;
                    let quantity = match &l["quantity"] {
                        Value::Number(n) => n.to_string(),
                        v => v.as_str().unwrap_or_default().to_string(),
                    };
                    let quantity =
                        quantity.parse().map_err(|_| AppError::field("lines.quantity", "invalid_decimal"))?;
                    lines.push(TransferLine { item_id: item.id, quantity, ..Default::default() });
                }
                let input = TransferInput {
                    from_location_id: find_location(st, ctx, &s("from").unwrap_or_default()).await?,
                    to_location_id: find_location(st, ctx, &s("to").unwrap_or_default()).await?,
                    lines,
                    notes: s("notes"),
                    fta_reference: None,
                };
                let t = create_transfer(st, ctx, input).await?;
                let card = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: format!("Draft transfer {} ({} lines)", t.number, t.doc.input.lines.len()),
                    link: Some(format!("/c/{}/inventory?tab=transfers&open={}", ctx.id, t.id)),
                };
                Ok((t.to_json(), Some(card)))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::{ItemData, ReorderRule};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn loc(main: bool, archived: bool) -> Location {
        Location {
            id: Uuid::now_v7(),
            main,
            data: LocationData { archived, ..Default::default() },
            updated_at: String::new(),
        }
    }

    #[test]
    fn default_location_order() {
        let (main, shop, closed) = (loc(true, false), loc(false, false), loc(false, true));
        let list = vec![main.clone(), shop.clone(), closed.clone()];
        let user = Uuid::now_v7();
        let none = Settings::default();
        assert_eq!(resolve(&list, &none, user, None).unwrap(), main.id, "the main location by default");
        let company = Settings { default_location_id: Some(shop.id), ..Default::default() };
        assert_eq!(resolve(&list, &company, user, None).unwrap(), shop.id);
        let mut member = company.clone();
        member.member_locations.insert(user, closed.id);
        assert_eq!(resolve(&list, &member, user, None).unwrap(), shop.id, "an archived default is skipped");
        member.member_locations.insert(user, main.id);
        assert_eq!(resolve(&list, &member, user, None).unwrap(), main.id, "the member's default wins");
        assert_eq!(resolve(&list, &none, user, Some(shop.id)).unwrap(), shop.id, "a register passes its own");
        assert!(resolve(&list, &none, user, Some(closed.id)).is_err());
        assert!(resolve(&list, &none, user, Some(Uuid::now_v7())).is_err());
    }

    #[test]
    fn split_adds_up_to_the_item_value() {
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let val = Valuation {
            on_hand: d("10"),
            average: d("3.3333"),
            value: d("33.33"),
            locations: [(a, d("3")), (b, d("6")), (c, d("0"))].into(),
            ..Default::default()
        };
        let parts = split(&val);
        assert_eq!(parts.iter().map(|p| p.2).sum::<Decimal>(), d("33.33"));
        assert_eq!(parts.len(), 3, "a, b and one unit in transit; empty c is left out");
        assert_eq!(parts[0], (Some(a), d("3"), d("10.00")));
        assert_eq!(parts[1], (Some(b), d("6"), d("20.00")), "the largest part takes the rounding rest");
        assert_eq!(parts[2], (None, d("1"), d("3.33")));
    }

    #[test]
    fn reorder_uses_ninety_days_and_open_orders() {
        let location = Uuid::now_v7();
        let mut item = Item {
            id: Uuid::now_v7(),
            created_at: String::new(),
            updated_at: String::new(),
            data: ItemData {
                track_stock: true,
                reorder_level: Some(d("100")),
                supplier: Some(Supplier { lead_time_days: Some(45), ..Default::default() }),
                ..Default::default()
            },
        };
        let today = invoices::today();
        let event = |age, kind, quantity| Event {
            date: today - time::Duration::days(age),
            kind,
            quantity: d(quantity),
            unit_cost: None,
            written_to: None,
            location,
            source_id: Uuid::now_v7(),
            reference: String::new(),
            expense_linked: false,
            produced: false,
            lots: vec![],
            transfer_order: None,
            receipt: None,
            dims: Default::default(),
        };
        let mut events = vec![event(90, EventKind::Sale, "-1"), event(1, EventKind::Transfer, "-500")];
        let run = |item: &Item, events: Vec<Event>, ordered: &str| {
            let mut val = items::value(events, d("1"));
            val.on_hand = d("300");
            suggestions(
                std::slice::from_ref(item),
                &[(item.id, val)].into(),
                &[((item.id, location), d(ordered))].into(),
                &HashMap::new(),
            )
        };
        assert!(run(&item, events.clone(), "0").is_empty());
        events.extend([event(89, EventKind::Sale, "-800"), event(0, EventKind::Adjustment, "-100")]);
        for (incoming, qty) in [("0", "150"), ("100", "50"), ("149", "1")] {
            let list = run(&item, events.clone(), incoming);
            assert_eq!((list[0].quantity, list[0].daily_demand), (d(qty), Some(d("10"))));
            if incoming == "0" {
                assert_eq!(list[0].order_by, Some((today - time::Duration::days(15)).to_string()));
            }
        }
        assert!(run(&item, events.clone(), "150").is_empty());
        item.data.lead_time_days = Some(30);
        assert!(run(&item, events.clone(), "0").is_empty());
        item.data.safety_days = Some(1);
        assert_eq!(run(&item, events, "0")[0].quantity, d("10"));
    }

    #[test]
    fn reorder_suggestions_count_open_orders() {
        let (shop, store) = (Uuid::now_v7(), Uuid::now_v7());
        let item = |rules: Vec<ReorderRule>, level: Option<&str>| Item {
            id: Uuid::now_v7(),
            data: ItemData {
                name: "Paper".into(),
                item_type: "G".into(),
                track_stock: true,
                cost: Some(d("12.5")),
                reorder_level: level.map(d),
                reorder: rules,
                ..Default::default()
            },
            created_at: String::new(),
            updated_at: String::new(),
        };
        let overall = item(vec![], Some("10"));
        let per = item(
            vec![
                ReorderRule { location_id: shop, level: d("5"), quantity: Some(d("20")) },
                ReorderRule { location_id: store, level: d("5"), quantity: None },
            ],
            Some("1000"),
        );
        let val = |locs: Vec<(Uuid, &str)>| Valuation {
            on_hand: locs.iter().map(|(_, q)| d(q)).sum(),
            average: d("11"),
            locations: locs.into_iter().map(|(l, q)| (l, d(q))).collect(),
            ..Default::default()
        };
        let vals: HashMap<Uuid, Valuation> =
            [(overall.id, val(vec![(shop, "4"), (store, "4")])), (per.id, val(vec![(shop, "2"), (store, "4")]))].into();
        let orders: HashMap<(Uuid, Uuid), Decimal> = [((per.id, store), d("3"))].into();
        let none = HashMap::new();
        let list = suggestions(&[overall.clone(), per.clone()], &vals, &orders, &none);
        assert_eq!(list.len(), 3);
        // Overall: 8 ≤ 10, order the level (10) since nothing is on order.
        assert_eq!((list[0].location_id, list[0].on_hand, list[0].quantity), (None, d("8"), d("10")));
        assert_eq!(list[0].unit_cost, d("12.5"));
        // Shop: 2 ≤ 5, the rule's 20.
        assert_eq!((list[1].location_id, list[1].quantity), (Some(shop), d("20")));
        // Store: 4 ≤ 5 with 3 on order: covered, nothing to order.
        assert_eq!((list[2].on_order, list[2].quantity), (d("3"), d("0")));
        // 12 on hand are above the level of 10; with 4 of them promised to customers, 8 are not.
        let vals: HashMap<Uuid, Valuation> =
            [(overall.id, val(vec![(shop, "12")])), (per.id, val(vec![(shop, "9"), (store, "9")]))].into();
        let catalogue = [overall.clone(), per.clone()];
        assert!(suggestions(&catalogue, &vals, &none, &none).is_empty());
        let held = [((overall.id, shop), d("4")), ((per.id, store), d("6"))].into();
        let list = suggestions(&catalogue, &vals, &none, &held);
        assert_eq!((list[0].on_hand, list[0].reserved, list[0].quantity), (d("12"), d("4"), d("10")));
        // The other item's orders ship from the store: 9 - 6 = 3 there, the shop keeps its 9.
        assert_eq!((list.len(), list[1].location_id, list[1].quantity), (2, Some(store), d("5")));
    }
}
