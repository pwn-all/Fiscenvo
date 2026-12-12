//! The practice view for accountants and owners of several companies: every company the signed-in
//! person belongs to, with what needs attention (tax deadlines, overdue receivables, approvals,
//! drafts). Each company is read with the session's own keys, so a person sees exactly their own
//! memberships. Browser sessions only.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::auth::Auth;
use crate::company::{self, CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::{AppState, filings, invoices, rfc3339};

/// Companies listed per request, and read at the same time.
const MAX: usize = 200;
const PARALLEL: usize = 4;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/practice", get(practice))
}

async fn practice(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Value>> {
    if auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    st.guard.hit(&format!("practice:{}", auth.user_id), 30, 60).await?;
    let list = company::list_for_user(&st, &auth).await?;
    let total = list.len();
    let sem = Arc::new(Semaphore::new(PARALLEL));
    let mut set = JoinSet::new();
    for (i, c) in list.into_iter().take(MAX).enumerate() {
        let (st, auth, sem) = (st.clone(), auth.clone(), sem.clone());
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            (i, row(&st, auth, c).await)
        });
    }
    let mut rows: Vec<(usize, Value)> = Vec::with_capacity(total.min(MAX));
    while let Some(done) = set.join_next().await {
        rows.push(done.map_err(|e| AppError::internal(e.to_string()))?);
    }
    rows.sort_by_key(|(i, _)| *i);
    Ok(Json(json!({
        "companies": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "total": total, "truncated": total > MAX,
    })))
}

/// One company's line; a company whose key this person cannot open yet is listed without figures.
async fn row(st: &AppState, auth: Auth, c: Value) -> Value {
    let base = json!({ "id": c["id"], "name": c["name"], "role": c["role"] });
    let Some(id) = c["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else { return base };
    let figures = if c["has_key"] == false { Err(AppError::forbidden()) } else { summary(st, auth, id).await };
    let mut out = base;
    match figures {
        Ok(Value::Object(f)) => {
            out.as_object_mut().expect("object").extend(f);
            out["available"] = json!(true);
        }
        _ => out["available"] = json!(false),
    }
    out
}

/// The next unfiled period of a kind: the earliest due date that is not filed yet.
fn next_due(periods: &Value) -> Value {
    periods
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["status"] != "filed")
        .min_by(|a, b| a["due_date"].as_str().cmp(&b["due_date"].as_str()))
        .map(|p| {
            json!({ "period_start": p["period_start"], "due_date": p["due_date"], "days_left": p["days_left"],
                    "status": p["status"], "state": p["state"] })
        })
        .unwrap_or(Value::Null)
}

async fn summary(st: &AppState, auth: Auth, id: Uuid) -> AppResult<Value> {
    let ctx = CompanyCtx::load(st, auth, id).await?;
    ctx.require(Role::Viewer)?; // a cashier sees no figures
    // The figures come from sales, purchases, tax and the bank (`access.rs`).
    use crate::access::{Area::*, Scope};
    if !Scope::In(Reports, &[Sales, Purchases, Tax, Bank]).allows(&ctx.limits, false) {
        return Err(crate::access::restricted());
    }
    let dash = invoices::dashboard_data(st, &ctx).await?;
    let tax = filings::overview_data(st, &ctx).await?;
    // Expenses waiting for a decision only matter to those who decide (owners and admins).
    let approvals: i64 = if ctx.role >= Role::Admin {
        sqlx::query_scalar(
            "SELECT count(*) FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval = 'pending'",
        )
        .bind(id)
        .fetch_one(&st.db)
        .await?
    } else {
        0
    };
    let last_import: Option<OffsetDateTime> =
        sqlx::query("SELECT max(created_at) AS at FROM bank_imports WHERE company_id = $1")
            .bind(id)
            .fetch_one(&st.db)
            .await?
            .get("at");
    Ok(json!({
        "ai_enabled": ctx.ai_enabled,
        "receivable": dash["receivable"], "overdue": dash["overdue"], "overdue_count": dash["overdue_count"],
        "draft_count": dash["draft_count"],
        "tax_configured": tax["configured"], "vat": next_due(&tax["vat"]), "ct": next_due(&tax["ct"]),
        "approvals": approvals,
        "last_bank_import": last_import.map(rfc3339),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn next_due_skips_filed_periods() {
        let periods = json!([
            { "period_start": "2026-10-01", "due_date": "2027-01-28", "status": "open", "state": "current", "days_left": 48 },
            { "period_start": "2026-07-01", "due_date": "2026-10-28", "status": "filed", "state": "done", "days_left": -44 },
            { "period_start": "2026-04-01", "due_date": "2026-07-28", "status": "approved", "state": "overdue", "days_left": -136 },
        ]);
        assert_eq!(super::next_due(&periods)["period_start"], "2026-04-01", "the overdue unfiled one comes first");
        assert_eq!(super::next_due(&json!([])), serde_json::Value::Null);
    }
}
