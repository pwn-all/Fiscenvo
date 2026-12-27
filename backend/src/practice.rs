//! The practice view for accountants and owners of several companies: every company the signed-in
//! person belongs to, with what needs attention (tax deadlines, overdue receivables, approvals,
//! drafts). Each company is read with the session's own keys, so a person sees exactly their own
//! memberships. Browser sessions only.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Month, OffsetDateTime};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::auth::Auth;
use crate::company::{self, CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::Input;
use crate::{AppState, filings, invoices, rfc3339};

/// Companies listed per request, and read at the same time.
const MAX: usize = 200;
const PARALLEL: usize = 4;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/practice", get(practice))
        .route("/api/practice/jobs", post(generate_jobs))
        .route("/api/practice/board", get(board))
        .route("/api/practice/template-copy", post(template_copy))
        .route("/api/practice/requests", post(bulk_requests))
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
    audit_read(st, &ctx, "/api/practice").await;
    let dash = invoices::receivables(&invoices::load_all(st, &ctx).await?, None, invoices::today());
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
        "excise": next_due(&tax["excise"]),
        "wps": json!({ "due_date": next_wps(invoices::today()).to_string() }),
        // Pension contributions are payable by the 15th of the month after (Decree-Law 57/2023 Art. 12).
        "gpssa": json!({ "due_date": next_gpssa(invoices::today()).to_string() }),
        "notices": tax["notices"],
        "approvals": approvals,
        "last_bank_import": last_import.map(rfc3339),
    }))
}

/// An auditor's read of a company through the practice view, as the company's own routes log theirs (`CompanyCtx`).
async fn audit_read(st: &AppState, ctx: &CompanyCtx, path: &str) {
    if ctx.auditor {
        ctx.audit(&st.db, "auditor.read", json!({ "path": path })).await;
    }
}

/// Ministerial Resolution 340/2026: wages are due on the 1st of the next month. On the 1st, that day.
fn next_wps(today: Date) -> Date {
    let first = Date::from_calendar_date(today.year(), today.month(), 1).expect("day 1");
    if today == first { today } else { crate::payroll::wps::payday(first) }
}

/// The 15th of this month, or of the next month once the 15th has passed.
fn next_gpssa(today: Date) -> Date {
    let fifteenth = Date::from_calendar_date(today.year(), today.month(), 15).expect("day 15");
    if today <= fifteenth {
        fifteenth
    } else {
        let (y, m) = match today.month().next() {
            Month::January => (today.year() + 1, Month::January),
            m => (today.year(), m),
        };
        Date::from_calendar_date(y, m, 15).expect("day 15")
    }
}

fn month_end(today: Date) -> Date {
    let (y, m) = match today.month().next() {
        Month::January => (today.year() + 1, Month::January),
        m => (today.year(), m),
    };
    Date::from_calendar_date(y, m, 1).expect("day 1").previous_day().expect("month end")
}

fn session_only(auth: &Auth) -> AppResult<()> {
    if auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct JobsIn {
    companies: Vec<Uuid>,
    kinds: Vec<String>,
}

/// One task per company and kind, for the next unfiled period. A second call finds the same source.
async fn generate_jobs(State(st): State<AppState>, auth: Auth, Input(req): Input<JobsIn>) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let mut tasks = Vec::new();
    for cid in req.companies {
        let ctx = CompanyCtx::load(&st, auth.clone(), cid).await?;
        ctx.require(Role::Accountant)?;
        // Not a company route, so the area map does not see it: jobs are CRM tasks.
        ctx.need(crate::access::Area::Crm, true)?;
        let tax = filings::overview_data(&st, &ctx).await?;
        let today = invoices::today();
        for kind in &req.kinds {
            let Some((period, due, title)) = job_of(kind, &tax, today) else { continue };
            let source = format!("practice:{kind}:{period}");
            let id = crate::crm::ensure_task(&st, &ctx, &source, &title, due, None).await?;
            tasks.push(json!({
                "id": id, "company_id": cid, "kind": kind, "due_date": due.to_string(), "source": source,
            }));
        }
    }
    Ok(Json(json!({ "tasks": tasks })))
}

fn job_of(kind: &str, tax: &Value, today: Date) -> Option<(String, Date, String)> {
    let month = format!("{}-{:02}", today.year(), u8::from(today.month()));
    match kind {
        "vat" | "ct" | "excise" => {
            let n = next_due(&tax[kind]);
            let due = crate::validate::parse_date(n["due_date"].as_str()?)?;
            let name = match kind {
                "vat" => "VAT",
                "ct" => "Corporate Tax",
                _ => "Excise",
            };
            Some((n["period_start"].as_str().unwrap_or("").to_string(), due, format!("File the {name} return")))
        }
        "wps" => {
            let due = next_wps(today);
            Some((due.to_string(), due, "WPS payday".into()))
        }
        "gpssa" => {
            let due = next_gpssa(today);
            Some((due.to_string(), due, "GPSSA contribution".into()))
        }
        "reconciliation" => Some((month, month_end(today), "Monthly reconciliation".into())),
        "close" => Some((month.clone(), month_end(today), "Monthly close".into())),
        "pack" => Some((month, month_end(today), "Management pack".into())),
        _ => None,
    }
}

/// Tasks whose source starts with `practice:`, read with each membership's own key.
async fn board(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let list = company::list_for_user(&st, &auth).await?;
    let mut rows = Vec::new();
    for c in list {
        let Some(id) = c["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else { continue };
        if c["has_key"] == false {
            rows.push(json!({ "id": id, "name": c["name"], "available": false }));
            continue;
        }
        let Ok(ctx) = CompanyCtx::load(&st, auth.clone(), id).await else {
            rows.push(json!({ "id": id, "name": c["name"], "available": false }));
            continue;
        };
        // A role or a restriction without CRM (a cashier, an employee, `crm: none`) sees no tasks of that company.
        let crm = crate::access::Scope::In(crate::access::Area::Crm, &[]).allows_member(ctx.role, &ctx.limits, false);
        if crm {
            audit_read(&st, &ctx, "/api/practice/board").await;
        }
        let all =
            if crm { crate::crm::tasks_json(&st, &ctx, false, true).await.unwrap_or_default() } else { Vec::new() };
        let tasks: Vec<Value> =
            all.into_iter().filter(|t| t["source"].as_str().unwrap_or("").starts_with("practice:")).collect();
        rows.push(json!({ "id": id, "name": c["name"], "available": true, "tasks": tasks }));
    }
    Ok(Json(json!({ "companies": rows })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CopyIn {
    from: Uuid,
    to: Uuid,
    parts: Vec<String>,
}

/// Copies the named parts of one company's setup onto another and re-seals them with the target key.
async fn template_copy(State(st): State<AppState>, auth: Auth, Input(req): Input<CopyIn>) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let from = CompanyCtx::load(&st, auth.clone(), req.from).await?;
    let to = CompanyCtx::load(&st, auth.clone(), req.to).await?;
    from.require(Role::Admin)?;
    to.require(Role::Admin)?;
    if from.id == to.id {
        return Err(AppError::field("to", "invalid"));
    }
    // As the company routes of the same records (`access::route_scope`), on both sides, before anything is copied.
    use crate::access::{Area::*, Scope};
    let mut needed = vec![Scope::In(Settings, &[])];
    for part in &req.parts {
        needed.push(match part.as_str() {
            "accounts" => Scope::In(Accounting, &[]),
            "fields" | "rules" => Scope::In(Settings, &[]),
            "folders" => Scope::In(Files, &[]),
            "packs" => Scope::In(Reports, &crate::access::Area::ALL),
            _ => return Err(AppError::field("parts", "invalid")),
        });
    }
    if needed.iter().any(|s| !s.allows(&from.limits, false) || !s.allows(&to.limits, true)) {
        return Err(crate::access::restricted());
    }
    let mut copied = Vec::new();
    for part in &req.parts {
        match part.as_str() {
            "accounts" => copy_accounts(&st, &from, &to).await?,
            "fields" => copy_fields(&st, &from, &to).await?,
            "rules" => copy_rules(&st, &from, &to).await?,
            "folders" => copy_folders(&st, &from, &to).await?,
            _ => copy_packs(&st, &from, &to).await?,
        }
        copied.push(part.clone());
    }
    from.audit(&st.db, "practice.template_copied", json!({ "to": to.id, "parts": copied })).await;
    to.audit(&st.db, "practice.template_copied", json!({ "from": from.id, "parts": copied })).await;
    Ok(Json(json!({ "copied": copied })))
}

async fn copy_accounts(st: &AppState, from: &CompanyCtx, to: &CompanyCtx) -> AppResult<()> {
    let src = crate::ledger::settings(st, from).await?;
    let mut tx = to.begin(&st.db).await?;
    // Read and rewritten under the chart's lock: an account or dimension saved meanwhile is kept.
    crate::ledger::lock_chart(&mut tx, to).await?;
    let mut dst = crate::ledger::settings(st, to).await?;
    // Bank accounts, cards and role codes are part of the destination chart too.
    let mut taken: std::collections::HashSet<_> =
        crate::ledger::full_chart(st, to, &dst).await?.into_iter().map(|a| a.code).collect();
    dst.accounts.extend(src.accounts.into_iter().filter(|a| taken.insert(a.code.clone())));
    crate::ledger::save_settings(&mut tx, to, &dst).await?;
    tx.commit().await?;
    Ok(())
}

async fn copy_fields(st: &AppState, from: &CompanyCtx, to: &CompanyCtx) -> AppResult<()> {
    let src = crate::custom_fields::load(st, from).await?;
    crate::custom_fields::add_missing(st, to, src).await
}

// Stable per source row and destination, including parent and report references. The unique index
// arbitrates concurrent copies and DO NOTHING preserves edits made at the destination.
fn copy_id(to: &CompanyCtx, id: Uuid) -> Uuid {
    let digest = crate::crypto::sha256(format!("practice:{}:{id}", to.id).as_bytes());
    uuid::Builder::from_custom_bytes(digest[..16].try_into().unwrap()).into_uuid()
}

async fn copy_rules(st: &AppState, from: &CompanyCtx, to: &CompanyCtx) -> AppResult<()> {
    let rows = sqlx::query("SELECT id, object, event, data FROM automation_rules WHERE company_id = $1")
        .bind(from.id)
        .fetch_all(&st.db)
        .await?;
    let mut tx = to.begin(&st.db).await?;
    for r in &rows {
        let id: Uuid = r.get("id");
        let mut data: Value = open_doc(&from.dek, "automation_rules", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        data["active"] = json!(false);
        // shortcut: a copied rule keeps filters that name the template company's own records. It arrives switched
        // off: its emails, webhooks and assignees were the template's, so an admin of the target turns it on.
        let nid = copy_id(to, id);
        sqlx::query(
            "INSERT INTO automation_rules (id, company_id, created_by, object, event, active, data) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (id) DO NOTHING",
        )
        .bind(nid)
        .bind(to.id)
        .bind(to.auth.user_id)
        .bind(r.get::<String, _>("object"))
        .bind(r.get::<String, _>("event"))
        .bind(false)
        .bind(seal_doc(&to.dek, "automation_rules", nid, &data))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn copy_folders(st: &AppState, from: &CompanyCtx, to: &CompanyCtx) -> AppResult<()> {
    let tree = crate::files::Tree::load(st, from, false).await?;
    let mut rows =
        sqlx::query("SELECT id, parent_id, data FROM file_folders WHERE company_id = $1 AND deleted_at IS NULL")
            .bind(from.id)
            .fetch_all(&st.db)
            .await?;
    // A folder closed to this member stays out, with everything below it.
    rows.retain(|r| tree.reaches(from, Some(r.get("id")), false));
    let mut map: std::collections::HashMap<Uuid, Uuid> = std::collections::HashMap::new();
    for r in &rows {
        let id = r.get("id");
        map.insert(id, copy_id(to, id));
    }
    let mut tx = to.begin(&st.db).await?;
    crate::files::lock_hierarchy(&mut tx, to).await?;
    let mut created = Vec::new();
    for r in &rows {
        let id: Uuid = r.get("id");
        let mut data: crate::files::FolderData =
            open_doc(&from.dek, "file_folders", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        data.members.clear();
        // The destination generates its own managed archive.
        data.managed_archive = false;
        let nid = map[&id];
        let parent: Option<Uuid> = r.get("parent_id");
        let inserted=sqlx::query("INSERT INTO file_folders (id, company_id, parent_id, data) VALUES ($1, $2, $3, $4) ON CONFLICT (id) DO NOTHING")
            .bind(nid)
            .bind(to.id)
            .bind(parent.and_then(|p| map.get(&p).copied()))
            .bind(seal_doc(&to.dek, "file_folders", nid, &data))
            .execute(&mut *tx)
            .await?;
        if inserted.rows_affected() != 0 {
            created.push(nid);
        }
    }
    crate::files::finish_folder_copy(&mut tx, to, &created).await?;
    tx.commit().await?;
    Ok(())
}

async fn copy_packs(st: &AppState, from: &CompanyCtx, to: &CompanyCtx) -> AppResult<()> {
    let reports = sqlx::query("SELECT id, data FROM custom_reports WHERE company_id = $1")
        .bind(from.id)
        .fetch_all(&st.db)
        .await?;
    let packs = sqlx::query("SELECT id, next_run, data FROM report_packs WHERE company_id = $1")
        .bind(from.id)
        .fetch_all(&st.db)
        .await?;
    let mut map: std::collections::HashMap<Uuid, Uuid> = std::collections::HashMap::new();
    let mut tx = to.begin(&st.db).await?;
    for r in &reports {
        let id: Uuid = r.get("id");
        let data: Value = open_doc(&from.dek, "custom_reports", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let nid = copy_id(to, id);
        map.insert(id, nid);
        sqlx::query(
            "INSERT INTO custom_reports (id, company_id, data) VALUES ($1, $2, $3) ON CONFLICT (id) DO NOTHING",
        )
        .bind(nid)
        .bind(to.id)
        .bind(seal_doc(&to.dek, "custom_reports", nid, &data))
        .execute(&mut *tx)
        .await?;
    }
    for r in &packs {
        let id: Uuid = r.get("id");
        let mut data: crate::packs::PackDef =
            open_doc(&from.dek, "report_packs", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        data.reports = data.reports.iter().filter_map(|id| map.get(id).copied()).collect();
        data.members.clear();
        data.emails.clear();
        let nid = copy_id(to, id);
        sqlx::query("INSERT INTO report_packs (id, company_id, next_run, data) VALUES ($1, $2, $3, $4) ON CONFLICT (id) DO NOTHING")
            .bind(nid)
            .bind(to.id)
            .bind(r.get::<Date, _>("next_run"))
            .bind(seal_doc(&to.dek, "report_packs", nid, &data))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RequestsIn {
    companies: Vec<Uuid>,
    title: String,
    message: Option<String>,
    name: Option<String>,
    email: Option<String>,
}

/// Asks each company for the same document. Below admin is refused.
async fn bulk_requests(
    State(st): State<AppState>,
    auth: Auth,
    Input(req): Input<RequestsIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let mut made = Vec::new();
    for cid in req.companies {
        let ctx = CompanyCtx::load(&st, auth.clone(), cid).await?;
        ctx.require(Role::Admin)?;
        ctx.need(crate::access::Area::Files, true)?;
        let out = crate::files::links::create_request(
            &st,
            &ctx,
            crate::files::links::RequestIn {
                title: req.title.clone(),
                message: req.message.clone(),
                name: req.name.clone().or_else(|| Some(ctx.auth.name.clone())),
                email: req.email.clone(),
                ..Default::default()
            },
        )
        .await?;
        made.push(json!({ "company_id": cid, "id": out["id"] }));
    }
    Ok(Json(json!({ "requests": made })))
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

    #[test]
    fn due_dates_roll_over_the_year() {
        use time::macros::date;
        assert_eq!(super::next_gpssa(date!(2026 - 12 - 15)), date!(2026 - 12 - 15));
        assert_eq!(super::next_gpssa(date!(2026 - 12 - 16)), date!(2027 - 01 - 15));
        assert_eq!(super::next_gpssa(date!(2026 - 06 - 30)), date!(2026 - 07 - 15));
        assert_eq!(super::month_end(date!(2026 - 12 - 01)), date!(2026 - 12 - 31));
        assert_eq!(super::month_end(date!(2028 - 02 - 10)), date!(2028 - 02 - 29));
        let (period, due, title) = super::job_of("close", &json!({}), date!(2026 - 12 - 15)).unwrap();
        assert_eq!((period.as_str(), due, title.as_str()), ("2026-12", date!(2026 - 12 - 31), "Monthly close"));
        assert!(super::job_of("vat", &json!({ "vat": [] }), date!(2026 - 12 - 15)).is_none(), "nothing due");
        assert!(super::job_of("audit", &json!({}), date!(2026 - 12 - 15)).is_none());
    }
}
