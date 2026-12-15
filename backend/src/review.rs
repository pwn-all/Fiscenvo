//! A review queue for records that did not come from an accountant at the keyboard: an API token, the
//! assistant, an import, an automation rule, or a member below accountant. The note is sealed. The audit
//! log stores the kind and the record id only.

use axum::extract::{Path, Query, State};
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::access::{self, Area};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Note {
    by: Uuid,
    at: String,
    text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Data {
    flagged_by: String,
    reason: Option<String>,
    notes: Vec<Note>,
    reviewed_by: Option<Uuid>,
    reviewed_at: Option<String>,
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "review_items.data",
    aad: "review_items",
    select: "SELECT record_id AS id, data FROM review_items WHERE company_id = $1",
    update: "UPDATE review_items SET data = $2 WHERE record_id = $1",
}];

/// The area a review kind belongs to. Unknown kinds are not listed.
pub fn area_of(kind: &str) -> Option<Area> {
    Some(match kind {
        "invoice" => Area::Sales,
        "expense" => Area::Purchases,
        "journal" => Area::Accounting,
        "bank_transaction" => Area::Bank,
        "payroll_run" => Area::Payroll,
        _ => return None,
    })
}

/// Flags `record` when it was written by a token, by `via` (agent, import, rule), or by a member below
/// accountant. An accountant at the keyboard is not flagged. A second flag on the same record is a no-op.
pub async fn consider(st: &AppState, ctx: &CompanyCtx, kind: &str, record: Uuid, via: Option<&str>) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    consider_in(&mut tx, ctx, kind, record, via).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn consider_in(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
    via: Option<&str>,
) -> AppResult<()> {
    let why = if let Some(via) = via {
        via.to_string()
    } else if ctx.auth.token.is_some() {
        "token".into()
    } else if ctx.role < Role::Accountant {
        "role".into()
    } else {
        return Ok(());
    };
    if area_of(kind).is_none() {
        return Ok(());
    }
    let data = Data { flagged_by: why, ..Default::default() };
    let inserted = sqlx::query(
        "INSERT INTO review_items (company_id, kind, record_id, data) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id, kind, record_id) DO NOTHING",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .bind(seal_doc(&ctx.dek, "review_items", record, &data))
    .execute(&mut *db)
    .await?
    .rows_affected();
    if inserted == 1 {
        ctx.audit_tx(db, "review.flagged", json!({ "kind": kind, "record_id": record })).await?;
    }
    Ok(())
}

/// Drops flags of records that have been purged. The trash holds no company key, so this matches the id only.
pub async fn forget(db: &sqlx::PgPool, ids: &[Uuid]) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM review_items WHERE record_id = ANY($1)").bind(ids).execute(db).await?;
    Ok(())
}

/// The member's role reaches the record's area and no restriction closes it (payroll is for owners and admins).
fn sees(ctx: &CompanyCtx, kind: &str, write: bool) -> bool {
    area_of(kind).is_some_and(|a| access::Scope::In(a, &[]).allows_member(ctx.role, &ctx.limits, write))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListQuery {
    open: Option<bool>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    let open = q.open.unwrap_or(true);
    let rows = sqlx::query(
        "SELECT kind, record_id, open, created_at, data FROM review_items \
         WHERE company_id = $1 AND ($2 = false OR open) ORDER BY created_at",
    )
    .bind(ctx.id)
    .bind(open)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        let kind: String = r.get("kind");
        if !sees(&ctx, &kind, false) {
            continue;
        }
        let id: Uuid = r.get("record_id");
        let data: Data = open_doc(&ctx.dek, "review_items", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        out.push(json!({
            "kind": kind, "record_id": id, "open": r.get::<bool, _>("open"),
            "flagged_by": data.flagged_by, "reason": data.reason, "notes": data.notes,
            "reviewed_by": data.reviewed_by, "reviewed_at": data.reviewed_at,
            "created_at": rfc3339(r.get("created_at")),
        }));
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateIn {
    reviewed: Option<bool>,
    note: Option<String>,
    mention: Option<Uuid>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, id)): Path<(Uuid, String, Uuid)>,
    Input(req): Input<UpdateIn>,
) -> AppResult<Json<Value>> {
    area_of(&kind).ok_or_else(AppError::not_found)?;
    if !sees(&ctx, &kind, true) {
        return Err(access::restricted());
    }
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query(
        "SELECT data, open FROM review_items WHERE company_id = $1 AND kind = $2 AND record_id = $3 FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(&kind)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut data: Data = open_doc(&ctx.dek, "review_items", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    let mut e = Errors::default();
    if let Some(text) = req.note.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        if text.chars().count() > 2000 {
            e.add("note", "too_long");
        }
        e.finish()?;
        data.notes.push(Note { by: ctx.auth.user_id, at: rfc3339(OffsetDateTime::now_utc()), text: text.to_string() });
    } else {
        e.finish()?;
    }
    let open = if req.reviewed == Some(true) {
        data.reviewed_by = Some(ctx.auth.user_id);
        data.reviewed_at = Some(rfc3339(OffsetDateTime::now_utc()));
        false
    } else {
        row.get::<bool, _>("open")
    };
    sqlx::query("UPDATE review_items SET data = $4, open = $5 WHERE company_id = $1 AND kind = $2 AND record_id = $3")
        .bind(ctx.id)
        .bind(&kind)
        .bind(id)
        .bind(seal_doc(&ctx.dek, "review_items", id, &data))
        .bind(open)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if req.reviewed == Some(true) {
        ctx.audit(&st.db, "review.reviewed", json!({ "kind": kind, "record_id": id })).await;
    }
    if let Some(who) = req.mention {
        crate::crm::ensure_task(
            &st,
            &ctx,
            &format!("review:{kind}:{id}:{who}"),
            "Review note mentions you",
            crate::invoices::today(),
            Some(who),
        )
        .await?;
    }
    Ok(Json(json!({
        "kind": kind, "record_id": id, "open": open, "reviewed_by": data.reviewed_by,
        "reviewed_at": data.reviewed_at, "notes": data.notes,
    })))
}

/// Open items this member can see: kinds only, nothing decrypted.
async fn open_count(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    if ctx.role < Role::Viewer {
        return Ok(0);
    }
    let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM review_items WHERE company_id = $1 AND open")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    Ok(kinds.iter().filter(|k| sees(ctx, k, false)).count())
}

/// The nav badge (`GET /review/count`): read on every page change, so a count, not the records (an auditor's reads of
/// records are logged; a count is polling, `CompanyCtx` extractor).
async fn count(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "open": open_count(&st, &ctx).await? })))
}

/// Open items this member can see, as one bell line (a count, no record body).
pub async fn bell(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let n = open_count(st, ctx).await?;
    if n == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![json!({
        "code": "review_open", "n": n, "tone": "warn",
        "href": format!("/c/{}/review", ctx.id),
    })])
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/review", get(list))
        .route("/api/companies/{cid}/review/count", get(count))
        .route("/api/companies/{cid}/review/{kind}/{id}", axum::routing::put(update))
}
