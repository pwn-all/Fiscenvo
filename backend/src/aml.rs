//! Opt-in AML thresholds for designated non-financial businesses (DPMS and real-estate brokers).
//!
//! A dealer reports cash of AED 55,000 or more, and a company's bank transfer of that much from or to another country or
//! through an exchange house; a broker reports cash and virtual assets. Linked movements of the same customer or supplier
//! inside the window (30 days unless the company sets another) add up and open one case. A card or cheque
//! payment never does. Circular 08/AML/2021, Circular 05/2022, Cabinet Resolution 134/2025 Art. 3 and
//! Decree-Law 10/2025. The profile is the gate, and only movements on or after `enabled_on` count, so
//! history already in the books does not become a case. The server does not submit to goAML.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::{self, CustomerData};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

/// AED 55,000 exactly. 54,999 is under it.
pub fn threshold() -> Decimal {
    Decimal::from(55_000)
}

const DUE_DAYS: i64 = 14;

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub contact_id: Option<Uuid>,
    pub amount: Decimal,
    /// cash, cheque, wire, card, virtual_asset.
    pub method: String,
    pub source_kind: String,
    pub source_id: Uuid,
    pub on: Date,
    /// business or government, as opposed to an individual; a customer's or supplier's own record comes first.
    pub entity: bool,
    /// The party is outside the UAE; its own record comes first here too.
    pub foreign: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct SettingsData {
    mlro: Option<String>,
}

struct Settings {
    profile: String,
    window_days: i32,
    enabled_on: Option<Date>,
    data: SettingsData,
}

impl Settings {
    fn window(&self) -> Duration {
        Duration::days(i64::from(self.window_days))
    }

    fn report(&self) -> &'static str {
        if self.profile == "broker" { "rear" } else { "dpmsr" }
    }
}

async fn settings(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Settings> {
    let row = sqlx::query("SELECT profile, window_days, enabled_on, data FROM aml_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(db)
        .await?;
    Ok(match row {
        Some(r) => Settings {
            profile: r.get("profile"),
            window_days: r.get("window_days"),
            enabled_on: r.get("enabled_on"),
            data: open_doc(&ctx.dek, "aml_settings", ctx.id, r.get::<Vec<u8>, _>("data").as_slice())?,
        },
        None => Settings { profile: "none".into(), window_days: 30, enabled_on: None, data: SettingsData::default() },
    })
}

/// The method a payment form uses (on invoices its UNTDID 4461 code), as the detector names it.
pub fn money_method(m: &str) -> String {
    match m {
        "cash" | "10" => "cash",
        "cheque" | "check" | "20" | "21" => "cheque",
        "card" | "48" | "54" | "55" => "card",
        "bank_transfer" | "transfer" | "wire" | "30" => "wire",
        "virtual_asset" => "virtual_asset",
        // A receipt an employee paid out of pocket (`claims`) does not say how: it counts as cash.
        "employee" => "cash",
        other => other,
    }
    .into()
}

/// Whether this movement counts for the profile. A card never does. A cheque counts as cash.
/// A dealer's bank transfer with a company inside the UAE. It is listed (`transfers`), and counts once somebody says that
/// its account is abroad or that it went through an exchange house (`count_transfer`): then it is [`ABROAD`].
const LOCAL: &str = "wire_local";
const ABROAD: &str = "wire_abroad";

pub fn counts(profile: &str, entity: bool, foreign: bool, method: &str) -> bool {
    match profile {
        "dpms" => method == "cash" || (method == "wire" && entity && foreign),
        "broker" => matches!(method, "cash" | "virtual_asset"),
        _ => false,
    }
}

fn has_cdd(c: &CustomerData) -> bool {
    let Some(cdd) = &c.cdd else { return false };
    if c.kind == "individual" {
        cdd.id_number.as_deref().is_some_and(|s| !s.trim().is_empty())
    } else {
        cdd.trade_licence.as_deref().is_some_and(|s| !s.trim().is_empty())
    }
}

/// The other party of a movement.
struct Party {
    entity: bool,
    foreign: bool,
    /// Identified under due diligence; a supplier's identification is not kept here.
    cdd: bool,
}

fn foreign(country: &str) -> bool {
    !country.is_empty() && country != "AE"
}

/// `None` for no customer: a supplier, or none named.
async fn customer(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<Option<Party>> {
    let Some(id) = id else { return Ok(None) };
    let sealed: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT data FROM customers WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(db)
            .await?;
    let Some(sealed) = sealed else { return Ok(None) };
    let c: CustomerData = open_doc(&ctx.dek, "customers", id, &sealed)?;
    Ok(Some(Party { entity: c.kind != "individual", foreign: foreign(&c.address.country), cdd: has_cdd(&c) }))
}

/// Who a supplier is: (an individual, outside the UAE). `None` when the contact is no supplier on file.
async fn supplier(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
) -> AppResult<Option<(bool, bool)>> {
    let sealed: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM suppliers WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(db)
        .await?;
    let open = |s: Vec<u8>| open_doc::<crate::suppliers::SupplierData>(&ctx.dek, "suppliers", id?, &s).ok();
    Ok(sealed.and_then(open).map(|s| (s.individual(), foreign(&s.country))))
}

/// Whether a company's transfers matter: the supplier page then asks what a supplier is.
pub(crate) async fn counts_wires(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(counts(&settings(&st.db, ctx).await?.profile, true, true, "wire"))
}

/// A purchase (a bill or its payment): recorded and linked, never refused here, since the seller's identification
/// is not kept in the app.
fn purchase(ev: &Event) -> bool {
    ev.source_kind.starts_with("expense")
}

/// The cash from which `before_save` refuses a sale to nobody named, so a till without the network refuses it before the
/// receipt is printed; `None` when the company's profile does not look at cash.
pub async fn walk_in_cash_limit(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Decimal>> {
    let s = settings(&st.db, ctx).await?;
    let on = s.enabled_on.is_none_or(|d| d <= crate::invoices::today());
    Ok((on && counts(&s.profile, false, false, "cash")).then(threshold))
}

fn needs_identification() -> AppError {
    AppError::conflict(
        "cdd_required",
        "AED 55,000 or more, in one payment or in several that are linked, needs the customer's identification before it can \
         be saved",
    )
}

/// [`after_save`] of money `before_save` let through: with what was recorded meanwhile, or comes with it from one bank
/// line, it can reach the threshold after all, and an unidentified customer's is refused then.
pub(crate) async fn after_checked(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ev: &Event) -> AppResult<()> {
    after_save(&mut *tx, ctx, ev).await?;
    if customer(&mut *tx, ctx, ev.contact_id).await?.is_none_or(|p| p.cdd) {
        return Ok(());
    }
    let in_case: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM aml_events WHERE company_id = $1 AND source_kind = $2 AND source_id = $3 \
         AND case_id IS NOT NULL)",
    )
    .bind(ctx.id)
    .bind(&ev.source_kind)
    .bind(ev.source_id)
    .fetch_one(tx)
    .await?;
    if in_case { Err(needs_identification()) } else { Ok(()) }
}

/// Refuses a sale's movement that reaches the threshold, alone or with the customer's linked ones, when the customer has no
/// due-diligence record, or when no customer is named (the walk-in customer, whose movements are linked to nothing).
/// Under the threshold, a purchase, and anything the profile ignores, is saved.
pub async fn before_save(st: &AppState, ctx: &CompanyCtx, ev: &Event) -> AppResult<()> {
    before_all(st, ctx, ev, std::slice::from_ref(ev)).await
}

/// [`before_save`] of `ev`, one of the movements `with` it that are saved together (the parts of a deal).
pub(crate) async fn before_all(st: &AppState, ctx: &CompanyCtx, ev: &Event, with: &[Event]) -> AppResult<()> {
    let s = settings(&st.db, ctx).await?;
    if s.profile == "none" || s.enabled_on.is_some_and(|d| ev.on < d) || purchase(ev) {
        return Ok(());
    }
    let found = customer(&st.db, ctx, ev.contact_id).await?;
    let (entity, foreign) = found.as_ref().map_or((ev.entity, ev.foreign), |p| (p.entity, p.foreign));
    if ev.amount <= Decimal::ZERO
        || !counts(&s.profile, entity, foreign, &ev.method)
        || found.as_ref().is_some_and(|p| p.cdd)
    {
        return Ok(());
    }
    let mut moves = match ev.contact_id.filter(|_| found.is_some()) {
        Some(contact) => around(&st.db, ctx, contact, (ev.on, s.window())).await?,
        None => Vec::new(),
    };
    moves.retain(|m| m.0 != ev.source_id);
    let with = with.iter().filter(|x| x.contact_id == ev.contact_id && counts(&s.profile, entity, foreign, &x.method));
    let moves: Vec<_> = moves.into_iter().map(|m| (m.1, m.2)).chain(with.map(|x| (x.on, x.amount))).collect();
    if reached(&moves, ev.on, s.window()).is_some() {
        return Err(needs_identification());
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Amount {
    amount: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct CaseData {
    evidence: Vec<String>,
    sources: Vec<String>,
    /// Why it is not reported, as a member typed it each time the case was closed so (`not_reportable`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reasons: Vec<String>,
    /// End of a relationship or completion of an occasional transaction.
    ended_on: Option<String>,
    /// Latest account closure, completed inspection or investigation, or final judgment.
    last_action_on: Option<String>,
    on_hold: bool,
}

/// Serialize even the first two receipts, when there is no case row to lock yet.
async fn lock_group(tx: &mut sqlx::PgConnection, company: Uuid, contact: Uuid, report: &str) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('aml:' || $1, 0))")
        .bind(format!("{company}:{contact}:{report}"))
        .execute(tx)
        .await?;
    Ok(())
}

/// Stores the movement (its AED value) and opens or joins one case when the linked window reaches the threshold:
/// the same contact's counted movements within `window_days`. A movement without a contact is never linked to
/// another. The same source is stored once; saved again while in no case, it takes the new amount, day and contact, or
/// goes when it moved nothing, or nothing that counts (a card, a profile that is off). In the transaction that saves the
/// movement itself, so neither stands without the other.
pub async fn after_save(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, ev: &Event) -> AppResult<()> {
    let s = settings(&mut *tx, ctx).await?;
    let (entity, foreign) = match customer(&mut *tx, ctx, ev.contact_id).await? {
        Some(p) => (p.entity, p.foreign),
        None => match supplier(&mut *tx, ctx, ev.contact_id).await? {
            Some((individual, foreign)) => (ev.entity && !individual, foreign),
            None => (ev.entity, ev.foreign),
        },
    };
    let local = s.profile == "dpms" && entity && !foreign && ev.method == "wire";
    let counted = local || counts(&s.profile, entity, foreign, &ev.method);
    if ev.amount <= Decimal::ZERO || s.enabled_on.is_some_and(|d| ev.on < d) || !counted {
        sqlx::query(
            "DELETE FROM aml_events WHERE company_id = $1 AND source_kind = $2 AND source_id = $3 AND case_id IS NULL",
        )
        .bind(ctx.id)
        .bind(&ev.source_kind)
        .bind(ev.source_id)
        .execute(tx)
        .await?;
        return Ok(());
    }
    let method = if local { LOCAL } else { ev.method.as_str() };
    if let Some(contact) = ev.contact_id {
        lock_group(tx, ctx.id, contact, s.report()).await?;
    }
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO aml_events (id, company_id, contact_id, occurred_on, method, source_kind, source_id, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (company_id, source_kind, source_id) DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ev.contact_id)
    .bind(ev.on)
    .bind(method)
    .bind(&ev.source_kind)
    .bind(ev.source_id)
    .bind(seal_doc(&ctx.dek, "aml_events", id, &Amount { amount: ev.amount }))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let (id, on, local) = if inserted == 1 {
        (id, ev.on, local)
    } else {
        let Some(existing) = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM aml_events WHERE company_id = $1 AND source_kind = $2 AND source_id = $3 AND case_id IS NULL FOR UPDATE",
        )
        .bind(ctx.id)
        .bind(&ev.source_kind)
        .bind(ev.source_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(()); // already in a case
        };
        // A deal names no day of its money: its movement stays on the day it was first entered. What somebody said of a
        // transfer stays said.
        let (on, method): (Date, String) = sqlx::query_as(
            "UPDATE aml_events SET contact_id = $2, data = $4, \
             method = CASE WHEN method = 'wire_abroad' AND $3 = 'wire_local' THEN method ELSE $3 END, \
             occurred_on = CASE WHEN source_kind LIKE 'deal%' THEN occurred_on ELSE $5 END WHERE id = $1 \
             RETURNING occurred_on, method",
        )
        .bind(existing)
        .bind(ev.contact_id)
        .bind(method)
        .bind(seal_doc(&ctx.dek, "aml_events", existing, &Amount { amount: ev.amount }))
        .bind(ev.on)
        .fetch_one(&mut *tx)
        .await?;
        (existing, on, method == LOCAL)
    };
    if !local {
        link(tx, ctx, &s, ev.contact_id, (id, on, ev.amount)).await?;
    }
    Ok(())
}

/// The first and the last window holding a movement of `on` that reach the threshold: each ends on it or on a later one of
/// `moves` (a movement recorded late completes the windows of those dated after it).
fn reached(moves: &[(Date, Decimal)], on: Date, window: Duration) -> Option<(Date, Date)> {
    let mut ends: Vec<Date> = moves.iter().map(|m| m.0).filter(|d| *d >= on && *d <= on + window).collect();
    ends.sort();
    ends.retain(|t| {
        moves.iter().filter(|(d, _)| *d >= *t - window && d <= t).map(|m| m.1).sum::<Decimal>() >= threshold()
    });
    ends.first().copied().zip(ends.last().copied())
}

/// The contact's stored movements that count, by their source, with their day and amount: those a window holding `on` may
/// hold.
async fn around(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    contact: Uuid,
    (on, window): (Date, Duration),
) -> AppResult<Vec<(Uuid, Date, Decimal)>> {
    let rows = sqlx::query(
        "SELECT id, source_id, occurred_on, data FROM aml_events WHERE company_id = $1 AND contact_id = $2 \
         AND occurred_on >= $3 AND occurred_on <= $4 AND method NOT IN ('wire_local', 'cheque') \
         AND NOT EXISTS (SELECT 1 FROM aml_cases c WHERE c.id = case_id AND c.status = 'not_reportable')",
    )
    .bind(ctx.id)
    .bind(contact)
    .bind(on - window)
    .bind(on + window)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            let a: Amount = open_doc(&ctx.dek, "aml_events", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok((r.get("source_id"), r.get("occurred_on"), a.amount))
        })
        .collect()
}

/// Adds a stored movement to the contact's others that count: a window that reaches the threshold opens a case, or its
/// movements join the open one. The case, if any.
async fn link(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    s: &Settings,
    contact_id: Option<Uuid>,
    (id, on, amount): (Uuid, Date, Decimal),
) -> AppResult<Option<Uuid>> {
    let (window, report) = (s.window(), s.report());
    let reached = match contact_id {
        None => (amount >= threshold()).then_some((on, on)),
        Some(contact) => {
            let moves = around(&mut *tx, ctx, contact, (on, window)).await?;
            reached(&moves.into_iter().map(|m| (m.1, m.2)).collect::<Vec<_>>(), on, window)
        }
    };
    let Some((end, last)) = reached else { return Ok(None) };
    let due = end + Duration::days(DUE_DAYS);
    let open: Option<Uuid> = match contact_id {
        None => None,
        Some(contact) => {
            sqlx::query_scalar(
                "SELECT id FROM aml_cases WHERE company_id = $1 AND contact_id = $2 AND report_kind = $3 \
                 AND status = 'open' ORDER BY created_at LIMIT 1 FOR UPDATE",
            )
            .bind(ctx.id)
            .bind(contact)
            .bind(report)
            .fetch_optional(&mut *tx)
            .await?
        }
    };
    let case_id = match open {
        Some(id) => {
            // Recorded late, it can show that the threshold was reached before the movement that opened the case.
            sqlx::query("UPDATE aml_cases SET due_on = least(due_on, $2) WHERE id = $1")
                .bind(id)
                .bind(due)
                .execute(&mut *tx)
                .await?;
            id
        }
        None => {
            let cid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO aml_cases (id, company_id, contact_id, report_kind, due_on, data) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(cid)
            .bind(ctx.id)
            .bind(contact_id)
            .bind(report)
            .bind(due)
            .bind(seal_doc(&ctx.dek, "aml_cases", cid, &CaseData::default()))
            .execute(&mut *tx)
            .await?;
            ctx.audit_tx(tx, "aml.case_opened", json!({ "case_id": cid, "report": report })).await?;
            cid
        }
    };
    // The linked movements of those windows join the case with this one.
    sqlx::query(
        "UPDATE aml_events SET case_id = $2 WHERE company_id = $1 AND case_id IS NULL AND (id = $3 OR (contact_id = $4 \
         AND occurred_on >= $5 AND occurred_on <= $6 AND method NOT IN ('wire_local', 'cheque')))",
    )
    .bind(ctx.id)
    .bind(case_id)
    .bind(id)
    .bind(contact_id)
    .bind(end - window)
    .bind(last)
    .execute(&mut *tx)
    .await?;
    Ok(Some(case_id))
}

/// A dealer's bank transfers with companies inside the UAE of the last three months that reach the threshold within the
/// window, with what else counts there. One between two banks of the UAE is not reported; whether its account is abroad or
/// it went through an exchange house the app cannot see.
async fn transfers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Viewer)?;
    ctx.need(crate::access::Area::Aml, false)?;
    let window = settings(&st.db, &ctx).await?.window();
    let since = crate::invoices::today() - Duration::days(92);
    let rows = sqlx::query(
        "SELECT id, contact_id, occurred_on, data, method = $2 AND case_id IS NULL AND occurred_on > $3 AS asked \
         FROM aml_events WHERE company_id = $1 AND method <> 'cheque' AND occurred_on > $4 AND NOT EXISTS \
         (SELECT 1 FROM aml_cases c WHERE c.id = case_id AND c.status = 'not_reportable') \
         ORDER BY occurred_on DESC, id DESC",
    )
    .bind(ctx.id)
    .bind(LOCAL)
    .bind(since)
    .bind(since - window)
    .fetch_all(&st.db)
    .await?;
    let mut all: Vec<(Uuid, Option<Uuid>, Date, Decimal)> = Vec::with_capacity(rows.len());
    let mut asked = std::collections::HashSet::new();
    for r in &rows {
        let id: Uuid = r.get("id");
        let a: Amount = open_doc(&ctx.dek, "aml_events", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        all.push((id, r.get("contact_id"), r.get("occurred_on"), a.amount));
        if r.get("asked") {
            asked.insert(id);
        }
    }
    let large = |x: &&(Uuid, Option<Uuid>, Date, Decimal)| match x.1 {
        None => x.3 >= threshold(),
        Some(_) => {
            let same: Vec<(Date, Decimal)> = all.iter().filter(|y| y.1 == x.1).map(|y| (y.2, y.3)).collect();
            reached(&same, x.2, window).is_some()
        }
    };
    let names = names(&st, &ctx).await?;
    let row = |x: &(Uuid, Option<Uuid>, Date, Decimal)| json!({ "id": x.0, "name": x.1.and_then(|c| names.get(&c)), "date": x.2.to_string(), "amount": x.3 });
    Ok(Json(all.iter().filter(|x| asked.contains(&x.0)).filter(large).map(row).collect()))
}

/// Somebody says that a transfer's account is abroad or that it went through an exchange house: it counts like cash.
async fn count_transfer(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    ctx.need(crate::access::Area::Aml, true)?;
    let mut tx = ctx.begin(&st.db).await?;
    let s = settings(&mut *tx, &ctx).await?;
    let contact: Option<Uuid> =
        sqlx::query_scalar("SELECT contact_id FROM aml_events WHERE id = $1 AND company_id = $2 AND method = $3")
            .bind(id)
            .bind(ctx.id)
            .bind(LOCAL)
            .fetch_optional(&mut *tx)
            .await?
            .filter(|_| s.profile == "dpms")
            .ok_or_else(AppError::not_found)?;
    if let Some(contact) = contact {
        lock_group(&mut tx, ctx.id, contact, s.report()).await?;
    }
    let row = sqlx::query(
        "UPDATE aml_events SET method = $2 WHERE id = $1 AND method = $3 AND case_id IS NULL RETURNING occurred_on, data",
    )
    .bind(id)
    .bind(ABROAD)
    .bind(LOCAL)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let a: Amount = open_doc(&ctx.dek, "aml_events", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    let case = link(&mut tx, &ctx, &s, contact, (id, row.get("occurred_on"), a.amount)).await?;
    ctx.audit_tx(&mut tx, "aml.transfer_counted", json!({ "movement_id": id, "case_id": case })).await?;
    tx.commit().await?;
    Ok(Json(json!({ "case_id": case })))
}

/// A payment removed or replaced before it joined a case is no longer a movement.
pub async fn forget(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, source_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM aml_events WHERE company_id = $1 AND source_id = $2 AND case_id IS NULL")
        .bind(ctx.id)
        .bind(source_id)
        .execute(tx)
        .await?;
    Ok(())
}

/// The movement of a record entered again as its corrected copy is the copy's.
pub async fn follow(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, from: Uuid, to: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE aml_events SET source_id = $3 WHERE company_id = $1 AND source_id = $2")
        .bind(ctx.id)
        .bind(from)
        .bind(to)
        .execute(tx)
        .await?;
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    profile: String,
    window_days: Option<i32>,
    enabled_on: Option<String>,
    mlro: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    ctx.need(crate::access::Area::Aml, true)?;
    let profile = req.profile.trim().to_string();
    let mut e = Errors::default();
    if !matches!(profile.as_str(), "none" | "dpms" | "broker") {
        e.add("profile", "invalid");
    }
    let window = req.window_days.unwrap_or(30);
    if !(1..=365).contains(&window) {
        e.add("window_days", "invalid");
    }
    // Unsaid, the day it was first turned on stays (or today).
    let enabled = match req.enabled_on.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => v::parse_date(s).ok_or_else(|| AppError::field("enabled_on", "invalid_date"))?,
        None => settings(&st.db, &ctx).await?.enabled_on.unwrap_or_else(crate::invoices::today),
    };
    let mlro = req.mlro.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    e.opt_text("mlro", &mlro, 200);
    e.finish()?;
    let data = SettingsData { mlro };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO aml_settings (company_id, profile, window_days, enabled_on, data) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (company_id) DO UPDATE SET profile = EXCLUDED.profile, window_days = EXCLUDED.window_days, \
         enabled_on = EXCLUDED.enabled_on, data = EXCLUDED.data",
    )
    .bind(ctx.id)
    .bind(&profile)
    .bind(window)
    .bind(enabled)
    .bind(seal_doc(&ctx.dek, "aml_settings", ctx.id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "aml.settings", json!({ "profile": profile })).await;
    Ok(Json(json!({ "profile": profile, "window_days": window, "enabled_on": enabled.to_string() })))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    ctx.need(crate::access::Area::Aml, false)?;
    let s = settings(&st.db, &ctx).await?;
    Ok(Json(json!({
        "profile": s.profile, "window_days": s.window_days,
        "enabled_on": s.enabled_on.map(|d| d.to_string()), "mlro": s.data.mlro,
    })))
}

/// What customers and suppliers are called.
async fn names(st: &AppState, ctx: &CompanyCtx) -> AppResult<BTreeMap<Uuid, String>> {
    let mut names: BTreeMap<Uuid, String> =
        customers::load_all(&st.db, ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect();
    names.extend(crate::suppliers::load_all(st, ctx).await?.into_iter().map(|p| (p.id, p.data.name)));
    Ok(names)
}

async fn list_cases(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Viewer)?;
    ctx.need(crate::access::Area::Aml, false)?;
    let rows = sqlx::query(
        "SELECT id, contact_id, report_kind, status, due_on, goaml_ref, created_at, data FROM aml_cases \
         WHERE company_id = $1 ORDER BY created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let names = names(&st, &ctx).await?;
    Ok(Json(
        rows.iter()
            .map(|r| -> AppResult<Value> {
                let contact = r.get::<Option<Uuid>, _>("contact_id");
                let data:CaseData=open_doc(&ctx.dek,"aml_cases",r.get("id"),r.get::<&[u8],_>("data"))?;
                Ok(json!({
                    "id": r.get::<Uuid, _>("id"), "contact_id": contact, "name": contact.and_then(|c| names.get(&c)),
                    "report_kind": r.get::<String, _>("report_kind"), "status": r.get::<String, _>("status"),
                    "due_on": r.get::<Date, _>("due_on").to_string(), "goaml_ref": r.get::<Option<String>, _>("goaml_ref"),
                    "created_at": rfc3339(r.get("created_at")),
                    "ended_on":data.ended_on, "last_action_on":data.last_action_on, "on_hold":data.on_hold,
                    "reason": data.reasons.last().filter(|_| r.get::<&str, _>("status") == "not_reportable"),
                }))
            })
            .collect::<AppResult<Vec<_>>>()?,
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CaseIn {
    status: Option<String>,
    goaml_ref: Option<String>,
    evidence: Option<String>,
    /// Required with `status: not_reportable`.
    reason: Option<String>,
    ended_on: Option<String>,
    last_action_on: Option<String>,
    on_hold: Option<bool>,
}

/// A case that is decided: reported, or not reportable.
fn closed(status: &str) -> bool {
    matches!(status, "filed" | "not_reportable")
}

async fn update_case(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Patch(req, cleared): v::Patch<CaseIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    ctx.need(crate::access::Area::Aml, true)?;
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query("SELECT report_kind, contact_id, status, due_on, data FROM aml_cases WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id).bind(ctx.id).fetch_optional(&mut *tx).await?.ok_or_else(AppError::not_found)?;
    let report: String = row.get("report_kind");
    let due: Date = row.get("due_on");
    let mut status: String = row.get("status");
    let mut data: CaseData = open_doc(&ctx.dek, "aml_cases", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    let goaml_ref = req.goaml_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let mut e = Errors::default();
    e.opt_text("evidence", &req.evidence, 2000);
    e.opt_text("goaml_ref", &goaml_ref, 100);
    if req.evidence.is_some() && data.evidence.len() >= 100 {
        e.add("evidence", "too_many");
    }
    e.finish()?;
    if let Some(ev) = req.evidence.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        data.evidence.push(ev.to_string());
    }
    if let Some(s) = req.status.as_deref() {
        if !matches!(s, "open" | "filed" | "cannot_complete" | "not_reportable") {
            return Err(AppError::field("status", "invalid"));
        }
        let reason = req.reason.as_deref().map(str::trim).unwrap_or_default();
        if s == "not_reportable" {
            let mut e = Errors::default();
            e.text("reason", reason, 3, 2000);
            e.finish()?;
        }
        if s == "not_reportable" {
            data.reasons.push(reason.to_string());
        }
        if s == "filed" && data.evidence.is_empty() {
            return Err(AppError::conflict("evidence_required", "A filed report needs its evidence"));
        }
        if s == "open"
            && status != "open"
            && let Some(contact) = row.get::<Option<Uuid>, _>("contact_id")
        {
            lock_group(&mut tx, ctx.id, contact, &report).await?;
            let other: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM aml_cases WHERE company_id=$1 AND contact_id=$2 AND report_kind=$3 AND status='open')"
            ).bind(ctx.id).bind(contact).bind(&report).fetch_one(&mut *tx).await?;
            if other {
                return Err(AppError::conflict("case_open", "Another case is open for this contact and report"));
            }
        }
        status = s.to_string();
    }
    if !closed(&status) && req.ended_on.is_some() {
        return Err(AppError::field("ended_on", "invalid"));
    }
    let mut retention_changed = false;
    for (field, input, saved) in [
        ("ended_on", req.ended_on, &mut data.ended_on),
        ("last_action_on", req.last_action_on, &mut data.last_action_on),
    ] {
        if input.is_some() || cleared.iter().any(|k| k == field) {
            ctx.require(Role::Admin)?;
            if let Some(raw) = &input {
                let date = v::parse_date(raw).ok_or_else(|| AppError::field(field, "invalid_date"))?;
                if date > crate::invoices::today() {
                    return Err(AppError::field(field, "out_of_range"));
                }
            }
            *saved = input;
            retention_changed = true;
        }
    }
    if let Some(hold) = req.on_hold {
        ctx.require(Role::Admin)?;
        data.on_hold = hold;
        retention_changed = true;
    }
    // Re-opening a report never reuses a previous end of relationship.
    if !closed(&status) {
        data.ended_on = None;
    }
    sqlx::query(
        "UPDATE aml_cases SET status = $3, goaml_ref = COALESCE($4, goaml_ref), data = $5 WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&status)
    .bind(&goaml_ref)
    .bind(seal_doc(&ctx.dek, "aml_cases", id, &data))
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(
        &mut tx,
        "aml.case_updated",
        json!({ "case_id": id, "status": status, "retention_changed":retention_changed }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({ "id": id, "status": status, "report_kind": report, "due_on": due.to_string(), "evidence": data.evidence.len() }),
    ))
}

async fn remove_case(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    ctx.need(crate::access::Area::Aml, true)?;
    // Cabinet Resolution 134/2025 Art. 25(1)-(2). A report's filing date
    // alone says nothing about when the relationship or proceedings ended.
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query("SELECT status,created_at,data FROM aml_cases WHERE id=$1 AND company_id=$2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let data: CaseData = open_doc(&ctx.dek, "aml_cases", id, row.get::<&[u8], _>("data"))?;
    let latest: Option<Date> =
        sqlx::query_scalar("SELECT max(occurred_on) FROM aml_events WHERE company_id=$1 AND case_id=$2")
            .bind(ctx.id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let created = row.get::<OffsetDateTime, _>("created_at").to_offset(time::macros::offset!(+4)).date();
    let until = data.ended_on.as_deref().and_then(v::parse_date).and_then(|end| {
        let last = match data.last_action_on.as_deref() {
            Some(d) => v::parse_date(d)?,
            None => end,
        };
        crate::sales::add_months(end.max(last).max(created).max(latest.unwrap_or(end)), 60)
    });
    if !closed(row.get("status")) || data.on_hold || until.is_none_or(|last| crate::invoices::today() <= last) {
        return Err(AppError::conflict(
            "aml_retained",
            "This case is active, on hold or within the five-year retention period",
        ));
    }
    // The movements were kept for the case: its retention over, they go with it.
    sqlx::query("DELETE FROM aml_events WHERE company_id = $1 AND case_id = $2")
        .bind(ctx.id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM aml_cases WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "aml.case_deleted", json!({ "case_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A movement of a case with what the report asks of it: from or to whom, by which document, how and how much.
#[derive(Serialize, Default)]
struct Movement {
    source_kind: String,
    source_id: Uuid,
    date: String,
    /// "received" or "paid".
    direction: &'static str,
    name: Option<String>,
    /// The customer's identity document or trade licence, as recorded under due diligence.
    identification: Option<String>,
    /// The number of the invoice or bill, or a broker's deal, with its id.
    document: Option<String>,
    document_id: Option<Uuid>,
    /// The number of its receipt or payment voucher.
    voucher: Option<String>,
    method: String,
    currency: String,
    /// In `currency`, and in AED as it counts.
    amount: Decimal,
    amount_aed: Decimal,
}

impl Movement {
    /// Its `amount` in its document's `currency` at `rate`. A document changed since the case was opened no longer says it:
    /// then the dirhams recorded stand.
    fn worth(&mut self, currency: &str, amount: Decimal, rate: Decimal) {
        if crate::calc::round2(amount * rate) == self.amount_aed {
            (self.currency, self.amount) = (currency.into(), amount);
        }
    }
}

/// The movements of case `id`, each once, with the documents they are recorded on.
async fn movements(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Vec<Movement>> {
    let rows = sqlx::query(
        "SELECT id, contact_id, method, source_kind, source_id, occurred_on, data FROM aml_events \
         WHERE company_id = $1 AND case_id = $2 ORDER BY occurred_on, id",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let names = names(st, ctx).await?;
    let customers = crate::invoices::customer_map(st, ctx).await?;
    let identified = |contact: Option<Uuid>| {
        let c = &customers.get(&contact?)?.data;
        let cdd = c.cdd.as_ref()?;
        if c.kind == "individual" { cdd.id_number.clone() } else { cdd.trade_licence.clone() }
    };
    let (mut out, mut at) = (Vec::with_capacity(rows.len()), std::collections::HashMap::new());
    for r in &rows {
        let (source_kind, source_id): (String, Uuid) = (r.get("source_kind"), r.get("source_id"));
        if at.contains_key(&(source_kind.clone(), source_id)) {
            continue;
        }
        let a: Amount = open_doc(&ctx.dek, "aml_events", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        let contact: Option<Uuid> = r.get("contact_id");
        at.insert((source_kind.clone(), source_id), out.len());
        out.push(Movement {
            direction: if source_kind.starts_with("expense") { "paid" } else { "received" },
            source_kind,
            source_id,
            date: r.get::<Date, _>("occurred_on").to_string(),
            name: contact.and_then(|c| names.get(&c).cloned()),
            identification: identified(contact),
            method: r.get("method"),
            currency: "AED".into(),
            amount: a.amount,
            amount_aed: a.amount,
            ..Default::default()
        });
    }
    for s in crate::invoices::load_all(st, ctx).await? {
        let mut found = |kind: &str, source: Uuid, paid: Option<&crate::invoices::Payment>| {
            let Some(&i) = at.get(&(kind.to_owned(), source)) else { return };
            let m: &mut Movement = &mut out[i];
            (m.document, m.document_id) = (s.number.clone(), Some(s.id));
            m.name = m.name.take().or_else(|| s.doc.customer.as_ref().map(|c| c.data.name.clone()));
            if s.kind == "credit_note" {
                m.direction = "paid";
            }
            if let Some(p) = paid {
                m.voucher.clone_from(&p.voucher);
                m.worth(&s.doc.input.currency, p.amount, p.rate.unwrap_or_else(|| s.doc.fx()));
            }
        };
        found("pos", s.id, None);
        s.doc.payments.iter().for_each(|p| found("invoice_payment", p.id, Some(p)));
    }
    for e in crate::expenses::load_range(st, ctx, None, None).await? {
        let d = &e.data;
        let mut found = |kind: &str, source: Uuid, voucher: Option<&String>, amount: Decimal, rate: Decimal| {
            let Some(&i) = at.get(&(kind.to_owned(), source)) else { return };
            let m: &mut Movement = &mut out[i];
            (m.document, m.document_id) = (d.document_number.clone(), Some(e.id));
            m.name = m.name.take().or_else(|| Some(d.supplier_name.clone()));
            if d.credit_note {
                m.direction = "received";
            }
            m.voucher = voucher.cloned();
            m.worth(&d.currency, amount, rate);
        };
        found("expense", e.id, d.voucher.as_ref(), d.gross(), d.fx());
        for p in d.paid() {
            found("expense_payment", p.id, p.voucher.as_ref(), p.amount, p.rate.unwrap_or_else(|| d.fx()));
        }
    }
    for m in out.iter_mut().filter(|m| m.source_kind.starts_with("deal")) {
        (m.document, m.document_id) = (crate::crm::deal_name(st, ctx, m.source_id).await?, Some(m.source_id));
    }
    Ok(out)
}

async fn case_movements(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Vec<Movement>>> {
    ctx.require(Role::Viewer)?;
    ctx.need(crate::access::Area::Aml, false)?;
    Ok(Json(movements(&st, &ctx, id).await?))
}

async fn goaml(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Response> {
    use crate::pint_ae::esc;
    ctx.require(Role::Accountant)?;
    ctx.need(crate::access::Area::Aml, false)?;
    let report: String = sqlx::query_scalar("SELECT report_kind FROM aml_cases WHERE id=$1 AND company_id=$2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let mut xml = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<report type=\"{report}\"><case>{id}</case>");
    for m in movements(&st, &ctx, id).await? {
        let m = serde_json::to_value(m).expect("serialises");
        xml.push_str("<transaction");
        for (key, value) in m.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()) {
            xml.push_str(&format!(" {key}=\"{}\"", esc(value.as_str().unwrap_or_default())));
        }
        xml.push_str("/>");
    }
    xml.push_str("</report>");
    ctx.audit(&st.db, "aml.goaml_exported", json!({ "case_id": id })).await;
    Ok(crate::io::download("application/xml", format!("{report}-{id}.xml"), xml))
}

async fn pack(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Response> {
    const COLUMNS: [&str; 13] = [
        "date",
        "direction",
        "name",
        "identification",
        "document",
        "voucher",
        "method",
        "currency",
        "amount",
        "amount_aed",
        "source_kind",
        "source_id",
        "document_id",
    ];
    ctx.require(Role::Accountant)?;
    ctx.need(crate::access::Area::Aml, false)?;
    let rows = movements(&st, &ctx, id).await?;
    let cells = rows.iter().map(|m| {
        let m = json!(m);
        COLUMNS.iter().map(|c| m[*c].clone()).collect()
    });
    let csv = crate::io::csv(&COLUMNS, cells);
    ctx.audit(&st.db, "aml.pack_exported", json!({ "case_id": id, "rows": rows.len() })).await;
    Ok(crate::io::download("text/csv", format!("aml-{id}.csv"), csv))
}

/// A count only: the hourly job holds no company key and names no case.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = crate::invoices::today();
    let rows = sqlx::query(
        "SELECT id, company_id FROM aml_cases WHERE status = 'open' AND due_on <= $1 + 7 AND reminded IS NULL",
    )
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    let mut by: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for r in &rows {
        by.entry(r.get("company_id")).or_default().push(r.get("id"));
    }
    let mut sent = 0;
    for (company, ids) in by {
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'aml' IS DISTINCT FROM 'none')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let n = ids.len();
        let body = format!(
            "{n} AML case(s) are due within a week. Open Fiscenvo to review them. This message does not describe a \
             case.\n\n{n} يجب تسوية حالات مكافحة غسل الأموال (AML) في غضون أسبوع. افتح برنامج Fiscenvo لمراجعتها. لا تتضمن هذه الرسالة وصفًا لأي حالة.{}",
            crate::mail::FOOTER
        );
        let subject = "AML cases due / حالات مكافحة غسل الأموال المستحقة".to_string();
        if to.is_empty() || !crate::mail::send_later(st, to, subject, body) {
            continue;
        }
        sent += 1;
        sqlx::query("UPDATE aml_cases SET reminded = 1 WHERE id = ANY($1)").bind(&ids).execute(&st.db).await?;
        crate::audit(&st.db, Some(company), None, "aml.reminder", json!({ "cases": n }), "").await;
    }
    Ok(sent)
}

pub const ROTATED: &[crate::registry::Rotated] = &[
    crate::registry::Rotated {
        column: "aml_settings.data",
        aad: "aml_settings",
        select: "SELECT company_id AS id, data FROM aml_settings WHERE company_id = $1",
        update: "UPDATE aml_settings SET data = $2 WHERE company_id = $1",
    },
    crate::registry::Rotated {
        column: "aml_events.data",
        aad: "aml_events",
        select: "SELECT id, data FROM aml_events WHERE company_id = $1",
        update: "UPDATE aml_events SET data = $2 WHERE id = $1",
    },
    crate::registry::Rotated {
        column: "aml_cases.data",
        aad: "aml_cases",
        select: "SELECT id, data FROM aml_cases WHERE company_id = $1",
        update: "UPDATE aml_cases SET data = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/aml/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/aml/cases", get(list_cases))
        .route("/api/companies/{cid}/aml/transfers", get(transfers))
        .route("/api/companies/{cid}/aml/transfers/{id}/count", axum::routing::post(count_transfer))
        .route("/api/companies/{cid}/aml/cases/{id}", axum::routing::put(update_case).delete(remove_case))
        .route("/api/companies/{cid}/aml/cases/{id}/movements", get(case_movements))
        .route("/api/companies/{cid}/aml/cases/{id}/goaml.xml", get(goaml))
        .route("/api/companies/{cid}/aml/cases/{id}/pack", get(pack))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifty_five_thousand_is_the_line_and_a_card_never_counts() {
        let t = threshold();
        assert!(Decimal::from(54_999) < t);
        assert!(Decimal::from(55_000) >= t);
        for (profile, method, person, company, abroad) in [
            // The person inside the UAE or abroad, the company inside, the company abroad.
            ("dpms", "cash", true, true, true),
            ("dpms", "cheque", false, false, false),
            ("dpms", "card", false, false, false),
            ("dpms", "wire", false, false, true),
            ("broker", "cash", true, true, true),
            ("broker", "virtual_asset", true, true, true),
            ("broker", "cheque", false, false, false),
            ("broker", "wire", false, false, false),
            ("none", "cash", false, false, false),
        ] {
            let of = [(false, false), (false, true), (true, false), (true, true)];
            let got = of.map(|(entity, foreign)| counts(profile, entity, foreign, method));
            assert_eq!(got, [person, person, company, abroad], "{profile} {method}");
        }
        // An invoice's payment names its means by code: 10 cash, 20 cheque, 30 credit transfer, 55 debit card.
        assert_eq!(["10", "20", "30", "55"].map(money_method), ["cash", "cheque", "wire", "card"]);
    }

    #[test]
    fn the_code_of_an_invoice_payment_is_its_method() {
        let of = |code: &str| money_method(code);
        assert_eq!([of("10"), of("20"), of("54"), of("30")], ["cash", "cheque", "card", "wire"]);
    }
}
