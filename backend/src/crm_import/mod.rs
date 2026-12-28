//! Moving a CRM over from another app (docs/CRM-IMPORT.md): Salesforce, HubSpot, Zoho CRM, Pipedrive,
//! Dynamics 365 Sales, Freshsales, Bitrix24, Kommo or any CSV. Export files are read and mapped in the
//! browser and sent as one normalised [`Bundle`]; API connections read the same bundle here, in the
//! background (`apis`). Either way one plan (the dry run) and one transaction write customers, deals,
//! timeline notes and tasks, and remember every source id in `migration_records` (source `crm:<app>:<account hash>`),
//! so running the import again brings nothing twice.

mod apis;

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::crm::{DealData, NoteData, Stage, StageChange, TaskData};
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::{self as v, Input};
use crate::{AppState, crm, crypto, customers, invoices, io, rfc3339};

/// Apps with a file preset in the web app; `other` is any CSV mapped by hand.
pub const SOURCES: [&str; 9] =
    ["salesforce", "hubspot", "zoho", "pipedrive", "dynamics", "freshsales", "bitrix24", "kommo", "other"];
/// Apps read through their API: with a token the user creates, or (Salesforce) the company's own OAuth app.
pub const APIS: [&str; 6] = ["hubspot", "pipedrive", "freshsales", "bitrix24", "kommo", "salesforce"];
const AAD: &str = "crm_imports";
const NOTE_MAX: usize = 10_000;

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "crm_imports.data",
    aad: "crm_imports",
    select: "SELECT id, data FROM crm_imports WHERE company_id = $1",
    update: "UPDATE crm_imports SET data = $2 WHERE id = $1",
}];

// ---------------------------------------------------------------------------
// The other app's data, normalised (the same shape from files and from APIs)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Bundle {
    pub accounts: Vec<Account>,
    pub contacts: Vec<Contact>,
    pub deals: Vec<Deal>,
    /// Notes and logged calls, meetings and emails: the timeline.
    pub notes: Vec<Activity>,
    /// To-dos; a done call, meeting or email among them is history and goes to the timeline.
    pub tasks: Vec<Activity>,
    /// The other app's users, so an owner given by id reads as an email (Salesforce `OwnerId`).
    pub users: Vec<User>,
    /// The other app's stages, so a stage given by id reads as its name and kind.
    pub stages: Vec<SrcStage>,
    /// What could not be read (shown in the report).
    pub problems: Vec<String>,
}

/// A company (account, organisation).
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub trn: String,
    pub email: String,
    pub phone: String,
    pub website: String,
    pub street: String,
    pub city: String,
    pub region: String,
    pub postal_code: String,
    pub country: String,
}

/// A person, at a company (`account` by id or `account_name`) or on their own.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Contact {
    pub id: String,
    pub name: String,
    pub first_name: String,
    pub last_name: String,
    pub title: String,
    pub email: String,
    pub phone: String,
    pub account: String,
    pub account_name: String,
    pub street: String,
    pub city: String,
    pub region: String,
    pub postal_code: String,
    pub country: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Deal {
    pub id: String,
    pub title: String,
    pub account: String,
    pub account_name: String,
    pub contact: String,
    pub contact_name: String,
    pub amount: String,
    pub currency: String,
    /// Stage id or name.
    pub stage: String,
    /// "open", "won" or "lost" when the other app says so apart from the stage (Pipedrive, Salesforce).
    pub status: String,
    /// When it is expected to close, else when it did.
    pub close_date: String,
    /// When it was won or lost, where the app says that apart from the expected day.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub closed_date: String,
    pub owner: String,
    pub description: String,
    pub created: String,
}

/// A note, call, meeting, email or task with what it belongs to.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Activity {
    pub id: String,
    /// note, call, meeting, email or task.
    pub kind: String,
    pub subject: String,
    pub body: String,
    /// When it happened (notes) or is due (tasks).
    pub date: String,
    pub done: bool,
    pub account: String,
    pub account_name: String,
    pub contact: String,
    pub contact_name: String,
    pub deal: String,
    pub deal_name: String,
    /// A link of unknown type (Salesforce `WhatId`/`ParentId`): a deal, account or contact id.
    pub parent: String,
    /// The same by name (Zoho "Related To", Dynamics "Regarding"): a deal title, company or person.
    pub parent_name: String,
    pub owner: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcStage {
    pub id: String,
    pub name: String,
    /// open, won, lost or empty when unknown.
    pub kind: String,
}

// ---------------------------------------------------------------------------
// A connection to another app's API (sealed row)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct JobData {
    /// A stable account identifier, never the API credential.
    account: Option<String>,
    /// API token or key; for Bitrix24 the inbound webhook URL.
    token: Option<String>,
    /// The account's host (Pipedrive, Freshsales, Kommo) or the Salesforce login host.
    host: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    /// PKCE code verifier (Salesforce).
    verifier: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    instance_url: Option<String>,
    bundle: Option<Bundle>,
    error: Option<String>,
    result: Option<Value>,
}

impl JobData {
    /// Forgets every credential (after the read, or when the connection fails).
    fn forget(&mut self) {
        self.token = None;
        self.client_secret = None;
        self.verifier = None;
        self.access_token = None;
        self.refresh_token = None;
    }
}

struct Job {
    id: Uuid,
    source: String,
    status: String,
    state_hash: Option<Vec<u8>>,
    data: JobData,
}

async fn load_job(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Job> {
    let r = sqlx::query(
        "SELECT source, status, state_hash, data FROM crm_imports WHERE id = $1 AND company_id = $2 AND expires_at > now()",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Job {
        id,
        source: r.get("source"),
        status: r.get("status"),
        state_hash: r.get("state_hash"),
        data: open_doc(&ctx.dek, AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
    })
}

async fn write_job(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, j: &Job) -> AppResult<()> {
    sqlx::query(
        "UPDATE crm_imports SET status = $3, state_hash = $4, data = $5, updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(j.id)
    .bind(ctx.id)
    .bind(&j.status)
    .bind(&j.state_hash)
    .bind(seal_doc(&ctx.dek, AAD, j.id, &j.data))
    .execute(tx)
    .await?;
    Ok(())
}

async fn save_job(st: &AppState, ctx: &CompanyCtx, j: &Job) -> AppResult<()> {
    // Under the company-key check: a rotation meanwhile must not get a row sealed with the old key.
    let mut tx = ctx.begin(&st.db).await?;
    write_job(&mut tx, ctx, j).await?;
    tx.commit().await?;
    Ok(())
}

/// Imports run in a signed-in session only: never through an API token, the assistant or a messenger.
/// Files need what entering the same records by hand needs (accountant); a connection to another app
/// hands over its credentials and reads the whole CRM, so it is for owners and admins.
fn guard(ctx: &CompanyCtx, min: Role) -> AppResult<()> {
    ctx.require(min)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let base = "/api/companies/{cid}/crm/import";
    Router::new()
        .route(base, get(overview).post(import))
        .route(&format!("{base}/connect"), post(connect))
        .route(&format!("{base}/jobs/{{id}}"), get(job_status).delete(cancel))
        .route(&format!("{base}/jobs/{{id}}/callback"), post(callback))
}

pub(crate) fn redirect_uri(st: &AppState) -> String {
    format!("{}/crm/import/callback", st.cfg.public_url)
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    guard(&ctx, Role::Accountant)?;
    let current: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, source, status FROM crm_imports WHERE company_id = $1 AND expires_at > now() \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    let totals: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT split_part(source, ':', 2), count(*), count(*) FILTER(WHERE split_part(source, ':', 3)='') \
        FROM migration_records WHERE company_id = $1 AND source LIKE 'crm:%' GROUP BY 1",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!({
        "apis": APIS,
        "redirect_uri": redirect_uri(&st),
        "current": current.map(|(id, source, status)| json!({ "id": id, "source": source, "status": status })),
        "imported": totals.iter().map(|(app,n,_)|(app,n)).collect::<BTreeMap<_,_>>(),
        "unscoped": totals.iter().filter(|(_,_,n)|*n>0).map(|(app,_,n)|(app,n)).collect::<BTreeMap<_,_>>(),
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConnectIn {
    source: String,
    /// API token or key; Bitrix24: the inbound webhook URL.
    token: String,
    /// Pipedrive, Freshsales or Kommo account address; Salesforce My Domain.
    host: String,
    client_id: String,
    client_secret: String,
    /// Salesforce sandbox (test.salesforce.com).
    sandbox: bool,
}

async fn connect(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<ConnectIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    guard(&ctx, Role::Admin)?;
    let mut data = JobData::default();
    let mut e = v::Errors::default();
    if !APIS.contains(&req.source.as_str()) {
        e.add("source", "invalid");
    }
    let secret = |e: &mut v::Errors, field: &str, s: &str| {
        if s.is_empty() {
            e.add(field, "required");
        } else if s.len() > 2000 || s.chars().any(char::is_whitespace) {
            e.add(field, "invalid");
        }
    };
    match req.source.as_str() {
        "salesforce" => {
            secret(&mut e, "client_id", &req.client_id);
            secret(&mut e, "client_secret", &req.client_secret);
            data.client_id = Some(req.client_id.clone());
            data.client_secret = Some(req.client_secret.clone());
            data.host = Some(if req.host.is_empty() {
                if req.sandbox { "test.salesforce.com" } else { "login.salesforce.com" }.to_string()
            } else {
                match apis::vendor_host(&req.host, &[".my.salesforce.com"]) {
                    Some(h) => h,
                    None => {
                        e.add("host", "invalid");
                        String::new()
                    }
                }
            });
        }
        "bitrix24" => match apis::bitrix_webhook(&req.token) {
            Some(url) => data.token = Some(url),
            None => e.add("token", if req.token.is_empty() { "required" } else { "invalid" }),
        },
        source => {
            secret(&mut e, "token", &req.token);
            data.token = Some(req.token.clone());
            let suffixes: &[&str] = match source {
                "freshsales" => &[".myfreshworks.com", ".freshsales.io"],
                "kommo" => &[".kommo.com", ".amocrm.ru", ".amocrm.com"],
                "pipedrive" => &[".pipedrive.com"],
                _ => &[],
            };
            if !suffixes.is_empty() {
                match apis::vendor_host(&req.host, suffixes) {
                    Some(h) => data.host = Some(h),
                    None => e.add("host", if req.host.is_empty() { "required" } else { "invalid" }),
                }
            }
        }
    }
    e.finish()?;
    st.guard.hit(&format!("crm-import:{}", ctx.id), 20, 3600).await?;
    // One connection at a time per company.
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("DELETE FROM crm_imports WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    let id = Uuid::now_v7();
    let oauth = req.source == "salesforce";
    let state = crypto::b64u(&crypto::random_bytes::<32>());
    if oauth {
        data.verifier = Some(crypto::b64u(&crypto::random_bytes::<32>()));
    }
    sqlx::query(
        "INSERT INTO crm_imports (id, company_id, user_id, source, status, state_hash, data, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now() + interval '24 hours')",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(&req.source)
    .bind(if oauth { "connecting" } else { "fetching" })
    .bind(oauth.then(|| crypto::sha256(state.as_bytes()).to_vec()))
    .bind(seal_doc(&ctx.dek, AAD, id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "crm.import_connected", json!({ "source": req.source })).await;
    let job = Job { id, source: req.source.clone(), status: "fetching".into(), state_hash: None, data };
    let authorize_url = if oauth {
        Some(apis::salesforce_authorize_url(&st, &job.data, &state))
    } else {
        read_in_background(st, ctx, job);
        None
    };
    let status = if oauth { "connecting" } else { "fetching" };
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "status": status, "authorize_url": authorize_url }))))
}

/// Reading takes a while (paging, rate limits): it finishes in the background and the page polls the
/// job. The company key stays in this task's memory only while it runs; the credentials are forgotten
/// as soon as the data is read.
fn read_in_background(st: AppState, ctx: CompanyCtx, mut job: Job) {
    tokio::spawn(async move {
        match apis::fetch(&st, &job.source, &mut job.data).await {
            Ok(bundle) => {
                job.status = "ready".into();
                job.data.bundle = Some(bundle);
                job.data.forget();
            }
            Err(e) => fail(&st, &ctx, &mut job, &e).await,
        }
        if let Err(e) = save_job(&st, &ctx, &job).await {
            // Typically the company key was rotated meanwhile: the job goes, with the credentials still sealed in it.
            tracing::warn!("crm import {} could not be saved: {e:?}", job.id);
            let _ = sqlx::query("DELETE FROM crm_imports WHERE id = $1").bind(job.id).execute(&st.db).await;
        }
    });
}

/// What the page shows when a connection fails; internal errors stay in the server log.
async fn fail(st: &AppState, ctx: &CompanyCtx, job: &mut Job, e: &AppError) {
    job.status = "failed".into();
    job.data.error = Some(match e {
        AppError::Api { message, .. } => message.chars().take(300).collect(),
        AppError::Validation(fields) => fields.iter().map(|(f, c)| format!("{f}: {c}")).collect::<Vec<_>>().join(", "),
        AppError::Internal(detail) => {
            tracing::warn!("crm import failed: {detail}");
            "internal error".into()
        }
    });
    job.data.forget();
    ctx.audit(&st.db, "crm.import_failed", json!({ "source": job.source })).await;
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CallbackIn {
    state: String,
    code: String,
    error: Option<String>,
}

/// Salesforce sends the browser back with a code: check the state, exchange the code, start reading.
async fn callback(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CallbackIn>,
) -> AppResult<Json<Value>> {
    guard(&ctx, Role::Admin)?;
    let mut job = load_job(&st, &ctx, id).await?;
    let fresh = sqlx::query_scalar::<_, bool>(
        "SELECT user_id = $3 AND updated_at > now() - interval '30 minutes' FROM crm_imports WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    let expected = job.state_hash.clone().unwrap_or_default();
    if job.status != "connecting" || !fresh || !crypto::ct_eq(&expected, &crypto::sha256(req.state.as_bytes())) {
        return Err(AppError::conflict("invalid_state", "This sign-in link expired; connect again"));
    }
    // Single use, claimed before the code exchange: a second callback with the same state stops here
    // instead of failing the import the first one is reading.
    let claimed = sqlx::query(
        "UPDATE crm_imports SET state_hash = NULL WHERE id = $1 AND company_id = $2 AND status = 'connecting' \
         AND state_hash = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&expected)
    .execute(&st.db)
    .await?;
    if claimed.rows_affected() == 0 {
        return Err(AppError::conflict("invalid_state", "This sign-in link expired; connect again"));
    }
    job.state_hash = None;
    if req.error.is_some() || req.code.is_empty() {
        let e = AppError::conflict("access_denied", "Access was not granted in the other app");
        fail(&st, &ctx, &mut job, &e).await;
        save_job(&st, &ctx, &job).await?;
        return Err(e);
    }
    if let Err(e) = apis::salesforce_exchange(&st, &mut job.data, &req.code).await {
        fail(&st, &ctx, &mut job, &e).await;
        save_job(&st, &ctx, &job).await?;
        return Err(e);
    }
    job.status = "fetching".into();
    save_job(&st, &ctx, &job).await?;
    read_in_background(st, ctx, job);
    Ok(Json(json!({ "id": id, "status": "fetching" })))
}

async fn job_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    guard(&ctx, Role::Admin)?;
    let j = load_job(&st, &ctx, id).await?;
    let counts = j.data.bundle.as_ref().map(|b| {
        json!({ "accounts": b.accounts.len(), "contacts": b.contacts.len(), "deals": b.deals.len(),
                "notes": b.notes.len(), "tasks": b.tasks.len() })
    });
    Ok(Json(json!({ "id": j.id, "source": j.source, "status": j.status, "error": j.data.error,
                    "counts": counts, "result": j.data.result })))
}

async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    guard(&ctx, Role::Admin)?;
    sqlx::query("DELETE FROM crm_imports WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportIn {
    source: String,
    namespace: String,
    adopt_legacy: Option<bool>,
    /// Salesforce omits CurrencyIsoCode in a single-currency organisation.
    source_currency: String,
    /// The mapped files.
    bundle: Option<Bundle>,
    /// Or what a connection read.
    job: Option<Uuid>,
    /// Source stage (as the report names it) → our stage id.
    stages: HashMap<String, String>,
    /// Source owner (as the report names it) → member.
    owners: HashMap<String, Uuid>,
    dry_run: bool,
}

async fn import(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ImportIn>) -> AppResult<Json<Value>> {
    guard(&ctx, if req.job.is_some() { Role::Admin } else { Role::Accountant })?;
    // One import per company at a time, so each plans against what the previous one wrote.
    let lease = match req.dry_run {
        true => None,
        false => Some(
            crate::try_lock(&st.db, &format!("crm-import:{}", ctx.id))
                .await?
                .ok_or_else(|| AppError::conflict("busy", "Another import is running for this company"))?,
        ),
    };
    let result = import_locked(&st, &ctx, req).await;
    // Released on every path: a refused import must not leave the next one waiting for a dropped lease.
    if let Some(l) = lease {
        l.release().await;
    }
    result
}

async fn import_locked(st: &AppState, ctx: &CompanyCtx, mut req: ImportIn) -> AppResult<Json<Value>> {
    let (source, bundle, mut job) = match (req.job, req.bundle.take()) {
        (Some(id), _) => {
            let j = load_job(st, ctx, id).await?;
            if j.status != "ready" {
                return Err(AppError::conflict("import_not_ready", "The data is not ready to import"));
            }
            let b = j.data.bundle.clone().unwrap_or_default();
            (j.source.clone(), b, Some(j))
        }
        (None, Some(b)) => {
            if !SOURCES.contains(&req.source.as_str()) {
                return Err(AppError::field("source", "invalid"));
            }
            (req.source.clone(), b, None)
        }
        (None, None) => return Err(AppError::field("bundle", "required")),
    };
    let account = if let Some(j) = &job {
        // Older reads may have discarded the account along with their credentials.
        j.data
            .account
            .as_deref()
            .ok_or_else(|| AppError::conflict("import_not_ready", "Reconnect to identify the source account"))?
    } else {
        let mut errors = v::Errors::default();
        errors.text("namespace", req.namespace.trim(), 1, 200);
        errors.finish()?;
        req.namespace.trim()
    };
    let scope = Scope::new(st, ctx, &source, account, req.adopt_legacy).await?;
    let p = plan(st, ctx, &scope, &bundle, &req).await?;
    if req.dry_run {
        return Ok(Json(json!({ "dry_run": true, "report": p.report })));
    }
    // New customers are records of the sales area: creating them needs full sales access.
    if !p.customers.is_empty() {
        ctx.need(crate::access::Area::Sales, true)?;
    }
    let counts = p.report["counts"].clone();
    if let Some(j) = job.as_mut() {
        j.status = "done".into();
        j.data.bundle = None;
        j.data.result = Some(counts.clone());
    }
    apply(st, ctx, &p, job.as_ref()).await?;
    ctx.audit(&st.db, "crm.imported", json!({ "source": source, "counts": counts })).await;
    Ok(Json(json!({ "dry_run": false, "result": counts })))
}

// ---------------------------------------------------------------------------
// Plan: what the bundle becomes here
// ---------------------------------------------------------------------------

struct Member {
    id: Uuid,
    name: String,
    email: String,
}

/// Members who can own deals and tasks (not employees or cashiers, like `crm::is_member`).
async fn members(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Member>> {
    let rows = sqlx::query(
        "SELECT u.id, u.name, u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND m.role NOT IN ('employee', 'cashier') ORDER BY u.name",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().map(|r| Member { id: r.get("id"), name: r.get("name"), email: r.get("email") }).collect())
}

/// Previous imports recorded only the app. Moving that history to an account requires
/// explicit confirmation because the external ids themselves are ambiguous.
struct Scope {
    source: String,
    tag: String,
    adopt: Option<String>,
}

impl Scope {
    async fn new(st: &AppState, ctx: &CompanyCtx, source: &str, account: &str, adopt: Option<bool>) -> AppResult<Self> {
        let legacy = format!("crm:{source}");
        let hash = crypto::hex(&crypto::sha256(fold(account).as_bytes()));
        let tag = format!("{legacy}:{hash}");
        let old: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM migration_records WHERE company_id=$1 AND source=$2)")
                .bind(ctx.id)
                .bind(&legacy)
                .fetch_one(&st.db)
                .await?;
        if old && adopt.is_none() {
            return Err(AppError::field("adopt_legacy", "required"));
        }
        let claim = adopt == Some(true);
        if claim {
            let used: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM migration_records WHERE company_id=$1 AND source=$2)")
                    .bind(ctx.id)
                    .bind(&tag)
                    .fetch_one(&st.db)
                    .await?;
            if !old || used {
                return Err(AppError::conflict(
                    "changed",
                    "Previous records cannot be moved to this account. Reload the import",
                ));
            }
        }
        Ok(Self { source: source.into(), tag, adopt: claim.then_some(legacy) })
    }
}

struct Plan {
    tag: String,
    adopt: Option<String>,
    report: Value,
    customers: Vec<(Uuid, CustomerData)>,
    index: io::CustomerIndex,
    deals: Vec<(Uuid, DealData, OffsetDateTime)>,
    notes: Vec<(Uuid, NoteData, OffsetDateTime)>,
    /// (id, data, assignee, due date, due time, done)
    #[allow(clippy::type_complexity)]
    tasks: Vec<(Uuid, TaskData, Uuid, Option<Date>, Option<OffsetDateTime>, bool)>,
    records: Vec<(&'static str, String, Uuid)>,
}

/// A name lookup that refuses to guess: a name two records share links to neither.
struct Names<T>(HashMap<String, Option<T>>);

impl<T: Copy + PartialEq> Names<T> {
    fn new() -> Self {
        Self(HashMap::new())
    }
    fn add(&mut self, name: &str, value: T) {
        let k = fold(name);
        if k.is_empty() {
            return;
        }
        let slot = self.0.entry(k).or_insert(Some(value));
        if *slot != Some(value) {
            *slot = None;
        }
    }
    fn get(&self, name: &str) -> Option<T> {
        self.0.get(&fold(name)).copied().flatten()
    }
    /// Two records have this name.
    fn shared(&self, name: &str) -> bool {
        self.0.get(&fold(name)) == Some(&None)
    }
}

fn fold(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Everything the plan has decided so far, for the links between objects.
struct Builder {
    tag: String,
    done: HashMap<(String, String), Uuid>,
    live: HashSet<Uuid>,
    index: io::CustomerIndex,
    customers: Vec<(Uuid, CustomerData)>,
    accounts: HashMap<String, Uuid>,
    account_names: Names<Uuid>,
    contacts: HashMap<String, Uuid>,
    contact_names: Names<Uuid>,
    /// Source deal → (our deal, its customer).
    deals: HashMap<String, (Uuid, Option<Uuid>)>,
    /// Deals already here → their customer, for links to deals imported by an earlier run.
    deal_customer: HashMap<Uuid, Option<Uuid>>,
    deal_names: Names<(Uuid, Option<Uuid>)>,
    records: Vec<(&'static str, String, Uuid)>,
    counts: BTreeMap<&'static str, usize>,
    problems: BTreeMap<&'static str, usize>,
}

impl Builder {
    fn count(&mut self, k: &'static str) {
        *self.counts.entry(k).or_default() += 1;
    }
    fn problem(&mut self, k: &'static str) {
        *self.problems.entry(k).or_default() += 1;
    }
    /// Imported before: Some(target) when it is still there.
    fn recorded(&self, kind: &str, key: &str) -> Option<Option<Uuid>> {
        self.done.get(&(kind.to_string(), key.to_string())).map(|t| Some(*t).filter(|t| self.live.contains(t)))
    }
    /// Planned in this run: the same source key again (overlapping export files) counts as already there.
    fn remember(&mut self, kind: &'static str, key: String, target: Uuid) {
        self.done.insert((kind.to_string(), key.clone()), target);
        self.records.push((kind, key, target));
    }
    /// An existing customer with the same TRN or name, or a new one; none when several fit.
    fn customer(&mut self, d: CustomerData) -> Option<Uuid> {
        match self.index.find(&d) {
            Ok(None) => {}
            Ok(Some(id)) => {
                self.count("customers_matched");
                return Some(id);
            }
            Err(_) => {
                self.problem("customer_ambiguous");
                return None;
            }
        }
        let id = Uuid::now_v7();
        self.index.add(&d, id);
        self.live.insert(id);
        self.customers.push((id, d));
        self.count("customers");
        Some(id)
    }
    /// A company named in a contact or deal without its own record: an existing customer, or a new one.
    fn company(&mut self, name: &str) -> Option<Uuid> {
        let name: String = name.trim().chars().take(200).collect();
        if name.is_empty() {
            return None;
        }
        // A deal's "potential customer" can be a person (Dynamics): one of the contacts, else a company.
        if let Some(id) = self.account_names.get(&name).or_else(|| self.contact_names.get(&name)) {
            return Some(id);
        }
        if self.account_names.shared(&name) {
            return None; // which of the companies of this name is not said, and it is no new one
        }
        let d = CustomerData {
            kind: "business".into(),
            name: name.clone(),
            legal_name: Some(name.clone()),
            ..Default::default()
        };
        let id = self.customer(finish(d, ""))?;
        self.account_names.add(&name, id);
        Some(id)
    }
    /// What an earlier run made of this source id (a later file links to it by id alone).
    fn prior(&self, kind: &str, id: &str) -> Option<Uuid> {
        Some(id.trim()).filter(|i| !i.is_empty()).and_then(|i| self.recorded(kind, i)).flatten()
    }
    fn account(&self, id: &str, name: &str) -> Option<Uuid> {
        by_id(&self.accounts, id).or_else(|| self.prior("account", id)).or_else(|| self.account_names.get(name))
    }
    fn contact(&self, id: &str, name: &str) -> Option<Uuid> {
        by_id(&self.contacts, id).or_else(|| self.prior("contact", id)).or_else(|| self.contact_names.get(name))
    }
    fn deal(&self, id: &str, name: &str) -> Option<(Uuid, Option<Uuid>)> {
        by_id(&self.deals, id)
            .or_else(|| self.prior("deal", id).map(|d| (d, self.deal_customer.get(&d).copied().flatten())))
            .or_else(|| self.deal_names.get(name))
    }
    /// Where an imported record came from, kept in it for traceability.
    fn source(&self, kind: &str, key: &str) -> Option<String> {
        Some(format!("{}:{kind}:{key}", self.tag))
    }
}

/// A record planned in this run, by the other app's id; rows without one (filed under "") link by name only.
fn by_id<T: Copy>(map: &HashMap<String, T>, id: &str) -> Option<T> {
    Some(id.trim()).filter(|i| !i.is_empty()).and_then(|i| map.get(i)).copied()
}

/// The other app's id, or a fingerprint of the whole row when the export has no ids: a second run of the
/// same file still finds it, and rows that differ in any field (a link, an owner) stay two records.
pub(crate) fn key(id: &str, row: &impl Serialize) -> String {
    let id = id.trim();
    if !id.is_empty() {
        return id.chars().take(200).collect();
    }
    let row = serde_json::to_string(row).unwrap_or_default();
    let h = crypto::hex(&crypto::sha256(row.to_lowercase().as_bytes()));
    format!("h:{}", &h[..32])
}

fn cut(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect::<String>().trim_end().to_string()
}

fn opt(s: &str) -> Option<String> {
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A timestamp that says its offset: RFC 3339, or Salesforce's `+0000`.
fn moment(s: &str) -> Option<OffsetDateTime> {
    let s = s.trim();
    let sign = s
        .len()
        .checked_sub(5)
        .filter(|i| matches!(s.as_bytes()[*i], b'+' | b'-') && s.as_bytes()[i + 1..].iter().all(u8::is_ascii_digit));
    let colon = sign.map(|i| format!("{}:{}", &s[..i + 3], &s[i + 3..]));
    let parse = |s: &str| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok();
    parse(s).or_else(|| parse(&colon?))
}

/// A date or timestamp in the forms the apps write (RFC 3339, or a date first).
pub(crate) fn when(s: &str) -> Option<OffsetDateTime> {
    moment(s).or_else(|| Some(v::parse_date(s.trim().get(..10)?)?.midnight().assume_utc()))
}

/// The day of a date, or the UAE day of a timestamp: 21:00 UTC is 01:00 of the next day here.
pub(crate) fn day(s: &str) -> Option<Date> {
    match moment(s) {
        Some(at) => v::parse_date(&at.checked_to_offset(crate::crm::UAE)?.date().to_string()),
        None => v::parse_date(s.trim().get(..10)?),
    }
}

/// Phone numbers to E.164; UAE numbers written the local way (050…, 04…) get +971.
pub(crate) fn phone(s: &str) -> Option<String> {
    let mut p: String = v::latin_digits(s).chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
    if let Some(rest) = p.strip_prefix("00") {
        p = format!("+{rest}");
    } else if let Some(rest) = p.strip_prefix('0') {
        p = format!("+971{rest}");
    } else if p.starts_with("971") {
        p = format!("+{p}");
    }
    v::is_phone(&p).then_some(p)
}

/// ISO country code from a code or an English name; None when unknown (the user picks it).
pub(crate) fn country(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() == 2 && t.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Some(t.to_ascii_uppercase());
    }
    let k: String = t.to_lowercase().chars().filter(char::is_ascii_alphabetic).collect();
    const NAMES: &[(&str, &str)] = &[
        ("unitedarabemirates", "AE"),
        ("uae", "AE"),
        ("emirates", "AE"),
        ("saudiarabia", "SA"),
        ("ksa", "SA"),
        ("oman", "OM"),
        ("qatar", "QA"),
        ("bahrain", "BH"),
        ("kuwait", "KW"),
        ("egypt", "EG"),
        ("jordan", "JO"),
        ("lebanon", "LB"),
        ("india", "IN"),
        ("pakistan", "PK"),
        ("bangladesh", "BD"),
        ("srilanka", "LK"),
        ("philippines", "PH"),
        ("china", "CN"),
        ("hongkong", "HK"),
        ("singapore", "SG"),
        ("japan", "JP"),
        ("unitedkingdom", "GB"),
        ("uk", "GB"),
        ("greatbritain", "GB"),
        ("england", "GB"),
        ("ireland", "IE"),
        ("unitedstates", "US"),
        ("unitedstatesofamerica", "US"),
        ("usa", "US"),
        ("us", "US"),
        ("canada", "CA"),
        ("germany", "DE"),
        ("france", "FR"),
        ("italy", "IT"),
        ("spain", "ES"),
        ("netherlands", "NL"),
        ("switzerland", "CH"),
        ("turkey", "TR"),
        ("turkiye", "TR"),
        ("russia", "RU"),
        ("australia", "AU"),
        ("southafrica", "ZA"),
        ("nigeria", "NG"),
        ("kenya", "KE"),
        ("iran", "IR"),
        ("iraq", "IQ"),
    ];
    NAMES.iter().find(|(n, _)| *n == k).map(|(_, c)| c.to_string())
}

fn emirate(region: &str, city: &str) -> Option<String> {
    const E: &[(&str, &str)] = &[
        ("abudhabi", "AUH"),
        ("auh", "AUH"),
        ("dubai", "DXB"),
        ("dxb", "DXB"),
        ("sharjah", "SHJ"),
        ("shj", "SHJ"),
        ("ajman", "AJM"),
        ("ajm", "AJM"),
        ("ummalquwain", "UAQ"),
        ("ummalqaiwain", "UAQ"),
        ("uaq", "UAQ"),
        ("rasalkhaimah", "RAK"),
        ("rak", "RAK"),
        ("fujairah", "FUJ"),
        ("fuj", "FUJ"),
    ];
    [region, city].iter().find_map(|s| {
        let k: String = s.to_lowercase().chars().filter(char::is_ascii_alphabetic).collect();
        E.iter().find(|(n, _)| *n == k).map(|(_, c)| c.to_string())
    })
}

/// Normalises a customer built from another app. Values our checks refuse (a local phone number we
/// cannot place, a malformed email) are kept in its notes rather than lost; an address in a country we
/// cannot name keeps an empty country for the user to pick.
fn finish(mut d: CustomerData, raw_country: &str) -> CustomerData {
    let mut kept = Vec::new();
    if let Some(e) = d.email.take() {
        if v::is_email(&e.to_lowercase()) {
            d.email = Some(e);
        } else {
            kept.push(format!("Email: {e}"));
        }
    }
    if let Some(p) = d.phone.take() {
        match phone(&p) {
            Some(ok) => d.phone = Some(ok),
            None => kept.push(format!("Phone: {p}")),
        }
    }
    let code = country(raw_country);
    d.address.country = code.clone().unwrap_or_default();
    if d.address.country == "AE" || raw_country.trim().is_empty() {
        d.address.emirate = emirate(d.address.region.as_deref().unwrap_or(""), &d.address.city);
        if d.address.emirate.is_some() || d.address.country == "AE" {
            d.address.region = None;
        }
    }
    if let Some(n) = d.notes.take() {
        kept.insert(0, n);
    }
    d.notes = Some(cut(&kept.join("\n"), 2000)).filter(|n| !n.is_empty());
    d.normalize();
    if code.is_none() && !raw_country.trim().is_empty() {
        d.address.country = String::new(); // unknown: not silently the UAE
    }
    d
}

pub(crate) fn account_customer(a: &Account) -> Option<CustomerData> {
    let name = cut(&a.name, 200);
    if name.is_empty() {
        return None;
    }
    // A number that is no TRN is kept in the notes, as `finish` keeps an email or phone it cannot use.
    let (trn, other) =
        v::trn_in(&a.trn).map_or_else(|text| (None, Some(format!("TRN: {}", cut(&text, 60)))), |t| (t, None));
    let website = opt(&a.website).map(|w| format!("Website: {}", cut(&w, 200)));
    let notes: Vec<String> = website.into_iter().chain(other).collect();
    let mut d = CustomerData {
        kind: "business".into(),
        name: name.clone(),
        legal_name: Some(name),
        trn,
        email: opt(&a.email),
        phone: opt(&a.phone),
        notes: Some(notes.join("\n")).filter(|n| !n.is_empty()),
        ..Default::default()
    };
    d.address.street = cut(&a.street, 200);
    d.address.city = cut(&a.city, 100);
    d.address.region = opt(&cut(&a.region, 100));
    d.address.postal_code = opt(&cut(&a.postal_code, 20));
    Some(finish(d, &a.country))
}

fn full_name(c: &Contact) -> String {
    let n = if c.name.trim().is_empty() {
        format!("{} {}", c.first_name.trim(), c.last_name.trim())
    } else {
        c.name.clone()
    };
    cut(&n, 200)
}

/// The elements a note or an email is written with. Anything else after a "<" is what somebody typed.
const HTML: &str = " a abbr address article aside audio b base big blockquote body br button caption center cite code col \
    colgroup dd del details div dl dt em fieldset figcaption figure font footer form h1 h2 h3 h4 h5 h6 head header hr html i \
    iframe img input ins kbd label legend li link main map mark meta nav o:p object ol option p picture pre q s samp section \
    select small source span strike strong style sub summary sup svg table tbody td textarea tfoot th thead time title tr tt u \
    ul var video wbr ";

/// The HTML tag `s` starts with, without its brackets: a known element, bare or with attributes (`name=`), a comment or
/// a doctype. `None` where the "<" is text ("price < 5000", "<Omar>", "a <b and c> d").
fn html_tag(s: &str) -> Option<&str> {
    let rest = s.strip_prefix('<')?;
    let tag = &rest[..rest.find(['<', '>']).filter(|i| rest.as_bytes()[*i] == b'>')?];
    let lower = tag.get(..8).unwrap_or(tag).to_ascii_lowercase();
    if lower.starts_with("!--") || lower == "!doctype" {
        return Some(tag);
    }
    let inner = tag.strip_prefix('/').unwrap_or(tag).trim_end_matches('/').trim_end();
    let (name, attributes) = inner.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((inner, ""));
    let known = !name.is_empty() && HTML.contains(&format!(" {} ", name.to_ascii_lowercase()));
    (known && (attributes.trim().is_empty() || attributes.contains('='))).then_some(tag)
}

/// Text from another app or a received message, which may be HTML (HubSpot, Pipedrive): tags dropped, their line breaks
/// kept, common entities decoded. What is no tag stays as it was written.
pub(crate) fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let (mut rest, mut html) = (s, false);
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(tag) = html_tag(rest) else {
            out.push('<');
            rest = &rest[1..];
            continue;
        };
        html = true;
        rest = &rest[tag.len() + 2..];
        let name: String = tag.trim_start_matches('/').chars().take_while(char::is_ascii_alphanumeric).collect();
        if ["br", "p", "div", "li", "tr", "h1", "h2", "h3"].contains(&name.to_lowercase().as_str()) {
            out.push('\n');
        }
    }
    out.push_str(rest);
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    if !html {
        return out.trim().to_string();
    }
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    lines.join("\n").split("\n\n\n").collect::<Vec<_>>().join("\n\n").trim().to_string()
}

fn note_kind(kind: &str) -> &'static str {
    match kind.trim().to_lowercase().as_str() {
        "call" | "calls" | "phone" | "phone_call" | "phonecall" | "phone call" => "call",
        "meeting" | "meetings" | "event" | "events" | "appointment" | "lunch" => "meeting",
        "email" | "emails" | "e-mail" | "mail" | "listemail" => "email",
        "task" | "tasks" | "todo" | "to-do" | "deadline" => "task",
        _ => "note",
    }
}

/// Words that say a stage is won or lost, in the names the apps use ("Closed Won", "closedlost",
/// Kommo's "Successfully realized", Bitrix24's semantic codes).
fn stage_kind_of(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let words: Vec<&str> = n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    if has(&["closedwon", "won", "win", "successful", "successfully", "success"]) && !has(&["unsuccessful"]) {
        "won"
    } else if has(&[
        "closedlost",
        "lost",
        "lose",
        "dead",
        "cancelled",
        "canceled",
        "rejected",
        "unsuccessful",
        "fail",
        "failed",
        "junk",
    ]) {
        "lost"
    } else {
        ""
    }
}

/// Our stage for theirs: the same name, else by kind, else by the usual words, else the first open stage.
fn suggest_stage(ours: &[Stage], name: &str, kind: &str) -> String {
    let first = |k: &str| ours.iter().find(|s| s.kind == k).map(|s| s.id.clone()).unwrap_or_default();
    let n = name.trim().to_lowercase();
    if let Some(s) = ours.iter().find(|s| !n.is_empty() && (s.id == n || s.name.to_lowercase() == n)) {
        return s.id.clone();
    }
    match kind {
        "won" | "lost" => return first(kind),
        _ => {}
    }
    let open: Vec<&Stage> = ours.iter().filter(|s| s.kind == "open").collect();
    let by_words: [(&[&str], &str); 4] = [
        (&["negotiat", "contract", "commit", "decision", "review"], "negotiation"),
        (&["proposal", "propos", "quote", "quotation", "pricing", "offer"], "proposal"),
        (&["qualif", "discovery", "needs", "demo", "presentation", "analysis"], "qualified"),
        (&["lead", "new", "prospect", "appointment", "contact", "inbound", "initial"], "lead"),
    ];
    for (words, id) in by_words {
        if words.iter().any(|w| n.contains(w))
            && let Some(s) = open.iter().find(|s| s.id == id)
        {
            return s.id.clone();
        }
    }
    first("open")
}

async fn plan(st: &AppState, ctx: &CompanyCtx, scope: &Scope, b: &Bundle, req: &ImportIn) -> AppResult<Plan> {
    let source = &scope.source;
    let tag = scope.adopt.as_ref().unwrap_or(&scope.tag);
    let done: HashMap<(String, String), Uuid> = sqlx::query_as::<_, (String, String, String)>(
        "SELECT kind, source_id, target FROM migration_records WHERE company_id = $1 AND source = $2",
    )
    .bind(ctx.id)
    .bind(tag)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .filter_map(|(k, s, t)| Some(((k, s), t.parse().ok()?)))
    .collect();
    let settings = crm::settings(st, ctx).await?;
    let members = members(st, ctx).await?;
    let me = ctx.auth.user_id;
    let existing = customers::load_all(&st.db, ctx).await?;
    // Deals imported before: their customer, for notes that come later.
    let mut live: HashSet<Uuid> = existing.iter().map(|c| c.id).collect();
    let mut deal_customer: HashMap<Uuid, Option<Uuid>> = HashMap::new();
    for r in sqlx::query("SELECT id, data FROM crm_deals WHERE company_id = $1 AND deleted_at IS NULL")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?
    {
        let id: Uuid = r.get("id");
        let d: DealData = open_doc(&ctx.dek, "crm_deals", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        deal_customer.insert(id, d.customer_id);
        live.insert(id);
    }
    let mut x = Builder {
        tag: source.clone(),
        done,
        live,
        index: io::CustomerIndex::new(&existing),
        customers: Vec::new(),
        accounts: HashMap::new(),
        account_names: Names::new(),
        contacts: HashMap::new(),
        contact_names: Names::new(),
        deals: HashMap::new(),
        deal_customer,
        deal_names: Names::new(),
        records: Vec::new(),
        counts: BTreeMap::new(),
        problems: b.problems.iter().map(|p| (problem_code(p), 1)).collect(),
    };
    for c in &existing {
        x.account_names.add(&c.data.name, c.id);
        if let Some(l) = &c.data.legal_name {
            x.account_names.add(l, c.id);
        }
    }

    // Owners: the other app's user (by id, email or name) → a member, matched on email, then name.
    let users: HashMap<&str, &User> = b.users.iter().map(|u| (u.id.as_str(), u)).collect();
    let mut owner_rows: BTreeMap<String, usize> = BTreeMap::new();
    for o in b.deals.iter().map(|d| &d.owner).chain(b.notes.iter().chain(&b.tasks).map(|a| &a.owner)) {
        if !o.trim().is_empty() {
            *owner_rows.entry(o.trim().to_string()).or_default() += 1;
        }
    }
    let mut owners: HashMap<String, Option<Uuid>> = HashMap::new();
    let mut owner_report = Vec::new();
    for (raw, n) in &owner_rows {
        let u = users.get(raw.as_str());
        let email =
            u.map(|u| u.email.clone()).filter(|e| !e.is_empty()).or_else(|| raw.contains('@').then(|| raw.clone()));
        let name = u.map(|u| u.name.clone()).filter(|e| !e.is_empty()).unwrap_or_else(|| raw.clone());
        let suggested = members
            .iter()
            .find(|m| email.as_ref().is_some_and(|e| m.email.eq_ignore_ascii_case(e.trim())))
            .or_else(|| members.iter().find(|m| fold(&m.name) == fold(&name)))
            .map(|m| m.id);
        let target = req.owners.get(raw).copied().filter(|id| members.iter().any(|m| m.id == *id)).or(suggested);
        owners.insert(raw.clone(), target);
        let label = match (&email, u) {
            (Some(e), Some(u)) if !u.name.is_empty() => format!("{} <{e}>", u.name),
            (Some(e), _) => e.clone(),
            _ => name,
        };
        owner_report
            .push(json!({ "source": raw, "label": label, "records": n, "suggested": suggested, "target": target }));
    }
    let owner = |raw: &str| owners.get(raw.trim()).copied().flatten();
    let name_of = |id: Uuid| members.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_default();

    // Stages: by the name the other app shows; a deal won or lost apart from its stage (Pipedrive keeps
    // the last stage) shows as "Won" / "Lost".
    let src_stages: HashMap<String, &SrcStage> = b
        .stages
        .iter()
        .flat_map(|s| [(s.id.trim().to_lowercase(), s), (s.name.trim().to_lowercase(), s)])
        .filter(|(k, _)| !k.is_empty())
        .collect();
    let stage_of = |d: &Deal| -> (String, &'static str) {
        let s = src_stages.get(&d.stage.trim().to_lowercase());
        let label = s
            .map(|s| s.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| d.stage.trim().to_string());
        let own: &'static str = match s.map(|s| s.kind.as_str()) {
            Some("won") => "won",
            Some("lost") => "lost",
            Some("open") => "open",
            _ => stage_kind_of(&label),
        };
        match d.status.trim().to_lowercase().as_str() {
            "won" if own != "won" => ("Won".into(), "won"),
            "lost" if own != "lost" => ("Lost".into(), "lost"),
            _ => (label, own),
        }
    };
    let mut stage_rows: BTreeMap<String, (usize, &'static str)> = BTreeMap::new();
    for d in &b.deals {
        let (label, kind) = stage_of(d);
        stage_rows.entry(label).or_insert((0, kind)).0 += 1;
    }
    let mut stage_target: HashMap<String, String> = HashMap::new();
    let mut stage_report = Vec::new();
    for (label, (n, kind)) in &stage_rows {
        let suggested = suggest_stage(&settings.stages, label, kind);
        let target = req
            .stages
            .get(label)
            .filter(|t| settings.stages.iter().any(|s| &s.id == *t))
            .cloned()
            .unwrap_or_else(|| suggested.clone());
        stage_target.insert(label.clone(), target.clone());
        stage_report
            .push(json!({ "source": label, "kind": kind, "deals": n, "suggested": suggested, "target": target }));
    }

    // Accounts → customers.
    for a in &b.accounts {
        let k = key(&a.id, a);
        if let Some(t) = x.recorded("account", &k) {
            if let Some(t) = t {
                x.accounts.insert(a.id.trim().to_string(), t);
                x.account_names.add(&a.name, t);
            }
            x.count("already");
            continue;
        }
        let Some(d) = account_customer(a) else {
            x.problem("account_without_name");
            continue;
        };
        let Some(id) = x.customer(d) else { continue };
        x.accounts.insert(a.id.trim().to_string(), id);
        x.account_names.add(&a.name, id);
        x.remember("account", k, id);
    }

    // Contacts: a person at a company is a note on its timeline (and fills its email and phone when
    // new); a person on their own is an individual customer.
    let mut notes: Vec<(Uuid, NoteData, OffsetDateTime)> = Vec::new();
    let now = OffsetDateTime::now_utc();
    let me_name = name_of(me);
    for c in &b.contacts {
        let name = full_name(c);
        let k = key(&c.id, c);
        let register = |x: &mut Builder, id: Uuid| {
            x.contacts.insert(c.id.trim().to_string(), id);
            x.contact_names.add(&name, id);
            x.contact_names.add(&c.email, id);
        };
        if let Some(t) = x.recorded("contact", &k) {
            if let Some(t) = t {
                register(&mut x, t);
            }
            x.count("already");
            continue;
        }
        if name.is_empty() && c.email.trim().is_empty() {
            x.problem("contact_without_name");
            continue;
        }
        let company = match x.account(&c.account, &c.account_name) {
            Some(id) => Some(id),
            None => {
                if !c.account.trim().is_empty() && c.account_name.trim().is_empty() {
                    x.problem("contact_account_missing");
                }
                x.company(&c.account_name)
            }
        };
        let id = match company {
            Some(cust) => {
                let lines: Vec<String> = [
                    Some(format!("Contact: {}", if name.is_empty() { c.email.trim() } else { &name })),
                    opt(&c.title).map(|t| format!("Title: {}", cut(&t, 200))),
                    opt(&c.email).map(|e| format!("Email: {}", cut(&e, 254))),
                    opt(&c.phone).map(|p| format!("Phone: {}", cut(&p, 50))),
                ]
                .into_iter()
                .flatten()
                .collect();
                let note = NoteData {
                    customer_id: Some(cust),
                    deal_id: None,
                    kind: "note".into(),
                    text: lines.join("\n"),
                    author_id: Some(me),
                    author: me_name.clone(),
                    source: x.source("contact", &k),
                };
                notes.push((Uuid::now_v7(), note, now));
                if let Some((_, d)) = x.customers.iter_mut().find(|(id, _)| *id == cust) {
                    if d.email.is_none() {
                        d.email = opt(&c.email.to_lowercase()).filter(|e| v::is_email(e));
                    }
                    if d.phone.is_none() {
                        d.phone = phone(&c.phone);
                    }
                }
                x.count("contacts");
                cust
            }
            None => {
                let mut d = CustomerData {
                    kind: "individual".into(),
                    name: if name.is_empty() { cut(&c.email, 200) } else { name.clone() },
                    email: opt(&c.email),
                    phone: opt(&c.phone),
                    notes: opt(&c.title).map(|t| format!("Title: {}", cut(&t, 200))),
                    ..Default::default()
                };
                d.address.street = cut(&c.street, 200);
                d.address.city = cut(&c.city, 100);
                d.address.region = opt(&cut(&c.region, 100));
                d.address.postal_code = opt(&cut(&c.postal_code, 20));
                match x.customer(finish(d, &c.country)) {
                    Some(id) => id,
                    None => continue,
                }
            }
        };
        register(&mut x, id);
        x.remember("contact", k, id);
    }

    // Deals.
    let mut deals = Vec::new();
    let source_currency = req.source_currency.trim().to_ascii_uppercase();
    let mut missing_currency = 0;
    let today = invoices::today();
    for d in &b.deals {
        let title = cut(&d.title, 200);
        // Rows without an id keep the fingerprint they had before the day of closing was read apart.
        let k = key(&d.id, &Deal { closed_date: String::new(), ..d.clone() });
        if let Some(t) = x.done.get(&("deal".to_string(), k.clone())).copied() {
            if x.live.contains(&t) {
                let link = (t, x.deal_customer.get(&t).copied().flatten());
                x.deals.insert(d.id.trim().to_string(), link);
                x.deal_names.add(&title, link);
            }
            x.count("already");
            continue;
        }
        if title.is_empty() {
            x.problem("deal_without_title");
            continue;
        }
        let customer = x
            .account(&d.account, &d.account_name)
            .or_else(|| x.contact(&d.contact, &d.contact_name))
            .or_else(|| x.company(&d.account_name));
        let value = match d.amount.trim().replace([',', ' '], "") {
            a if a.is_empty() => Decimal::ZERO,
            a => match a.parse::<Decimal>() {
                Ok(n) if n >= Decimal::ZERO && n <= Decimal::from(1_000_000_000_000i64) => crate::calc::round2(n),
                _ => {
                    x.problem("invalid_amount");
                    Decimal::ZERO
                }
            },
        };
        let currency = match d.currency.trim().to_ascii_uppercase() {
            c if c.is_empty() && source == "salesforce" => {
                missing_currency += 1;
                if source_currency.is_empty() {
                    if !req.dry_run {
                        return Err(AppError::field("source_currency", "required"));
                    }
                } else if !v::is_currency(&source_currency) {
                    return Err(AppError::field("source_currency", "invalid"));
                }
                source_currency.clone()
            }
            c if c.is_empty() => "AED".to_string(),
            c if v::is_currency(&c) => c,
            _ if source == "salesforce" => return Err(AppError::field("currency", "invalid")),
            _ => {
                x.problem("invalid_currency");
                "AED".to_string()
            }
        };
        let close = day(&d.close_date);
        let closed = day(&d.closed_date);
        if (close.is_none() && !d.close_date.trim().is_empty())
            || (closed.is_none() && !d.closed_date.trim().is_empty())
        {
            x.problem("invalid_date");
        }
        let (label, _) = stage_of(d);
        let stage = stage_target.get(&label).cloned().unwrap_or_default();
        let stage_kind = settings.stages.iter().find(|s| s.id == stage).map_or("open", |s| s.kind.as_str());
        let created = when(&d.created).unwrap_or(now);
        let id = Uuid::now_v7();
        let data = DealData {
            title: title.clone(),
            customer_id: customer,
            value,
            currency,
            expected_close: close.map(|c| c.to_string()),
            owner_id: Some(owner(&d.owner).unwrap_or(me)),
            stage: stage.clone(),
            probability: None,
            notes: opt(&cut(&plain(&d.description), 5000)),
            quote_ids: Vec::new(),
            invoice_ids: Vec::new(),
            // A closed deal closed when the app says it did; else on the day it was expected to, by today at the latest.
            closed_at: (stage_kind != "open")
                .then(|| closed.or(close).or_else(|| day(&d.created)).unwrap_or(today).min(today).to_string()),
            history: vec![StageChange { stage, at: rfc3339(created), by: Some(me) }],
            source: x.source("deal", &k),
            custom_fields: Default::default(),
            ..Default::default()
        };
        x.deals.insert(d.id.trim().to_string(), (id, customer));
        x.deal_names.add(&title, (id, customer));
        x.remember("deal", k, id);
        x.count("deals");
        deals.push((id, data, created));
    }

    // Notes and tasks.
    let mut tasks = Vec::new();
    for (a, listed_as_task) in b.notes.iter().map(|a| (a, false)).chain(b.tasks.iter().map(|a| (a, true))) {
        let record = if listed_as_task { "task" } else { "note" };
        let k = key(&a.id, a);
        if x.done.contains_key(&(record.to_string(), k.clone())) {
            x.count("already");
            continue;
        }
        let kind = note_kind(if a.kind.is_empty() && listed_as_task { "task" } else { &a.kind });
        // `parent` is Salesforce's or Zoho's untyped id (unique across objects there).
        let deal = x.deal(&a.deal, &a.deal_name).or_else(|| x.deal(&a.parent, &a.parent_name));
        let customer = x
            .account(&a.account, &a.account_name)
            .or_else(|| x.contact(&a.contact, &a.contact_name))
            .or_else(|| x.account(&a.parent, ""))
            .or_else(|| x.contact(&a.parent, ""))
            .or_else(|| x.account_names.get(&a.parent_name))
            .or_else(|| x.contact_names.get(&a.parent_name))
            .or(deal.and_then(|d| d.1));
        let body = plain(&a.body);
        // A call, meeting or email already done is history: it goes on the timeline.
        if !listed_as_task || (a.done && kind != "task") {
            let text = cut(
                &[a.subject.trim(), body.as_str()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                NOTE_MAX,
            );
            if text.is_empty() {
                x.problem("empty_note");
                continue;
            }
            if customer.is_none() && deal.is_none() {
                x.problem("unlinked_note");
                continue;
            }
            let author = owner(&a.owner).unwrap_or(me);
            let id = Uuid::now_v7();
            let data = NoteData {
                customer_id: customer,
                deal_id: deal.map(|d| d.0),
                kind: if kind == "task" { "note".into() } else { kind.into() },
                text,
                author_id: Some(author),
                author: name_of(author),
                source: x.source(record, &k),
            };
            x.remember(record, k, id);
            x.count("notes");
            notes.push((id, data, when(&a.date).unwrap_or(now)));
        } else {
            let first_line = body.lines().next().unwrap_or_default();
            let title = cut(if a.subject.trim().is_empty() { first_line } else { &a.subject }, 300);
            if title.is_empty() {
                x.problem("task_without_title");
                continue;
            }
            let title =
                if kind == "task" || kind == "note" { title } else { cut(&format!("{}: {title}", capital(kind)), 300) };
            let id = Uuid::now_v7();
            let data = TaskData {
                title,
                notes: opt(&cut(&body, 5000)),
                customer_id: customer,
                deal_id: deal.map(|d| d.0),
                source: x.source(record, &k),
                ..Default::default()
            };
            x.remember(record, k, id);
            x.count("tasks");
            let due = day(&a.date);
            // To the minute, as a task's time is typed (`crm::check_task`).
            let at = moment(&a.date)
                .filter(|_| due.is_some())
                .and_then(|t| t.replace_second(0).ok()?.replace_nanosecond(0).ok());
            tasks.push((id, data, owner(&a.owner).unwrap_or(me), due, at, a.done));
        }
    }

    let counts: serde_json::Map<String, Value> =
        ["customers", "customers_matched", "contacts", "deals", "notes", "tasks", "already"]
            .iter()
            .map(|k| (k.to_string(), json!(x.counts.get(k).copied().unwrap_or(0))))
            .collect();
    let report = json!({
        "source": source,
        "missing_currency": missing_currency,
        "currencies": if missing_currency > 0 { crate::codelists::CURRENCIES.split_whitespace().collect::<Vec<_>>() } else { Vec::new() },
        "counts": counts,
        "stages": stage_report,
        "owners": owner_report,
        "pipeline": settings.stages,
        "members": members.iter().map(|m| json!({ "id": m.id, "name": m.name, "email": m.email })).collect::<Vec<_>>(),
        "problems": x.problems.iter().map(|(code, n)| json!({ "code": code, "count": n })).collect::<Vec<_>>(),
    });
    Ok(Plan {
        tag: scope.tag.clone(),
        adopt: scope.adopt.clone(),
        report,
        customers: x.customers,
        index: x.index,
        deals,
        notes,
        tasks,
        records: x.records,
    })
}

fn capital(kind: &str) -> &'static str {
    match kind {
        "call" => "Call",
        "meeting" => "Meeting",
        _ => "Email",
    }
}

/// Problems an API read reports as text, by code (anything else counts as `read_incomplete`).
fn problem_code(p: &str) -> &'static str {
    match p {
        "notes_unavailable" => "notes_unavailable",
        "activities_unavailable" => "activities_unavailable",
        "tasks_unavailable" => "tasks_unavailable",
        "truncated" => "truncated",
        _ => "read_incomplete",
    }
}

/// Writes the whole import in one transaction: all of it lands, or none.
async fn apply(st: &AppState, ctx: &CompanyCtx, p: &Plan, job: Option<&Job>) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    if let Some(j) = job {
        // Concurrent imports of the same connection queue here; only the first finds it still ready.
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM crm_imports WHERE id = $1 AND company_id = $2 FOR UPDATE")
                .bind(j.id)
                .bind(ctx.id)
                .fetch_optional(&mut *tx)
                .await?;
        if status.as_deref() != Some("ready") {
            return Err(AppError::conflict("import_not_ready", "The data is not ready to import"));
        }
    }
    io::insert_customers(st, ctx, &p.customers, &p.index, &mut tx).await?;
    for (id, d, created) in &p.deals {
        sqlx::query("INSERT INTO crm_deals (id, company_id, data, created_at, updated_at) VALUES ($1, $2, $3, $4, $4)")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "crm_deals", *id, d))
            .bind(created)
            .execute(&mut *tx)
            .await?;
    }
    for (id, n, created) in &p.notes {
        sqlx::query("INSERT INTO crm_notes (id, company_id, data, created_at, updated_at) VALUES ($1, $2, $3, $4, $4)")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "crm_notes", *id, n))
            .bind(created)
            .execute(&mut *tx)
            .await?;
    }
    for (id, t, assignee, due, due_at, done) in &p.tasks {
        sqlx::query(
            "INSERT INTO crm_tasks (id, company_id, assignee_id, due_date, due_at, done, data) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(assignee)
        .bind(due)
        .bind(due_at)
        .bind(done)
        .bind(seal_doc(&ctx.dek, "crm_tasks", *id, t))
        .execute(&mut *tx)
        .await?;
    }
    if let Some(old) = &p.adopt {
        let changed = sqlx::query("UPDATE migration_records SET source=$3 WHERE company_id=$1 AND source=$2")
            .bind(ctx.id)
            .bind(old)
            .bind(&p.tag)
            .execute(&mut *tx)
            .await?;
        if changed.rows_affected() == 0 {
            return Err(AppError::conflict("changed", "Previous records have already been assigned"));
        }
    }
    for (kind, source_id, target) in &p.records {
        sqlx::query(
            "INSERT INTO migration_records (company_id, source, kind, source_id, target) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT DO NOTHING",
        )
        .bind(ctx.id)
        .bind(&p.tag)
        .bind(kind)
        .bind(source_id)
        .bind(target.to_string())
        .execute(&mut *tx)
        .await?;
    }
    if let Some(j) = job {
        write_job(&mut tx, ctx, j).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default pipeline's ids and kinds.
    fn stages() -> Vec<Stage> {
        [
            ("lead", "open"),
            ("qualified", "open"),
            ("proposal", "open"),
            ("negotiation", "open"),
            ("won", "won"),
            ("lost", "lost"),
        ]
        .map(|(id, kind)| Stage { id: id.into(), name: id.into(), probability: 0, kind: kind.into() })
        .to_vec()
    }

    #[test]
    fn stages_are_suggested_by_name_kind_and_words() {
        let s = stages();
        assert_eq!(suggest_stage(&s, "Closed Won", stage_kind_of("Closed Won")), "won");
        assert_eq!(suggest_stage(&s, "closedlost", stage_kind_of("closedlost")), "lost");
        assert_eq!(suggest_stage(&s, "Successfully realized", stage_kind_of("Successfully realized")), "won");
        assert_eq!(suggest_stage(&s, "Unsuccessful", stage_kind_of("Unsuccessful")), "lost");
        assert_eq!(suggest_stage(&s, "Proposal/Price Quote", ""), "proposal");
        assert_eq!(suggest_stage(&s, "Negotiation/Review", ""), "negotiation");
        assert_eq!(suggest_stage(&s, "Needs Analysis", ""), "qualified");
        assert_eq!(suggest_stage(&s, "Prospecting", ""), "lead");
        assert_eq!(suggest_stage(&s, "Something custom", ""), "lead", "first open stage");
        assert_eq!(suggest_stage(&s, "Negotiations", "won"), "won", "the status wins over the words");
        assert_eq!(stage_kind_of("Unknown"), "");
    }

    #[test]
    fn values_from_other_apps_are_normalised() {
        assert_eq!(phone("050 123 4567").as_deref(), Some("+971501234567"));
        assert_eq!(phone("00971 4 123 4567").as_deref(), Some("+97141234567"));
        assert_eq!(phone("+44 20 7946 0958").as_deref(), Some("+442079460958"));
        assert_eq!(phone("ext. 12"), None);
        assert_eq!(country("United Arab Emirates").as_deref(), Some("AE"));
        assert_eq!(country("de").as_deref(), Some("DE"));
        assert_eq!(country("Atlantis"), None);
        assert_eq!(emirate("", "Abu Dhabi").as_deref(), Some("AUH"));
        assert_eq!(plain("<p>Hello&nbsp;<b>there</b></p><p>Second &amp; last</p>"), "Hello there\n\nSecond & last");
        for text in [
            "Accept only if price < 5000 AED. Call Omar first.",
            "Ask <Omar> at <omar@example.ae>; margin > 10% and < 20%",
            "if a <b and c> d, wait\n  - indented\n\n\n\nend",
            "<<b <3 </ > <",
        ] {
            assert_eq!(plain(text), text, "ordinary text stays");
        }
        assert_eq!(
            plain("<!-- c --><P class=\"x\">Price < 5000<br/>Call <B>Omar</B> <a href='tel:1'>first</a></P>"),
            "Price < 5000\nCall Omar first"
        );
        assert_eq!(plain(&"<b".repeat(100_000)).len(), 200_000, "no tag ever closes");
        assert_eq!(note_kind("Phone Call"), "call", "Dynamics");
        assert_eq!(note_kind("Follow up"), "note");
        assert_eq!(note_kind("Call"), "call");
        assert_eq!(when("2026-03-01T10:00:00.000+0000").map(|t| t.date().to_string()).as_deref(), Some("2026-03-01"));
        let on = |s: &str| day(s).map(|d| d.to_string());
        assert_eq!(on("2027-01-01T21:00:00Z").as_deref(), Some("2027-01-02"), "01:00 in the UAE");
        assert_eq!(on("2027-01-01T21:00:00.000+0000").as_deref(), Some("2027-01-02"), "Salesforce's offset");
        assert_eq!(on("2027-01-01T19:59:00Z").as_deref(), Some("2027-01-01"));
        assert_eq!(on("2027-01-01T21:00:00").as_deref(), Some("2027-01-01"), "a file's own clock");
        assert_eq!(on("2027-01-01").as_deref(), Some("2027-01-01"));
        for odd in ["9999-12-31T23:59:00Z", "\u{661}\u{661}+\u{661}\u{661}", "+0000", "2027-0101"] {
            assert_eq!(on(odd), None, "{odd}");
        }
        assert_eq!(key("", &["a", "b"]), key("", &["A", "B"]), "a fingerprint ignores case");
        assert_ne!(key("", &["a", "b"]), key("", &["a", "c"]));
        assert_eq!(key(" 001 ", &()), "001");
    }

    #[test]
    fn customers_keep_what_our_checks_refuse() {
        let a = Account {
            name: "Acme".into(),
            phone: "ext 5".into(),
            email: "not an email".into(),
            city: "Dubai".into(),
            country: "UAE".into(),
            trn: "100-1234-5670-0003".into(),
            ..Default::default()
        };
        let d = account_customer(&a).unwrap();
        assert_eq!((d.address.country.as_str(), d.address.emirate.as_deref()), ("AE", Some("DXB")));
        assert_eq!(d.trn.as_deref(), Some("100123456700003"));
        assert!(d.notes.as_deref().unwrap().contains("Phone: ext 5"));
        assert!(d.email.is_none() && d.phone.is_none());
        let far =
            account_customer(&Account { name: "X".into(), country: "Atlantis".into(), ..Default::default() }).unwrap();
        assert_eq!(far.address.country, "", "unknown country left for the user");
        let none = account_customer(&Account { name: "Y".into(), ..Default::default() }).unwrap();
        assert_eq!(none.address.country, "AE", "no address: the usual default");
    }

    #[test]
    fn customers_of_one_name_with_other_numbers_stay_apart() {
        let c = |name: &str, trn: Option<&str>| CustomerData {
            name: name.into(),
            trn: trn.map(String::from),
            ..Default::default()
        };
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut idx = io::CustomerIndex::default();
        idx.add(&c("Al Noor", Some("100123456700003")), a);
        assert_eq!(idx.find(&c("AL NOOR", None)).unwrap(), Some(a), "the only one of its name");
        assert_eq!(idx.find(&c("Al Noor", Some("100123456800003"))).unwrap(), None, "another TRN: another company");
        idx.add(&c("Al Noor", Some("100123456800003")), b);
        assert_eq!(idx.find(&c("Al Noor", Some("100123456700003"))).unwrap(), Some(a));
        assert_eq!(idx.find(&c("Al Noor", Some("100123456800003"))).unwrap(), Some(b));
        assert!(idx.find(&c("Al Noor", None)).is_err(), "which of the two is not said");
        // One without a TRN is the first company that comes with one, not the next too.
        let mut idx = io::CustomerIndex::default();
        idx.add(&c("Pearl", None), a);
        assert_eq!(idx.find(&c("Pearl", Some("100123456700003"))).unwrap(), Some(a));
        assert_eq!(idx.find(&c("Pearl", Some("100123456800003"))).unwrap(), None);
    }

    #[test]
    fn names_that_repeat_link_to_nothing() {
        let mut n = Names::new();
        n.add("Acme ", 1);
        n.add("acme", 1);
        assert_eq!(n.get("ACME"), Some(1));
        n.add("Acme", 2);
        assert_eq!(n.get("acme"), None);
    }
}
