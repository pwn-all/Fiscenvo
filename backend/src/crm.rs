//! CRM: deals on a configurable pipeline, notes and activities on customers, tasks with reminders, and
//! a customer timeline that mixes them with quotes, invoices, payments and contracts. Everything a
//! person typed is sealed with the company key. Rules: docs/CRM.md.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime, PrimitiveDateTime, UtcOffset};
use uuid::Uuid;

use crate::access::Area;
use crate::agent::ChatAction;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceInput, Line};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, contracts, customers, rfc3339, sales};

pub const NOTE_KINDS: [&str; 4] = ["note", "call", "meeting", "email"];
const STAGE_KINDS: [&str; 3] = ["open", "won", "lost"];
/// Gulf Standard Time (no daylight saving): the day a task is due, "today" and times without an offset.
pub(crate) const UAE: UtcOffset = time::macros::offset!(+4);

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Stage {
    pub id: String,
    pub name: String,
    pub probability: u8,
    /// "open", "won" or "lost".
    pub kind: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Settings {
    pub stages: Vec<Stage>,
    /// Notes and activities are visible only to their author and to admins.
    pub private_notes: bool,
}

fn default_stages() -> Vec<Stage> {
    [
        ("lead", "Lead", 10, "open"),
        ("qualified", "Qualified", 25, "open"),
        ("proposal", "Proposal", 50, "open"),
        ("negotiation", "Negotiation", 75, "open"),
        ("won", "Won", 100, "won"),
        ("lost", "Lost", 0, "lost"),
    ]
    .map(|(id, name, probability, kind)| Stage { id: id.into(), name: name.into(), probability, kind: kind.into() })
    .to_vec()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct StageChange {
    pub stage: String,
    pub at: String,
    pub by: Option<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DealData {
    pub title: String,
    pub customer_id: Option<Uuid>,
    pub value: Decimal,
    pub currency: String,
    pub expected_close: Option<String>,
    pub owner_id: Option<Uuid>,
    pub stage: String,
    /// Overrides the stage's probability.
    pub probability: Option<u8>,
    pub notes: Option<String>,
    pub quote_ids: Vec<Uuid>,
    pub invoice_ids: Vec<Uuid>,
    pub closed_at: Option<String>,
    pub history: Vec<StageChange>,
    /// Where an imported deal came from ("salesforce:deal:006…"), for traceability (docs/CRM-IMPORT.md).
    pub source: Option<String>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// A broker's property deal (docs/COMPLIANCE.md "AML"). Absent on every other deal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_price: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_cash: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_virtual_asset: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct NoteData {
    pub customer_id: Option<Uuid>,
    pub deal_id: Option<Uuid>,
    /// "note", "call", "meeting" or "email".
    pub kind: String,
    pub text: String,
    pub author_id: Option<Uuid>,
    pub author: String,
    /// Where an imported note came from ("hubspot:note:123").
    pub source: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TaskData {
    pub title: String,
    pub notes: Option<String>,
    pub customer_id: Option<Uuid>,
    pub deal_id: Option<Uuid>,
    /// Where an imported task came from ("pipedrive:task:activity:42").
    pub source: Option<String>,
    /// Made by an automation rule: the record its title may quote. Only who may read that record sees the task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<About>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct About {
    /// A key of `custom_fields::OBJECTS`.
    pub object: String,
    pub record: Uuid,
}

/// This member may read the record the task speaks of (`TaskData::about`), as for a rule's bell notice.
pub(crate) async fn may_see_task(st: &AppState, ctx: &CompanyCtx, t: &TaskData) -> AppResult<bool> {
    use crate::custom_fields as cf;
    let Some(about) = &t.about else { return Ok(true) };
    match cf::object_of(&about.object).filter(|o| cf::allowed(ctx, o, false).is_ok()) {
        Some(o) => cf::visible(st, ctx, o, about.record, false).await,
        None => Ok(false),
    }
}

struct Deal {
    id: Uuid,
    data: DealData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

struct Note {
    id: Uuid,
    data: NoteData,
    created_at: OffsetDateTime,
}

struct Task {
    id: Uuid,
    assignee_id: Option<Uuid>,
    due_date: Option<Date>,
    /// A timed task's exact moment (`due_date` is then its UAE date); `None` for a date-only task.
    due_at: Option<OffsetDateTime>,
    done: bool,
    data: TaskData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "crm_settings.data",
        aad: "crm_settings",
        select: "SELECT company_id AS id, data FROM crm_settings WHERE company_id = $1",
        update: "UPDATE crm_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "crm_deals.data",
        aad: "crm_deals",
        select: "SELECT id, data FROM crm_deals WHERE company_id = $1",
        update: "UPDATE crm_deals SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "crm_notes.data",
        aad: "crm_notes",
        select: "SELECT id, data FROM crm_notes WHERE company_id = $1",
        update: "UPDATE crm_notes SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "crm_tasks.data",
        aad: "crm_tasks",
        select: "SELECT id, data FROM crm_tasks WHERE company_id = $1",
        update: "UPDATE crm_tasks SET data = $2 WHERE id = $1",
    },
];

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let raw: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM crm_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    Ok(match raw {
        Some(d) => open_doc(&ctx.dek, "crm_settings", ctx.id, &d)?,
        None => Settings { stages: default_stages(), private_notes: false },
    })
}

async fn load_deals(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Deal>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM crm_deals WHERE company_id = $1 AND deleted_at IS NULL \
         ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Deal {
                id,
                data: open_doc(&ctx.dek, "crm_deals", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

/// What deal `id` is called (`aml::movements`); `None` once it is gone.
pub(crate) async fn deal_name(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Option<String>> {
    match load_deal(st, ctx, id).await {
        Ok(d) => Ok(Some(d.data.title)),
        Err(AppError::Api { code: "not_found", .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn load_deal(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Deal> {
    let r = sqlx::query(
        "SELECT data, created_at, updated_at FROM crm_deals WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Deal {
        id,
        data: open_doc(&ctx.dek, "crm_deals", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn deal_changed() -> AppError {
    AppError::conflict("deal_changed", "This deal changed meanwhile. Reload it and try again.")
}

async fn save_deal_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    data: &DealData,
    version: OffsetDateTime,
) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE crm_deals SET data = $3, updated_at = greatest(clock_timestamp(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL AND updated_at = $4",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "crm_deals", id, data))
    .bind(version)
    .execute(tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(deal_changed());
    }
    Ok(())
}

/// Saves `data`, an edit of `loaded`, under the deal's row lock. A document linked meanwhile is kept (only
/// `deal_document` links them, and an edit never changes the links); any other change since `loaded` was read
/// refuses the edit, so a slow writer cannot save that change away.
async fn save_edit(st: &AppState, ctx: &CompanyCtx, loaded: &Deal, data: &mut DealData) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    let (sealed, version): (Vec<u8>, OffsetDateTime) = sqlx::query_as(
        "SELECT data, updated_at FROM crm_deals WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(loaded.id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    if version != loaded.updated_at {
        let current: DealData = open_doc(&ctx.dek, "crm_deals", loaded.id, &sealed)?;
        let unlinked =
            |d: &DealData| serde_json::to_value(DealData { quote_ids: vec![], invoice_ids: vec![], ..d.clone() }).ok();
        if unlinked(&current) != unlinked(&loaded.data) {
            return Err(deal_changed());
        }
        (data.quote_ids, data.invoice_ids) = (current.quote_ids, current.invoice_ids);
    }
    save_deal_in(&mut tx, ctx, loaded.id, data, version).await?;
    deal_movements(&mut tx, ctx, loaded.id, data).await?;
    tx.commit().await?;
    Ok(())
}

async fn load_notes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Note>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at FROM crm_notes WHERE company_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Note {
                id,
                data: open_doc(&ctx.dek, "crm_notes", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: r.get("created_at"),
            })
        })
        .collect()
}

async fn load_tasks(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Task>> {
    tasks_where(st, ctx, None, None).await
}

/// Tasks this member may see (`may_see_task`), the soonest due first (on one day the timed ones, then those due any time
/// that day); only those assigned to `user`, and only open ones due by `due_by`, when given.
async fn tasks_where(
    st: &AppState,
    ctx: &CompanyCtx,
    user: Option<Uuid>,
    due_by: Option<Date>,
) -> AppResult<Vec<Task>> {
    let rows = sqlx::query(
        "SELECT id, assignee_id, due_date, due_at, done, data, created_at, updated_at FROM crm_tasks WHERE company_id = $1 \
         AND deleted_at IS NULL AND ($2::uuid IS NULL OR assignee_id = $2) \
         AND ($3::date IS NULL OR (NOT done AND due_date <= $3)) \
         ORDER BY done, due_date NULLS LAST, due_at NULLS LAST, created_at",
    )
    .bind(ctx.id)
    .bind(user)
    .bind(due_by)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: Uuid = r.get("id");
        let data: TaskData = open_doc(&ctx.dek, "crm_tasks", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        if !may_see_task(st, ctx, &data).await? {
            continue;
        }
        out.push(Task {
            id,
            assignee_id: r.get("assignee_id"),
            due_date: r.get("due_date"),
            due_at: r.get("due_at"),
            done: r.get("done"),
            data,
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        });
    }
    Ok(out)
}

/// User id → name of the owners, assignees and authors in `ids`, those who left the company too.
async fn names_of(st: &AppState, ids: Vec<Uuid>) -> AppResult<HashMap<Uuid, String>> {
    let rows = sqlx::query("SELECT id, name FROM users WHERE id = ANY($1)").bind(ids).fetch_all(&st.db).await?;
    Ok(rows.iter().map(|r| (r.get("id"), r.get("name"))).collect())
}

pub(crate) fn can_see(ctx: &CompanyCtx, s: &Settings, n: &NoteData) -> bool {
    !s.private_notes || ctx.role >= Role::Admin || n.author_id == Some(ctx.auth.user_id)
}

// ---------------------------------------------------------------------------
// Validation and output
// ---------------------------------------------------------------------------

fn check_settings(s: &Settings) -> AppResult<()> {
    let mut e = Errors::default();
    if !(2..=20).contains(&s.stages.len()) {
        e.add("stages", "invalid");
    }
    let mut seen = std::collections::HashSet::new();
    for (i, st) in s.stages.iter().enumerate() {
        let ok_id = !st.id.is_empty()
            && st.id.len() <= 40
            && st.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !ok_id || !seen.insert(st.id.as_str()) {
            e.add(format!("stages.{i}.id"), "invalid");
        }
        e.text(&format!("stages.{i}.name"), &st.name, 1, 60);
        if st.probability > 100 {
            e.add(format!("stages.{i}.probability"), "invalid");
        }
        if !STAGE_KINDS.contains(&st.kind.as_str()) {
            e.add(format!("stages.{i}.kind"), "invalid");
        }
    }
    for kind in STAGE_KINDS {
        if !s.stages.iter().any(|st| st.kind == kind) {
            e.add("stages", "needs_open_won_lost");
        }
    }
    e.finish()
}

async fn is_member(st: &AppState, ctx: &CompanyCtx, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1 AND user_id = $2 \
         AND role NOT IN ('employee', 'cashier'))",
    )
    .bind(ctx.id)
    .bind(user)
    .fetch_one(&st.db)
    .await?)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DealIn {
    pub updated_at: Option<String>,
    pub title: String,
    pub customer_id: Option<Uuid>,
    pub value: Option<Decimal>,
    pub currency: Option<String>,
    pub expected_close: Option<String>,
    pub owner_id: Option<Uuid>,
    pub stage: Option<String>,
    pub probability: Option<u8>,
    pub notes: Option<String>,
    /// Absent: an edit keeps the deal's values.
    pub custom_fields: Option<crate::custom_fields::Values>,
    /// shortcut: omitted property fields stay as they are; a stage change never clears them.
    pub property_price: Option<Decimal>,
    pub property_unit: Option<String>,
    pub property_cash: Option<Decimal>,
    pub property_virtual_asset: Option<Decimal>,
}

fn first_open(s: &Settings) -> String {
    s.stages.iter().find(|x| x.kind == "open").map(|x| x.id.clone()).unwrap_or_default()
}

fn enter_stage(ctx: &CompanyCtx, s: &Settings, d: &mut DealData, stage: String) {
    d.history.push(StageChange {
        stage: stage.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        by: Some(ctx.auth.user_id),
    });
    let kind = s.stages.iter().find(|x| x.id == stage).map(|x| x.kind.as_str()).unwrap_or("open");
    d.closed_at = (kind != "open").then(|| invoices::today().to_string());
    d.stage = stage;
}

/// A deal back from the trash whose stage was removed meanwhile enters the first open one; whether it did.
pub(crate) fn back_on_board(ctx: &CompanyCtx, s: &Settings, d: &mut DealData) -> bool {
    let gone = !s.stages.iter().any(|x| x.id == d.stage);
    if gone {
        enter_stage(ctx, s, d, first_open(s));
    }
    gone
}

/// Applies and validates an edit (or a new deal when `d` is the default).
async fn apply_deal(st: &AppState, ctx: &CompanyCtx, s: &Settings, d: &mut DealData, req: DealIn) -> AppResult<()> {
    let mut e = Errors::default();
    d.title = req.title.trim().to_string();
    e.text("title", &d.title, 1, 200);
    d.value = req.value.unwrap_or_default();
    e.decimal("value", d.value, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
    d.currency =
        req.currency.map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty()).unwrap_or_else(|| "AED".into());
    if !v::is_currency(&d.currency) {
        e.add("currency", "invalid");
    }
    d.expected_close = req.expected_close.filter(|x| !x.trim().is_empty());
    e.opt("expected_close", &d.expected_close, |x| v::parse_date(x).is_some(), "invalid_date");
    d.probability = req.probability;
    if d.probability.is_some_and(|p| p > 100) {
        e.add("probability", "invalid");
    }
    d.notes = req.notes.filter(|x| !x.trim().is_empty());
    e.opt_text("notes", &d.notes, 5000);
    if req.property_price.is_some() {
        d.property_price = req.property_price;
    }
    if req.property_unit.is_some() {
        d.property_unit = req.property_unit.filter(|s| !s.trim().is_empty());
    }
    if req.property_cash.is_some() {
        d.property_cash = req.property_cash;
    }
    if req.property_virtual_asset.is_some() {
        d.property_virtual_asset = req.property_virtual_asset;
    }
    // AED amounts of a broker's property deal (the AML threshold is in AED).
    e.opt_text("property_unit", &d.property_unit, 200);
    for (field, value) in [
        ("property_price", d.property_price),
        ("property_cash", d.property_cash),
        ("property_virtual_asset", d.property_virtual_asset),
    ] {
        if let Some(v) = value {
            e.decimal(field, v, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
        }
    }
    let stage = req.stage.unwrap_or_else(|| d.stage.clone());
    let stage = if stage.is_empty() { first_open(s) } else { stage };
    if !s.stages.iter().any(|x| x.id == stage) {
        e.add("stage", "invalid");
    }
    if stage != d.stage {
        enter_stage(ctx, s, d, stage);
    }
    for c in v::new_refs(req.customer_id, d.customer_id) {
        if customers::load(&st.db, ctx, c).await.is_err() {
            e.add("customer_id", "invalid");
        }
    }
    d.customer_id = req.customer_id;
    if let Some(values) = req.custom_fields {
        d.custom_fields = values;
    }
    let owner = req.owner_id.or(d.owner_id).unwrap_or(ctx.auth.user_id);
    for o in v::new_refs(Some(owner), d.owner_id) {
        if !is_member(st, ctx, o).await? {
            e.add("owner_id", "invalid");
        }
    }
    d.owner_id = Some(owner);
    e.finish()
}

/// What a deal shows of the records around it.
struct Around {
    settings: Settings,
    names: HashMap<Uuid, String>,
    customers: HashMap<Uuid, String>,
    /// The invoices made from the deals that are not deleted.
    live: Vec<Uuid>,
    /// What the deals' quotes became (`made_from_quotes`).
    made: Vec<Made>,
}

struct Made {
    quote: Uuid,
    id: Uuid,
    order: bool,
}

/// The invoices and sales orders made from converted quotes, but for the deleted and cancelled ones.
async fn made_from_quotes(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, quotes: &[Uuid]) -> AppResult<Vec<Made>> {
    let rows = sqlx::query(
        "SELECT q.id AS quote, i.id, false AS made_order FROM quotes q JOIN invoices i ON i.id = q.invoice_id \
         WHERE q.company_id = $1 AND q.id = ANY($2) AND i.company_id = $1 AND i.deleted_at IS NULL \
         UNION ALL SELECT quote_id, id, true FROM sales_orders \
         WHERE company_id = $1 AND quote_id = ANY($2) AND status <> 'cancelled'",
    )
    .bind(ctx.id)
    .bind(quotes)
    .fetch_all(db)
    .await?;
    Ok(rows.iter().map(|r| Made { quote: r.get("quote"), id: r.get("id"), order: r.get("made_order") }).collect())
}

async fn live_invoices(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    ids: impl Iterator<Item = Uuid>,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM invoices WHERE company_id = $1 AND id = ANY($2) AND deleted_at IS NULL")
        .bind(ctx.id)
        .bind(ids.collect::<Vec<Uuid>>())
        .fetch_all(db)
        .await?)
}

/// `409 deal_invoiced` when the deal, whose row the caller holds, has a live invoice or sales order already: its own or
/// one a quote of it but `quote` became.
async fn ensure_not_invoiced(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    d: &DealData,
    quote: Option<Uuid>,
) -> AppResult<()> {
    let others: Vec<Uuid> = d.quote_ids.iter().copied().filter(|q| Some(*q) != quote).collect();
    if live_invoices(&mut *tx, ctx, d.invoice_ids.iter().copied()).await?.is_empty()
        && made_from_quotes(tx, ctx, &others).await?.is_empty()
    {
        return Ok(());
    }
    Err(AppError::conflict(
        "deal_invoiced",
        "This sale already has an invoice or a sales order. Confirm to make another one",
    ))
}

/// Before the quote of a deal becomes an invoice or a sales order: takes the deal's row, as `link_document` does, and
/// refuses a further document unless it is confirmed (`another`). Called with the document made, not yet committed:
/// both ways take their locks in one order.
pub(crate) async fn hold_deal_of(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    quote: Uuid,
    another: bool,
) -> AppResult<()> {
    let deals: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id, data FROM crm_deals WHERE company_id = $1 AND deleted_at IS NULL ORDER BY id")
            .bind(ctx.id)
            .fetch_all(&mut *tx)
            .await?;
    for (id, data) in deals {
        if !open_doc::<DealData>(&ctx.dek, "crm_deals", id, &data)?.quote_ids.contains(&quote) {
            continue;
        }
        let locked: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT data FROM crm_deals WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(data) = locked.filter(|_| !another) else { continue };
        ensure_not_invoiced(tx, ctx, &open_doc(&ctx.dek, "crm_deals", id, &data)?, Some(quote)).await?;
    }
    Ok(())
}

async fn around(st: &AppState, ctx: &CompanyCtx, deals: &[Deal]) -> AppResult<Around> {
    let people =
        |d: &Deal| d.data.owner_id.into_iter().chain(d.data.history.iter().filter_map(|h| h.by)).collect::<Vec<_>>();
    let quotes: Vec<Uuid> = deals.iter().flat_map(|d| d.data.quote_ids.iter().copied()).collect();
    Ok(Around {
        settings: settings(st, ctx).await?,
        names: names_of(st, deals.iter().flat_map(people).collect()).await?,
        customers: customer_names(st, ctx).await?,
        live: live_invoices(&st.db, ctx, deals.iter().flat_map(|d| d.data.invoice_ids.iter().copied())).await?,
        made: made_from_quotes(&st.db, ctx, &quotes).await?,
    })
}

fn deal_json(d: &Deal, around: &Around) -> Value {
    let Around { settings: s, names, customers, live, made } = around;
    let stage = s.stages.iter().find(|x| x.id == d.data.stage);
    let probability = d.data.probability.or(stage.map(|x| x.probability)).unwrap_or(0);
    let mut out = serde_json::to_value(&d.data).expect("deal serialises");
    let o = out.as_object_mut().expect("object");
    o.insert("id".into(), json!(d.id));
    o.insert("stage_name".into(), json!(stage.map(|x| x.name.clone()).unwrap_or_else(|| d.data.stage.clone())));
    o.insert("stage_kind".into(), json!(stage.map(|x| x.kind.clone()).unwrap_or_else(|| "open".into())));
    // `probability` is the effective one; the override (null = the stage's) is what the form edits.
    o.insert("probability_override".into(), json!(d.data.probability));
    o.insert("probability".into(), json!(probability));
    o.insert(
        "weighted_value".into(),
        json!(crate::calc::round2(d.data.value * Decimal::from(probability) / Decimal::from(100))),
    );
    o.insert("customer_name".into(), json!(d.data.customer_id.and_then(|c| customers.get(&c).cloned())));
    o.insert("owner_name".into(), json!(d.data.owner_id.and_then(|u| names.get(&u).cloned())));
    for (h, x) in o["history"].as_array_mut().into_iter().flatten().zip(&d.data.history) {
        h["by_name"] = json!(x.by.and_then(|u| names.get(&u)));
    }
    let of_quotes = |order: bool| {
        made.iter().filter(move |m| m.order == order && d.data.quote_ids.contains(&m.quote)).map(|m| m.id)
    };
    let own = d.data.invoice_ids.iter().copied().filter(|id| live.contains(id));
    let invoices: Vec<Uuid> = own.chain(of_quotes(false)).collect();
    o.insert("invoice_ids".into(), json!(invoices));
    o.insert("order_ids".into(), json!(of_quotes(true).collect::<Vec<_>>()));
    o.insert("created_at".into(), json!(rfc3339(d.created_at)));
    o.insert("updated_at".into(), json!(rfc3339(d.updated_at)));
    out
}

async fn customer_names(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    Ok(customers::load_all(&st.db, ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect())
}

fn note_json(n: &Note) -> Value {
    json!({ "id": n.id, "customer_id": n.data.customer_id, "deal_id": n.data.deal_id, "kind": n.data.kind,
            "text": n.data.text, "author_id": n.data.author_id, "author": n.data.author,
            "source": n.data.source, "created_at": rfc3339(n.created_at) })
}

/// Past due: a timed task from its exact time on, a date-only task from the next UAE day.
fn overdue(due_date: Option<Date>, due_at: Option<OffsetDateTime>, now: OffsetDateTime) -> bool {
    match due_at {
        Some(at) => at < now,
        None => due_date.is_some_and(|d| d < now.to_offset(UAE).date()),
    }
}

fn task_json(t: &Task, names: &HashMap<Uuid, String>, now: OffsetDateTime) -> Value {
    json!({ "id": t.id, "title": t.data.title, "notes": t.data.notes, "customer_id": t.data.customer_id,
            "deal_id": t.data.deal_id, "assignee_id": t.assignee_id,
            "assignee_name": t.assignee_id.and_then(|u| names.get(&u).cloned()),
            "due_date": t.due_date.map(|d| d.to_string()), "due_at": t.due_at.map(rfc3339), "done": t.done,
            "overdue": !t.done && overdue(t.due_date, t.due_at, now), "source": t.data.source,
            "about": t.data.about.as_ref().map(|a| &a.object),
            "created_at": rfc3339(t.created_at), "updated_at": rfc3339(t.updated_at) })
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/crm/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/crm/deals", get(list_deals).post(create_deal))
        .route("/api/companies/{cid}/crm/deals/{id}", get(read_deal).put(update_deal).delete(remove_deal))
        .route("/api/companies/{cid}/crm/deals/{id}/stage", post(move_stage))
        .route("/api/companies/{cid}/crm/deals/{id}/document", post(deal_document))
        .route("/api/companies/{cid}/crm/notes", post(create_note))
        .route("/api/companies/{cid}/crm/notes/{id}", axum::routing::put(update_note).delete(remove_note))
        .route("/api/companies/{cid}/crm/tasks", get(list_tasks).post(create_task))
        .route("/api/companies/{cid}/crm/tasks/{id}", axum::routing::put(update_task).delete(remove_task))
        .route("/api/companies/{cid}/customers/{id}/timeline", get(timeline))
        .route("/api/companies/{cid}/notifications", get(notifications))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    Ok(Json(settings(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    for stage in &mut s.stages {
        stage.name = stage.name.trim().to_string();
    }
    check_settings(&s)?;
    // A stage still holding deals cannot disappear: move the deals first.
    let deals = load_deals(&st, &ctx).await?;
    if let Some(gone) = deals.iter().find(|d| !s.stages.iter().any(|x| x.id == d.data.stage)) {
        return Err(AppError::field("stages", if gone.data.stage.is_empty() { "invalid" } else { "stage_in_use" }));
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO crm_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "crm_settings", ctx.id, &s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "crm.settings_updated", json!({ "stages": s.stages.len(), "private_notes": s.private_notes }))
        .await;
    Ok(Json(s))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DealQuery {
    customer_id: Option<Uuid>,
    stage: Option<String>,
}

pub async fn deals_json(
    st: &AppState,
    ctx: &CompanyCtx,
    customer: Option<Uuid>,
    stage: Option<&str>,
) -> AppResult<Vec<Value>> {
    let mut deals = load_deals(st, ctx).await?;
    deals.retain(|d| customer.is_none_or(|c| d.data.customer_id == Some(c)) && stage.is_none_or(|x| d.data.stage == x));
    let around = around(st, ctx, &deals).await?;
    Ok(deals.iter().map(|d| deal_json(d, &around)).collect())
}

async fn list_deals(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<DealQuery>,
) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(deals_json(&st, &ctx, q.customer_id, q.stage.as_deref()).await?))
}

pub async fn insert_deal(st: &AppState, ctx: &CompanyCtx, req: DealIn) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let s = settings(st, ctx).await?;
    let mut d = DealData::default();
    apply_deal(st, ctx, &s, &mut d, req).await?;
    crate::custom_fields::check(st, ctx, "deal", None, &mut d.custom_fields).await?;
    let id = Uuid::now_v7();
    deal_check(st, ctx, id, &d).await?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO crm_deals (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "crm_deals", id, &d))
        .execute(&mut *tx)
        .await?;
    deal_movements(&mut tx, ctx, id, &d).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "deal.created", json!({ "deal_id": id })).await;
    crate::rules::emit(st, ctx.id, "deal", id, "created", &[], &[]).await;
    one_deal(st, ctx, id).await
}

async fn one_deal(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let deal = [load_deal(st, ctx, id).await?];
    Ok(deal_json(&deal[0], &around(st, ctx, &deal).await?))
}

async fn create_deal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<DealIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(insert_deal(&st, &ctx, req).await?)))
}

async fn read_deal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(one_deal(&st, &ctx, id).await?))
}

async fn update_deal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DealIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let s = settings(&st, &ctx).await?;
    let deal = load_deal(&st, &ctx, id).await?;
    // A form saved over a change made since it was opened is refused.
    if v::version(&req.updated_at)?.is_some_and(|v| v != deal.updated_at) {
        return Err(deal_changed());
    }
    let mut d = deal.data.clone();
    let stage = d.stage.clone();
    apply_deal(&st, &ctx, &s, &mut d, req).await?;
    let changed = crate::custom_fields::check(&st, &ctx, "deal", Some(id), &mut d.custom_fields).await?;
    deal_check(&st, &ctx, id, &d).await?;
    save_edit(&st, &ctx, &deal, &mut d).await?;
    ctx.audit(&st.db, "deal.updated", json!({ "deal_id": id })).await;
    crate::rules::emit(&st, ctx.id, "deal", id, "updated", &changed, &[]).await;
    if d.stage != stage {
        crate::rules::emit(&st, ctx.id, "deal", id, "stage_changed", &[], &[]).await;
    }
    Ok(Json(one_deal(&st, &ctx, id).await?))
}

/// Moves a deal to another stage (the Kanban drag).
pub async fn set_stage(st: &AppState, ctx: &CompanyCtx, id: Uuid, stage: &str) -> AppResult<Value> {
    set_stage_by(st, ctx, id, stage, &[]).await
}

/// `set_stage`, by the automation rules in `chain` when it is not empty (their loop guard).
pub async fn set_stage_by(st: &AppState, ctx: &CompanyCtx, id: Uuid, stage: &str, chain: &[Uuid]) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let s = settings(st, ctx).await?;
    let deal = load_deal(st, ctx, id).await?;
    let d = deal.data.clone();
    let req = DealIn {
        title: d.title.clone(),
        customer_id: d.customer_id,
        value: Some(d.value),
        currency: Some(d.currency.clone()),
        expected_close: d.expected_close.clone(),
        owner_id: d.owner_id,
        stage: Some(stage.to_string()),
        probability: d.probability,
        notes: d.notes.clone(),
        custom_fields: None,
        ..Default::default()
    };
    let (mut d, was) = (d.clone(), d.stage);
    apply_deal(st, ctx, &s, &mut d, req).await?;
    save_edit(st, ctx, &deal, &mut d).await?;
    ctx.audit(&st.db, "deal.stage_changed", json!({ "deal_id": id, "stage": stage })).await;
    if d.stage != was {
        crate::rules::emit(st, ctx.id, "deal", id, "stage_changed", &[], chain).await;
    }
    one_deal(st, ctx, id).await
}

/// The customer a deal belongs to (outreach reaches deals through their customers).
pub async fn deal_customer(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Uuid> {
    load_deal(st, ctx, id).await?.data.customer_id.ok_or_else(|| AppError::field("deal_ids", "no_customer"))
}

/// After an outreach outcome: an open deal moves on to the next open stage (`forward`), or to lost.
pub async fn move_after_outcome(st: &AppState, ctx: &CompanyCtx, id: Uuid, forward: bool) -> AppResult<()> {
    let s = settings(st, ctx).await?;
    let current = load_deal(st, ctx, id).await?.data.stage;
    let Some(at) = s.stages.iter().position(|x| x.id == current && x.kind == "open") else { return Ok(()) };
    let to = if forward {
        s.stages[at + 1..].iter().find(|x| x.kind == "open")
    } else {
        s.stages.iter().find(|x| x.kind == "lost")
    };
    if let Some(to) = to {
        set_stage(st, ctx, id, &to.id).await?;
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StageIn {
    stage: String,
}

async fn move_stage(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<StageIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(set_stage(&st, &ctx, id, &req.stage).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DocumentIn {
    /// "quote" or "invoice".
    kind: String,
    /// The deal's `updated_at` as the form showed it.
    updated_at: Option<String>,
    /// The currency the rate is for, as the form showed the deal.
    currency: Option<String>,
    exchange_rate: Option<Decimal>,
    /// The user confirmed a further invoice for a sale that has one already.
    another: bool,
}

/// Draft preparation may wait for a rate or a quote number. Merge just the link under
/// the row lock, rolling the draft back if any of its inputs changed in the meantime.
async fn link_document(
    mut tx: crate::db::Tx,
    ctx: &CompanyCtx,
    deal: &Deal,
    kind: &str,
    document: Uuid,
    another: bool,
) -> AppResult<()> {
    let (data, version): (Vec<u8>, OffsetDateTime) = sqlx::query_as(
        "SELECT data, updated_at FROM crm_deals WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(deal.id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(deal_changed)?;
    let mut current: DealData = open_doc(&ctx.dek, "crm_deals", deal.id, &data)?;
    let original = &deal.data;
    if current.customer_id != original.customer_id
        || current.currency != original.currency
        || current.value != original.value
        || current.title != original.title
    {
        return Err(deal_changed());
    }
    if kind == "quote" {
        current.quote_ids.push(document);
    } else {
        if !another {
            ensure_not_invoiced(&mut tx, ctx, &current, None).await?;
        }
        current.invoice_ids.push(document);
    }
    save_deal_in(&mut tx, ctx, deal.id, &current, version).await?;
    ctx.audit_tx(&mut tx, "deal.document_created", json!({"deal_id":deal.id,"kind":kind,"document_id":document}))
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A quote or invoice draft for the deal's customer, one line for the deal value, linked to the deal.
async fn deal_document(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DocumentIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    // The quote or invoice is a sales document: a member without full sales access makes neither.
    ctx.need(Area::Sales, true)?;
    let deal = load_deal(&st, &ctx, id).await?;
    let d = &deal.data;
    // The document is priced from the saved deal: a rate for an unsaved (or since changed) currency misvalues it.
    let currency = req.currency.as_deref().ok_or_else(|| AppError::field("currency", "required"))?;
    let version = v::version(&req.updated_at)?.ok_or_else(|| AppError::field("updated_at", "required"))?;
    if version != deal.updated_at {
        return Err(deal_changed());
    }
    if !currency.trim().eq_ignore_ascii_case(&d.currency) {
        return Err(AppError::field("currency", "invalid"));
    }
    if d.currency == "AED" && req.exchange_rate.is_some() {
        return Err(AppError::field("exchange_rate", "invalid"));
    }
    let customer = d.customer_id.ok_or_else(|| AppError::field("customer_id", "required"))?;
    // A person not registered for VAT charges none (Decree-Law Art. 65; Executive Regulation Art. 59).
    let vat = ctx.profile(&st.db).await?.vat_registered;
    let today = invoices::today();
    let input = InvoiceInput {
        customer_id: Some(customer),
        issue_date: today.to_string(),
        due_date: (req.kind == "quote").then(|| (today + Duration::days(30)).to_string()),
        currency: d.currency.clone(),
        exchange_rate: req.exchange_rate,
        lines: vec![Line {
            description: d.title.clone(),
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: d.value,
            tax_category: if vat { "S" } else { "O" }.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let document = match req.kind.as_str() {
        "quote" => {
            let (q, tx) = sales::insert_quote_tx(&st, &ctx, input).await?;
            link_document(tx, &ctx, &deal, &req.kind, q.id, req.another).await?;
            sales::quote_inserted(&st, &ctx, &q).await;
            json!({ "kind": "quote", "id": q.id })
        }
        "invoice" => {
            let (inv, _, tx) = invoices::insert_draft_tx(&st, &ctx, input, false, None).await?;
            link_document(tx, &ctx, &deal, &req.kind, inv.id, req.another).await?;
            invoices::draft_inserted(&st, &ctx, &inv).await;
            json!({ "kind": "invoice", "id": inv.id })
        }
        _ => return Err(AppError::field("kind", "invalid")),
    };
    Ok(Json(json!({ "deal": one_deal(&st, &ctx, id).await?, "document": document })))
}

async fn remove_deal(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    crate::trash::move_to_trash(&st, &ctx, "deal", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct NoteIn {
    pub customer_id: Option<Uuid>,
    pub deal_id: Option<Uuid>,
    pub kind: Option<String>,
    pub text: String,
}

pub async fn insert_note(st: &AppState, ctx: &CompanyCtx, req: NoteIn) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let kind = req.kind.unwrap_or_else(|| "note".into());
    let mut e = Errors::default();
    if !NOTE_KINDS.contains(&kind.as_str()) {
        e.add("kind", "invalid");
    }
    e.text("text", req.text.trim(), 1, 10_000);
    if req.customer_id.is_none() && req.deal_id.is_none() {
        e.add("customer_id", "required");
    }
    e.finish()?;
    if let Some(c) = req.customer_id {
        customers::of_document(&st.db, ctx, c).await?;
    }
    // A note on a deal also shows on its customer's timeline.
    let mut customer_id = req.customer_id;
    if let Some(deal) = req.deal_id {
        let d = load_deal(st, ctx, deal).await.map_err(|_| AppError::field("deal_id", "invalid"))?;
        customer_id = customer_id.or(d.data.customer_id);
    }
    let data = NoteData {
        customer_id,
        deal_id: req.deal_id,
        kind,
        text: req.text.trim().to_string(),
        author_id: Some(ctx.auth.user_id),
        author: ctx.auth.name.clone(),
        source: None,
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let created: OffsetDateTime =
        sqlx::query_scalar("INSERT INTO crm_notes (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "crm_notes", id, &data))
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "crm.note_added", json!({ "note_id": id })).await;
    Ok(note_json(&Note { id, data, created_at: created }))
}

async fn create_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<NoteIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(insert_note(&st, &ctx, req).await?)))
}

/// Only the author or an admin edits or deletes a note.
async fn own_note(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Note> {
    ctx.require(Role::Accountant)?;
    let n = load_notes(st, ctx).await?.into_iter().find(|n| n.id == id).ok_or_else(AppError::not_found)?;
    if n.data.author_id != Some(ctx.auth.user_id) && ctx.role < Role::Admin {
        return Err(AppError::forbidden());
    }
    Ok(n)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoteEdit {
    text: String,
    kind: Option<String>,
}

async fn update_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<NoteEdit>,
) -> AppResult<Json<Value>> {
    let mut n = own_note(&st, &ctx, id).await?;
    let mut e = Errors::default();
    e.text("text", req.text.trim(), 1, 10_000);
    if let Some(k) = &req.kind {
        if !NOTE_KINDS.contains(&k.as_str()) {
            e.add("kind", "invalid");
        }
        n.data.kind = k.clone();
    }
    e.finish()?;
    n.data.text = req.text.trim().to_string();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE crm_notes SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "crm_notes", id, &n.data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(note_json(&n)))
}

async fn remove_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    own_note(&st, &ctx, id).await?;
    crate::trash::move_to_trash(&st, &ctx, "note", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct TaskIn {
    pub title: String,
    pub notes: Option<String>,
    pub due_date: Option<String>,
    /// A due time (ISO 8601; UAE time without an offset). It replaces `due_date`, which becomes its UAE date.
    pub due_at: Option<String>,
    pub assignee_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub deal_id: Option<Uuid>,
    pub done: Option<bool>,
    /// Set by automation rules only (`TaskData::about`).
    #[serde(skip)]
    pub about: Option<About>,
}

/// A moment in ISO 8601 ("2026-12-12T16:00:00+04:00", "…Z"), or UAE wall-clock time without an offset
/// ("2026-12-12T16:00"), to the minute.
fn parse_due_at(s: &str) -> Option<OffsetDateTime> {
    use time::format_description::well_known::Iso8601;
    let s = s.trim();
    let at = OffsetDateTime::parse(s, &Iso8601::DEFAULT)
        .or_else(|_| PrimitiveDateTime::parse(s, &Iso8601::DEFAULT).map(|p| p.assume_offset(UAE)))
        .ok()?;
    let at = at.replace_second(0).ok()?.replace_nanosecond(0).ok()?;
    (2000..=2100).contains(&at.year()).then_some(at)
}

type Due = (Option<Date>, Option<OffsetDateTime>);

/// `old`: the task an edit changes.
async fn check_task(
    st: &AppState,
    ctx: &CompanyCtx,
    req: &TaskIn,
    old: Option<&Task>,
) -> AppResult<(TaskData, Due, Uuid)> {
    let mut e = Errors::default();
    let title = req.title.trim().to_string();
    e.text("title", &title, 1, 300);
    let notes = req.notes.clone().filter(|x| !x.trim().is_empty());
    e.opt_text("notes", &notes, 5000);
    let given = |x: &Option<String>| x.clone().filter(|x| !x.trim().is_empty());
    let due = match (given(&req.due_at), given(&req.due_date)) {
        (Some(at), _) => {
            let at = parse_due_at(&at);
            if at.is_none() {
                e.add("due_at", "invalid_date");
            }
            (at.map(|t| t.to_offset(UAE).date()), at)
        }
        (None, Some(d)) => {
            let date = v::parse_date(&d);
            if date.is_none() {
                e.add("due_date", "invalid_date");
            }
            (date, None)
        }
        (None, None) => (None, None),
    };
    let assignee = req.assignee_id.unwrap_or(ctx.auth.user_id);
    let about = old.map_or(&req.about, |t| &t.data.about);
    for a in v::new_refs(Some(assignee), old.and_then(|t| t.assignee_id)) {
        let ok = match about.as_ref().map(|x| (crate::custom_fields::object_of(&x.object), x.record)) {
            Some((Some(o), id)) => !crate::rules::audience(st, ctx.id, o, "", &[a], Some((ctx, id))).await?.is_empty(),
            Some((None, _)) => false,
            None => is_member(st, ctx, a).await?,
        };
        if !ok {
            e.add("assignee_id", "invalid");
        }
    }
    for c in v::new_refs(req.customer_id, old.and_then(|t| t.data.customer_id)) {
        if customers::load(&st.db, ctx, c).await.is_err() {
            e.add("customer_id", "invalid");
        }
    }
    for d in v::new_refs(req.deal_id, old.and_then(|t| t.data.deal_id)) {
        if load_deal(st, ctx, d).await.is_err() {
            e.add("deal_id", "invalid");
        }
    }
    e.finish()?;
    let about = about.clone();
    let data = TaskData { title, notes, customer_id: req.customer_id, deal_id: req.deal_id, source: None, about };
    Ok((data, due, assignee))
}

pub async fn insert_task(st: &AppState, ctx: &CompanyCtx, req: TaskIn) -> AppResult<Value> {
    insert_task_with_creation(st, ctx, req, None).await
}

async fn insert_task_with_creation(
    st: &AppState,
    ctx: &CompanyCtx,
    req: TaskIn,
    creation: Option<&str>,
) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let (data, (due_date, due_at), assignee) = check_task(st, ctx, &req, None).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO crm_tasks (id, company_id, assignee_id, due_date, due_at, done, data, plugin_creation) \
         VALUES ($1, $2, $3, $4, $5, false, $6, $7)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(assignee)
    .bind(due_date)
    .bind(due_at)
    .bind(seal_doc(&ctx.dek, "crm_tasks", id, &data))
    .bind(creation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "crm.task_created", json!({ "task_id": id })).await;
    task_out(st, ctx, id).await
}

/// Inserts a task with `source` once. A second call with the same source returns the existing id.
pub async fn ensure_task(
    st: &AppState,
    ctx: &CompanyCtx,
    source: &str,
    title: &str,
    due: Date,
    assignee: Option<Uuid>,
) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    if let Some(t) = load_tasks(st, ctx).await?.into_iter().find(|t| t.data.source.as_deref() == Some(source)) {
        return Ok(t.id);
    }
    let assignee = assignee.unwrap_or(ctx.auth.user_id);
    if !is_member(st, ctx, assignee).await? {
        return Err(AppError::field("assignee_id", "invalid"));
    }
    let id = Uuid::now_v7();
    let data = TaskData { title: title.into(), source: Some(source.into()), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO crm_tasks (id, company_id, assignee_id, due_date, due_at, done, data) \
         VALUES ($1, $2, $3, $4, NULL, false, $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(assignee)
    .bind(due)
    .bind(seal_doc(&ctx.dek, "crm_tasks", id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "crm.task_created", json!({ "task_id": id })).await;
    Ok(id)
}

/// A broker property deal's cash and virtual-asset portions, zero where there is none.
fn deal_events(id: Uuid, d: &DealData) -> [crate::aml::Event; 2] {
    [("deal_cash", "cash", d.property_cash), ("deal_va", "virtual_asset", d.property_virtual_asset)].map(
        |(kind, method, amount)| crate::aml::Event {
            contact_id: d.customer_id,
            amount: amount.unwrap_or_default(),
            method: method.into(),
            source_kind: kind.into(),
            source_id: id,
            on: crate::invoices::today(),
            entity: false,
            foreign: false,
        },
    )
}

/// Refuses a deal whose money needs the customer's identification first.
async fn deal_check(st: &AppState, ctx: &CompanyCtx, id: Uuid, d: &DealData) -> AppResult<()> {
    let parts = deal_events(id, d);
    for ev in &parts {
        crate::aml::before_all(st, ctx, ev, &parts).await?;
    }
    Ok(())
}

/// Records a deal's money in the transaction that saves it; a portion set to zero or left out is no movement any more.
pub(crate) async fn deal_movements(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    d: &DealData,
) -> AppResult<()> {
    for ev in deal_events(id, d) {
        crate::aml::after_save(&mut *tx, ctx, &ev).await?;
    }
    Ok(())
}

async fn task_out(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let t = load_tasks(st, ctx).await?.into_iter().find(|t| t.id == id).ok_or_else(AppError::not_found)?;
    let names = names_of(st, t.assignee_id.into_iter().collect()).await?;
    Ok(task_json(&t, &names, OffsetDateTime::now_utc()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TaskQuery {
    /// "mine" (default) or "all".
    scope: Option<String>,
    include_done: Option<bool>,
    customer_id: Option<Uuid>,
    deal_id: Option<Uuid>,
}

pub async fn tasks_json(st: &AppState, ctx: &CompanyCtx, mine: bool, include_done: bool) -> AppResult<Vec<Value>> {
    let tasks = tasks_where(st, ctx, mine.then_some(ctx.auth.user_id), None).await?;
    let names = names_of(st, tasks.iter().filter_map(|t| t.assignee_id).collect()).await?;
    let now = OffsetDateTime::now_utc();
    Ok(tasks.iter().filter(|t| include_done || !t.done).map(|t| task_json(t, &names, now)).collect())
}

async fn list_tasks(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<TaskQuery>,
) -> AppResult<Json<Vec<Value>>> {
    let mine = q.scope.as_deref() != Some("all");
    let all = tasks_json(&st, &ctx, mine, q.include_done.unwrap_or(false)).await?;
    let keep = |t: &Value| {
        q.customer_id.is_none_or(|c| t["customer_id"] == json!(c)) && q.deal_id.is_none_or(|d| t["deal_id"] == json!(d))
    };
    Ok(Json(all.into_iter().filter(keep).collect()))
}

async fn create_task(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TaskIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    Ok((StatusCode::CREATED, Json(insert_task(&st, &ctx, req).await?)))
}

async fn update_task(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(req, seen): Edit<TaskIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let old = load_tasks(&st, &ctx).await?.into_iter().find(|t| t.id == id).ok_or_else(AppError::not_found)?;
    let (mut data, (due_date, due_at), assignee) = check_task(&st, &ctx, &req, Some(&old)).await?;
    data.source = old.data.source; // an edit keeps where an imported task came from
    let done = req.done.unwrap_or(old.done);
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "crm_tasks", ctx.id, id, seen).await?;
    // A new due date, time (a snooze) or assignee gets a fresh reminder.
    sqlx::query(
        "UPDATE crm_tasks SET data = $3, due_date = $4, assignee_id = $5, done = $6, due_at = $7, updated_at = now(), \
         reminded_on = CASE WHEN due_date IS DISTINCT FROM $4 OR due_at IS DISTINCT FROM $7 \
         OR assignee_id IS DISTINCT FROM $5 THEN NULL ELSE reminded_on END \
         WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "crm_tasks", id, &data))
    .bind(due_date)
    .bind(assignee)
    .bind(done)
    .bind(due_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if done && !old.done {
        ctx.audit(&st.db, "crm.task_done", json!({ "task_id": id })).await;
    }
    Ok(Json(task_out(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NotificationsQuery {
    /// Also the dashboard's notices: regulatory deadlines and the low-stock count (heavier; the app asks on
    /// navigation, not on its minute refresh).
    notices: bool,
}

/// The notification bell: the caller's own open tasks due today or earlier (UAE day), with the customer's
/// name and the deal's title. Employees and cashiers reach it for their own items only (`company::own_time`).
async fn notifications(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<NotificationsQuery>,
) -> AppResult<Json<Value>> {
    let now = OffsetDateTime::now_utc();
    let me = HashMap::from([(ctx.auth.user_id, ctx.auth.name.clone())]);
    let mut tasks = Vec::new();
    // Each part only for a member who reaches its area (`access.rs`); below viewer (an employee, a cashier)
    // only their own clock-out reminder.
    let staff = ctx.role >= Role::Viewer;
    let due = if staff && ctx.reaches(Area::Crm, false) {
        tasks_where(&st, &ctx, Some(ctx.auth.user_id), Some(now.to_offset(UAE).date())).await?
    } else {
        Vec::new()
    };
    for t in due {
        let mut out = task_json(&t, &me, now);
        if let Some(c) = t.data.customer_id {
            out["customer_name"] = json!(customers::load(&st.db, &ctx, c).await.ok().map(|c| c.data.name));
        }
        if let Some(d) = t.data.deal_id {
            out["deal_title"] = json!(load_deal(&st, &ctx, d).await.ok().map(|d| d.data.title));
        }
        tasks.push(out);
    }
    // Notices automation rules sent this member (`rules.rs`), for records of areas they reach.
    let mut body = json!({ "tasks": tasks, "alerts": crate::rules::notices(&st, &ctx).await? });
    if q.notices {
        let mut notices = if staff && ctx.reaches(Area::Tax, false) {
            crate::filings::overview_data(&st, &ctx).await?["notices"].take()
        } else {
            json!([])
        };
        if let Some(list) = notices.as_array_mut() {
            list.extend(crate::attendance::notices(&st, &ctx).await?);
            // Wages and final settlements due (Wage Protection System; payroll's owners and admins).
            list.extend(crate::payroll::notices(&st, &ctx).await?);
            // Loans maturing, letters of credit and guarantees expiring (bank facilities).
            list.extend(crate::facilities::notices(&st, &ctx).await?);
            // Supplier checks ending within 30 days (FTA Decision 13/2026 Art. 5(1)).
            list.extend(crate::verification::notices(&st, &ctx).await?);
            // Received e-invoices the provider no longer lists that never came (docs/INBOUND.md).
            list.extend(crate::inbound::notices(&st, &ctx).await?);
            // A sanctions list that has to be loaded again (docs/COMPLIANCE.md "Sanctions screening").
            list.extend(crate::sanctions::notices(&st, &ctx).await?);
            // Background work of plugins that was given up (docs/PLUGINS.md "Background work").
            list.extend(crate::plugins::jobs::notices(&st, &ctx).await?);
        }
        body["notices"] = notices;
        let inventory = staff && ctx.reaches(Area::Inventory, false);
        let low = if inventory { crate::inventory::low_stock_count(&st, &ctx).await? } else { 0 };
        body["low_stock"] = json!(low);
        // Batches expired or expiring within the warning window, still in stock (docs/ITEMS.md).
        body["expiring"] = json!(if inventory { crate::lots::expiring_count(&st, &ctx).await? } else { 0 });
        // Delivered goods waiting for their tax invoice (Decree-Law Art. 67(1): within 14 days of delivery).
        // Delivery notes are Sales records that show stock locations (their routes need a view of both).
        let deliveries = staff && ctx.reaches(Area::Sales, false) && ctx.reaches(Area::Inventory, false);
        body["to_invoice"] = if deliveries { crate::orders::to_invoice(&st, &ctx).await? } else { json!(null) };
        // E-invoices the provider refused, and those queued while it did not answer (docs/E-INVOICING.md).
        let sales = staff && ctx.reaches(Area::Sales, false);
        body["einvoices"] = if sales { crate::einvoices::bell(&st, &ctx).await? } else { json!(null) };
        // Received e-invoices the last fetch could not bring in from the provider (docs/INBOUND.md).
        let bills = staff && ctx.reaches(Area::Purchases, false);
        body["einvoices_in"] = if bills { crate::inbound::last_problem(&st, &ctx).await? } else { json!(null) };
        // Employee documents expiring and uploads to approve (owners and admins with People: people.rs).
        body["hr_documents"] = crate::people::bell(&st, &ctx).await?;
        // Cheques to deposit or fund this week, stale and bounced ones (cheques.rs).
        body["cheques"] = crate::cheques::bell(&st, &ctx).await?;
        // Records waiting for a review, and files near their expiry date (a count; the member sees only their areas).
        if let Some(list) = body["notices"].as_array_mut() {
            list.extend(crate::review::bell(&st, &ctx).await?);
            list.extend(crate::files::expiry_notices(&st, &ctx).await?);
        }
        // Documents requested from this member, and their own requests and signatures (files/links.rs).
        let files = crate::files::links::notices(&st, &ctx).await?;
        match body["notices"].as_array_mut() {
            Some(list) => list.extend(files),
            None => body["notices"] = json!(files),
        }
    }
    Ok(Json(body))
}

async fn remove_task(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    if !load_tasks(&st, &ctx).await?.iter().any(|t| t.id == id) {
        return Err(AppError::not_found());
    }
    crate::trash::move_to_trash(&st, &ctx, "task", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------

/// Notes, activities, deals, quotes, invoices, payments and contracts of a customer, newest first.
pub async fn timeline_json(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Vec<Value>> {
    customers::load(&st.db, ctx, customer).await?;
    let s = settings(st, ctx).await?;
    let mut out: Vec<Value> = load_notes(st, ctx)
        .await?
        .iter()
        .filter(|n| n.data.customer_id == Some(customer) && can_see(ctx, &s, &n.data))
        .map(|n| {
            let mut e = note_json(n);
            e["type"] = json!(n.data.kind);
            e["at"] = e["created_at"].clone();
            e
        })
        .collect();
    for d in load_deals(st, ctx).await?.iter().filter(|d| d.data.customer_id == Some(customer)) {
        let link = format!("/c/{}/crm?deal={}", ctx.id, d.id);
        out.push(json!({ "type": "deal_created", "at": rfc3339(d.created_at), "title": d.data.title, "id": d.id,
                         "amount": d.data.value, "currency": d.data.currency, "link": link }));
        for h in d.data.history.iter().skip(1) {
            let name =
                s.stages.iter().find(|x| x.id == h.stage).map(|x| x.name.clone()).unwrap_or_else(|| h.stage.clone());
            out.push(json!({ "type": "deal_stage", "at": h.at, "title": d.data.title, "stage": name, "id": d.id, "link": link }));
        }
    }
    for inv in
        invoices::load_all(st, ctx).await?.iter().filter(|i| i.issued() && i.doc.input.customer_id == Some(customer))
    {
        let t = inv.doc.totals();
        let link = format!("/c/{}/invoices/{}", ctx.id, inv.id);
        let number = inv.number.clone().unwrap_or_default();
        let kind = if inv.kind == "credit_note" { "credit_note_issued" } else { "invoice_issued" };
        out.push(json!({ "type": kind, "at": inv.doc.input.issue_date, "title": number, "id": inv.id,
                         "amount": t.tax_inclusive, "currency": inv.doc.input.currency, "link": link }));
        for p in inv.doc.payments.iter().filter(|p| p.applied_with.is_none()) {
            let kind = if inv.kind == "credit_note" { "refund" } else { "payment" };
            out.push(json!({ "type": kind, "at": p.date, "title": number, "id": inv.id, "payment_id": p.id,
                             "amount": p.amount, "currency": inv.doc.input.currency, "link": link }));
        }
    }
    out.extend(sales::quote_events(st, ctx, customer).await?);
    out.extend(contracts::timeline_events(st, ctx, customer).await?);
    // What went to the customer beyond the documents: statements, reminder letters, WhatsApp sends.
    let sends = sqlx::query(
        "SELECT id, doc_kind, doc_id, data, created_at, wa_status FROM sales_emails WHERE company_id = $1 AND customer_id = $2 \
         ORDER BY created_at DESC LIMIT 200",
    )
    .bind(ctx.id)
    .bind(customer)
    .fetch_all(&st.db)
    .await?;
    for r in sends {
        let id: Uuid = r.get("id");
        let log: sales::EmailLog = open_doc(&ctx.dek, "sales_emails", id, &r.get::<Vec<u8>, _>("data"))?;
        if !["statement", "dunning", "whatsapp"].contains(&log.origin.as_str()) {
            continue;
        }
        let (kind, doc): (String, Uuid) = (r.get("doc_kind"), r.get("doc_id"));
        let page = match kind.as_str() {
            "invoice" => Some("invoices"),
            "quote" => Some("quotes"),
            "sales_order" => Some("orders"),
            "delivery_note" => Some("deliveries"),
            _ => None,
        };
        let delivery: Option<String> = r.get("wa_status");
        out.push(json!({ "delivery": delivery, "type": format!("sent_{}", log.origin), "at": rfc3339(r.get("created_at")), "title": log.subject,
                         "id": doc, "doc_kind": kind, "ok": log.ok && delivery.as_deref()!=Some("failed"), "link": page.map(|p| format!("/c/{}/{p}/{doc}", ctx.id)) }));
    }
    // Dates and timestamps sort together: "2026-12-01" < "2026-12-01T10:00:00Z".
    out.sort_by(|a, b| b["at"].as_str().unwrap_or_default().cmp(a["at"].as_str().unwrap_or_default()));
    Ok(out)
}

async fn timeline(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(timeline_json(&st, &ctx, id).await?))
}

// ---------------------------------------------------------------------------
// Reminders (no company key: only plaintext dates, counts and addresses)
// ---------------------------------------------------------------------------

/// Emails each assignee when tasks come due: a timed task at its time, a date-only task on its day, then
/// once a day while overdue (`reminded_on`; a new due date, time or assignee re-arms it). The tasks are
/// claimed before the email goes, so with several instances each reminder is sent once. Returns emails sent.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    if st.mailer.is_none() {
        return Ok(0); // nothing is claimed: the reminders go out once mail is set up
    }
    let rows = sqlx::query(
        "WITH due AS (UPDATE crm_tasks t SET reminded_on = $1 FROM memberships m \
           WHERE m.company_id = t.company_id AND m.user_id = t.assignee_id AND NOT t.done AND t.deleted_at IS NULL \
           AND (m.valid_until IS NULL OR m.valid_until > now()) \
           AND t.due_date <= $1 AND (t.due_at IS NULL OR t.due_at <= now()) \
           AND (t.reminded_on IS NULL OR t.reminded_on < $1) RETURNING t.assignee_id) \
         SELECT u.email, count(*) AS n FROM due JOIN users u ON u.id = due.assignee_id GROUP BY u.email",
    )
    .bind(invoices::today())
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for r in rows {
        let (email, n): (String, i64) = (r.get("email"), r.get("n"));
        let body = format!(
            "You have {n} task(s) due or overdue in Fiscenvo. Open Sales → CRM → Tasks to see them.\n\n\
             لديك {n} مهمة مستحقة أو متأخرة في Fiscenvo. افتح المبيعات ← إدارة العملاء ← المهام لعرضها.{}",
            crate::mail::FOOTER
        );
        if crate::mail::send_later(st, vec![email], "Tasks due / مهام مستحقة".into(), body) {
            sent += 1;
        }
    }
    Ok(sent)
}

/// Task reminders every minute, so a task due at 16:00 reminds at 16:00 (housekeeping runs hourly).
pub async fn worker(st: AppState) {
    let mut life = st.work();
    loop {
        match crate::round(send_reminders(&st)).await {
            None | Some(Ok(0)) => {}
            Some(Ok(n)) => tracing::info!("sent {n} task reminder(s)"),
            Some(Err(e)) => tracing::warn!("task reminders failed: {e:?}"),
        }
        if crate::rest(&mut life, std::time::Duration::from_secs(60)).await {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "add_customer_note",
        description: "Add a note or log an activity (call, meeting, email) on a customer's timeline.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "customer": { "type": "string", "description": "customer id or name" },
                        "kind": { "type": "string", "enum": NOTE_KINDS }, "text": { "type": "string" } }),
                &["customer", "text"],
            )
        },
    },
    Tool {
        name: "list_customer_timeline",
        description: "A customer's timeline, newest first: notes, calls, meetings, deals, quotes, invoices, payments and contracts.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "customer": { "type": "string", "description": "customer id or name" }, "limit": { "type": "integer" } }),
                &["customer"],
            )
        },
    },
    Tool {
        name: "create_deal",
        description: "Create a sales deal (opportunity) on the pipeline. stage: a stage id from list_deals (default: the first open stage).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "title": { "type": "string" }, "customer": { "type": "string", "description": "customer id or name" },
                        "value": { "type": "string" }, "currency": { "type": "string", "description": "ISO 4217, default AED" },
                        "stage": { "type": "string" }, "expected_close": { "type": "string", "description": "YYYY-MM-DD" } }),
                &["title"],
            )
        },
    },
    Tool {
        name: "move_deal_stage",
        description: "Move a deal to another pipeline stage (by stage id or name), e.g. to won or lost.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "deal": { "type": "string", "description": "deal id or title" }, "stage": { "type": "string" } }),
                &["deal", "stage"],
            )
        },
    },
    Tool {
        name: "list_deals",
        description: "Deals on the pipeline with stage, value, probability, customer and owner, plus the pipeline's stages.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "stage": { "type": "string" }, "customer": { "type": "string", "description": "customer id or name" } }),
                &[],
            )
        },
    },
    Tool {
        name: "create_task",
        description: "Create a follow-up task with an optional due date or time, for the user or another member (by email), linked to a customer or deal. The assignee is reminded by email when it comes due. For \"in 5 hours\" use due_in_minutes.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "title": { "type": "string" }, "due_date": { "type": "string", "description": "YYYY-MM-DD, for a task due any time that day" },
                        "due_at": { "type": "string", "description": "date and time, ISO 8601 with offset (2026-12-12T16:00:00+04:00); without an offset it is UAE time" },
                        "due_in_minutes": { "type": "integer", "description": "due this many minutes from now (5 hours = 300)" },
                        "assignee_email": { "type": "string" }, "customer": { "type": "string", "description": "customer id or name" },
                        "deal": { "type": "string", "description": "deal id or title" }, "notes": { "type": "string" } }),
                &["title"],
            )
        },
    },
    Tool {
        name: "list_my_tasks",
        description: "The user's open tasks (overdue first), or including finished ones.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "include_done": { "type": "boolean" } }), &[]),
    },
];

/// A customer by id or name: an exact name (or legal name) first, then a unique partial match.
pub(crate) async fn find_customer(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Uuid> {
    find_customer_by(st, ctx, key, true).await
}

/// `loose`: also accept a unique partial name (never for deleting: "Gulf" must not pick "Royal Gulf").
pub(crate) async fn find_customer_by(st: &AppState, ctx: &CompanyCtx, key: &str, loose: bool) -> AppResult<Uuid> {
    if let Ok(id) = key.parse::<Uuid>() {
        return Ok(customers::load(&st.db, ctx, id).await?.id);
    }
    let key = key.trim().to_lowercase();
    if key.is_empty() {
        return Err(AppError::field("customer", "not_found"));
    }
    let all = customers::load_all(&st.db, ctx).await?;
    let unique = |hits: Vec<Uuid>| match hits.as_slice() {
        [] => None,
        [one] => Some(Ok(*one)),
        _ => Some(Err(AppError::field("customer", "ambiguous"))),
    };
    let exact = all
        .iter()
        .filter(|c| c.data.name.to_lowercase() == key || c.data.legal_name().to_lowercase() == key)
        .map(|c| c.id)
        .collect();
    let partial = || all.iter().filter(|c| c.data.name.to_lowercase().contains(&key)).map(|c| c.id).collect();
    unique(exact)
        .or_else(|| if loose { unique(partial()) } else { None })
        .unwrap_or_else(|| Err(AppError::field("customer", "not_found")))
}

async fn find_deal(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Uuid> {
    if let Ok(id) = key.parse::<Uuid>() {
        return Ok(load_deal(st, ctx, id).await?.id);
    }
    let key = key.trim().to_lowercase();
    let hits: Vec<Uuid> = load_deals(st, ctx)
        .await?
        .iter()
        .filter(|d| d.data.title.to_lowercase().contains(&key))
        .map(|d| d.id)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => Err(AppError::field("deal", "not_found")),
        _ => Err(AppError::field("deal", "ambiguous")),
    }
}

pub(crate) async fn call(
    st: &AppState,
    ctx: &CompanyCtx,
    name: &str,
    input: &Value,
    creation: Option<&str>,
) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| {
        input[k]
            .as_str()
            .map(str::to_string)
            .or_else(|| input[k].is_number().then(|| input[k].to_string()))
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
    };
    let card =
        |summary: String, link: String| Some(ChatAction { tool: name.into(), ok: true, summary, link: Some(link) });
    let result: AppResult<ToolOutput> = async {
        match name {
            "add_customer_note" => {
                let customer = find_customer(st, ctx, &s("customer").unwrap_or_default()).await?;
                let note = insert_note(
                    st,
                    ctx,
                    NoteIn {
                        customer_id: Some(customer),
                        deal_id: None,
                        kind: s("kind"),
                        text: s("text").unwrap_or_default(),
                    },
                )
                .await?;
                Ok((json!({ "added": note }), card("Note added".into(), format!("/c/{}/customers/{customer}", ctx.id))))
            }
            "list_customer_timeline" => {
                let customer = find_customer(st, ctx, &s("customer").unwrap_or_default()).await?;
                let limit = input["limit"].as_u64().unwrap_or(30).min(100) as usize;
                let mut events = timeline_json(st, ctx, customer).await?;
                events.truncate(limit);
                Ok((json!({ "events": events }), None))
            }
            "create_deal" => {
                let customer_id = match s("customer") {
                    Some(c) => Some(find_customer(st, ctx, &c).await?),
                    None => None,
                };
                let value = crate::agent::tool_decimal(input, "value", "value")?;
                let req = DealIn {
                    title: s("title").unwrap_or_default(),
                    customer_id,
                    value,
                    currency: s("currency"),
                    expected_close: s("expected_close"),
                    stage: s("stage"),
                    ..Default::default()
                };
                let d = insert_deal(st, ctx, req).await?;
                let link = format!("/c/{}/crm?deal={}", ctx.id, d["id"].as_str().unwrap_or_default());
                Ok((json!({ "created": d }), card(format!("Deal {}", d["title"].as_str().unwrap_or_default()), link)))
            }
            "move_deal_stage" => {
                let id = find_deal(st, ctx, &s("deal").unwrap_or_default()).await?;
                let wanted = s("stage").unwrap_or_default().to_lowercase();
                let stages = settings(st, ctx).await?.stages;
                let stage = stages
                    .iter()
                    .find(|x| x.id == wanted || x.name.to_lowercase() == wanted)
                    .ok_or_else(|| AppError::field("stage", "invalid"))?;
                let d = set_stage(st, ctx, id, &stage.id).await?;
                Ok((
                    json!({ "moved": d }),
                    card(format!("Deal moved to {}", stage.name), format!("/c/{}/crm?deal={id}", ctx.id)),
                ))
            }
            "list_deals" => {
                let customer = match s("customer") {
                    Some(c) => Some(find_customer(st, ctx, &c).await?),
                    None => None,
                };
                let mut deals = deals_json(st, ctx, customer, s("stage").as_deref()).await?;
                deals.truncate(100);
                Ok((json!({ "stages": settings(st, ctx).await?.stages, "deals": deals }), None))
            }
            "create_task" => {
                let assignee_id = match s("assignee_email") {
                    Some(email) => Some(
                        sqlx::query_scalar::<_, Uuid>(
                            "SELECT u.id FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
                             AND (m.valid_until IS NULL OR m.valid_until > now()) AND u.email = $2",
                        )
                        .bind(ctx.id)
                        .bind(email.to_lowercase())
                        .fetch_optional(&st.db)
                        .await?
                        .ok_or_else(|| AppError::field("assignee_email", "not_a_member"))?,
                    ),
                    None => None,
                };
                let customer_id = match s("customer") {
                    Some(c) => Some(find_customer(st, ctx, &c).await?),
                    None => None,
                };
                let deal_id = match s("deal") {
                    Some(d) => Some(find_deal(st, ctx, &d).await?),
                    None => None,
                };
                let due_at = match s("due_in_minutes") {
                    Some(m) => match m.parse::<i64>() {
                        Ok(m) if (1..=527_040).contains(&m) => {
                            Some(rfc3339(OffsetDateTime::now_utc() + Duration::minutes(m)))
                        }
                        _ => return Err(AppError::field("due_in_minutes", "invalid")),
                    },
                    None => s("due_at"),
                };
                let req = TaskIn {
                    title: s("title").unwrap_or_default(),
                    notes: s("notes"),
                    due_date: s("due_date"),
                    due_at,
                    assignee_id,
                    customer_id,
                    deal_id,
                    ..Default::default()
                };
                let t = insert_task_with_creation(st, ctx, req, creation).await?;
                Ok((
                    json!({ "created": t }),
                    card(
                        format!("Task: {}", t["title"].as_str().unwrap_or_default()),
                        format!("/c/{}/crm?tab=tasks", ctx.id),
                    ),
                ))
            }
            "list_my_tasks" => {
                let done = input["include_done"].as_bool().unwrap_or(false);
                let mut tasks = tasks_json(st, ctx, true, done).await?;
                tasks.truncate(100);
                Ok((json!({ "tasks": tasks }), None))
            }
            _ => unreachable!("checked above"),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_times_read_in_uae_time_and_overdue_by_the_minute() {
        let at = |s: &str| parse_due_at(s).map(rfc3339);
        assert_eq!(at("2026-12-12T16:00:00+04:00").as_deref(), Some("2026-12-12T16:00:00+04:00"));
        assert_eq!(at("2026-12-12T12:00:00.000Z").as_deref(), Some("2026-12-12T12:00:00Z"));
        assert_eq!(at("2026-12-12T16:00").as_deref(), Some("2026-12-12T16:00:00+04:00"), "no offset: UAE time");
        assert_eq!(at("2026-12-12T16:05:42+04:00").as_deref(), Some("2026-12-12T16:05:00+04:00"), "to the minute");
        let late = parse_due_at("2026-12-12T22:30:00Z").unwrap();
        assert_eq!(late.to_offset(UAE).date().to_string(), "2026-12-13", "the due date is the UAE day");
        assert_eq!(at("tomorrow"), None);
        assert_eq!(at("2026-12-12"), None, "a date alone is due_date");
        let now = parse_due_at("2026-12-12T16:00:00+04:00").unwrap();
        let day = |d: &str| v::parse_date(d);
        assert!(!overdue(day("2026-12-12"), None, now), "a date-only task is due all day");
        assert!(overdue(day("2026-12-11"), None, now));
        assert!(!overdue(day("2026-12-12"), Some(now + Duration::minutes(1)), now));
        assert!(overdue(day("2026-12-12"), Some(now - Duration::minutes(1)), now));
        assert!(!overdue(None, None, now));
    }

    #[test]
    fn pipeline_needs_open_won_and_lost_stages() {
        let mut s = Settings { stages: default_stages(), private_notes: false };
        assert!(check_settings(&s).is_ok());
        s.stages.retain(|x| x.kind != "lost");
        assert!(check_settings(&s).is_err());
        let mut dup = Settings { stages: default_stages(), private_notes: false };
        dup.stages[1].id = "lead".into();
        assert!(check_settings(&dup).is_err(), "stage ids are unique");
    }
}
