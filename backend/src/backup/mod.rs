//! Full backup and restore of one company (docs/BACKUP.md).
//!
//! - Export: every module's rows and files, decrypted with the member's company key, written as JSON Lines
//!   per table plus the files into independent AES-256 zip parts (WinZip AE-2) of a size the user picks,
//!   with a manifest in every part (SHA-256 of every entry, HMAC keyed by the backup password).
//! - Restore: the parts uploaded in any order are checked completely (password, HMAC, every part present,
//!   every entry's hash), summarised, and restored into a new, empty company with new ids.
//!
//! Both run as background jobs that hold the member's key in memory only while they run (the server has
//! no company key of its own); the browser polls the job. Parts and uploads live in `backup_chunks`, so
//! any instance serves them; they are deleted once downloaded or after an hour.

pub mod archive;
pub mod tables;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::Engine;
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zeroize::Zeroizing;

use self::archive::{Manifest, PartsReader, PartsWriter, Refusal};
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, auth, crypto, rfc3339};

/// Storage chunk of a part, and the most one upload request carries.
const CHUNK: usize = 4 * 1024 * 1024;
/// A job that waits for a database whose address went silent ends after this, with its connection and its place.
const LONGEST: std::time::Duration = std::time::Duration::from_secs(6 * 3600);
/// A job's status as everyone sees it, in SQL. A job at work reports at least every minute (`alive`), so one silent for
/// ten died with its instance: failed (`interrupted`). The one test of that, by the database's clock (parts and uploads
/// are deleted an hour after a job's last activity: `interval '1 hour'` below).
const STATUS: &str = "(CASE WHEN status IN ('running', 'checking', 'restoring') \
     AND updated_at <= now() - interval '10 minutes' THEN 'failed' ELSE status END)";
/// Rows inserted per statement during a restore (by size of their JSON).
const BATCH: usize = 8 * 1024 * 1024;
/// Chunks a member's restore uploads may hold together (16 GiB in 4 MiB chunks): they sit in the shared
/// database until the restore ends or expires.
const UPLOAD_CHUNKS: i64 = 4096;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/backup", get(overview))
        .route("/api/companies/{cid}/backup/export", post(start_export))
        .route("/api/companies/{cid}/backup/restore", post(start_restore))
        .route("/api/companies/{cid}/backup/jobs/{id}", get(job).delete(remove))
        .route("/api/companies/{cid}/backup/jobs/{id}/parts/{n}", get(download))
        .route("/api/companies/{cid}/backup/jobs/{id}/parts/{n}/received", post(received))
        .route("/api/companies/{cid}/backup/jobs/{id}/chunks", post(upload))
        .route("/api/companies/{cid}/backup/jobs/{id}/run", post(run))
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

struct Job {
    id: Uuid,
    kind: String,
    /// `STATUS`, not the stored one.
    status: String,
    info: Value,
    created_at: OffsetDateTime,
    expires_at: OffsetDateTime,
}

fn job_of(r: &sqlx::postgres::PgRow) -> Job {
    let mut info: Value = serde_json::from_str(r.get::<String, _>("info").as_str()).unwrap_or_default();
    let status: String = r.get("shown");
    if status != r.get::<String, _>("status") {
        info["error"] = json!("interrupted");
    }
    Job {
        id: r.get("id"),
        kind: r.get("kind"),
        status,
        info,
        created_at: r.get("created_at"),
        expires_at: r.get("expires_at"),
    }
}

/// The columns `job_of` reads.
fn job_columns() -> String {
    format!("id, kind, status, {STATUS} AS shown, info::text AS info, created_at, expires_at")
}

/// A job of this member in this company (another member's job does not exist for them).
async fn load_job(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Job> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM backup_jobs WHERE id = $1 AND company_id = $2 AND user_id = $3 AND expires_at > now()",
        job_columns()
    )))
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(job_of(&row))
}

/// Records progress; `Err(cancelled)` once the member deleted the job, so its task stops.
async fn report(db: impl sqlx::PgExecutor<'_>, id: Uuid, status: &str, info: &Value) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE backup_jobs SET status = $2, info = $3::text::jsonb, updated_at = now(), expires_at = now() + interval '1 hour' \
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(info.to_string())
    .execute(db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("cancelled", "The backup job was deleted"));
    }
    Ok(())
}

/// Waits for one of the server's places for backups, reporting meanwhile, so the job is not taken for dead.
async fn place(st: &AppState, job: Uuid, status: &str, info: &Value) -> AppResult<tokio::sync::OwnedSemaphorePermit> {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(60), st.turns.backup()).await {
            Ok(place) => return Ok(place),
            Err(_) => report(&st.db, job, status, info).await?,
        }
    }
}

fn running(status: &str) -> bool {
    ["running", "checking", "restoring"].contains(&status)
}

/// Error code and detail of a failed job (internal details go to the log only).
fn failure(e: &AppError) -> (String, String) {
    match e {
        AppError::Api { code, message, .. } => (code.to_string(), message.clone()),
        AppError::Validation(f) => (f.first().map_or("invalid", |(_, c)| *c).to_string(), String::new()),
        AppError::Internal(d) => {
            tracing::error!("backup job failed: {d}");
            ("internal".into(), String::new())
        }
    }
}

impl From<Refusal> for AppError {
    fn from(r: Refusal) -> Self {
        AppError::new(StatusCode::UNPROCESSABLE_ENTITY, r.code, r.detail)
    }
}

fn slug(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "company".into() } else { s.chars().take(60).collect() }
}

/// `<company>-<date>-part-01-of-03.zip`.
fn part_name(company: &str, date: time::Date, n: u64, of: u64) -> String {
    format!("{}-{date}-part-{n:02}-of-{of:02}.zip", slug(company))
}

async fn job_out(st: &AppState, ctx: &CompanyCtx, j: &Job) -> AppResult<Value> {
    let mut info = j.info.clone();
    if let Some(parts) = info["parts"].as_array_mut() {
        let name = ctx.profile(&st.db).await?.display_name().to_string();
        let of = parts.len() as u64;
        for p in parts.iter_mut() {
            p["name"] = json!(part_name(&name, j.created_at.date(), p["n"].as_u64().unwrap_or(0), of));
        }
    }
    // The summary names the backed-up company, so it is stored sealed with the company key. A key rotation
    // while the job lives makes it unreadable: the member checks again.
    if let Some(sealed) = info.get("summary_enc").and_then(Value::as_str).and_then(crypto::b64u_decode) {
        let summary = crypto::decrypt(&ctx.dek, format!("backup_jobs:{}", j.id).as_bytes(), &sealed)
            .ok()
            .and_then(|p| serde_json::from_slice::<Value>(&p).ok());
        info["summary"] = summary.unwrap_or(Value::Null);
    }
    if let Some(o) = info.as_object_mut() {
        o.remove("summary_enc");
    }
    Ok(json!({
        "id": j.id, "kind": j.kind, "status": j.status, "created_at": rfc3339(j.created_at),
        "expires_at": rfc3339(j.expires_at), "info": info,
    }))
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM backup_jobs WHERE company_id = $1 AND user_id = $2 AND expires_at > now() \
         ORDER BY created_at DESC",
        job_columns()
    )))
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_all(&st.db)
    .await?;
    let mut jobs = Vec::new();
    for r in &rows {
        jobs.push(job_out(&st, &ctx, &job_of(r)).await?);
    }
    Ok(Json(json!({ "empty": tables::is_empty(&st.db, ctx.id).await?, "jobs": jobs })))
}

async fn job(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let j = load_job(&st, &ctx, id).await?;
    Ok(Json(job_out(&st, &ctx, &j).await?))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    load_job(&st, &ctx, id).await?;
    sqlx::query("DELETE FROM backup_jobs WHERE id = $1").bind(id).execute(&st.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// One job runs at a time per company: a second export or restore waits for the first. Call it before a job
/// starts running, in the transaction that starts it: the lock keeps a concurrent start from passing too.
async fn lock_idle(tx: &mut sqlx::PgConnection, company: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("backup_jobs:{company}"))
        .execute(&mut *tx)
        .await?;
    let busy: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM backup_jobs WHERE company_id = $1 \
         AND {STATUS} IN ('running', 'checking', 'restoring'))"
    )))
    .bind(company)
    .fetch_one(&mut *tx)
    .await?;
    if busy {
        return Err(AppError::conflict("backup_running", "A backup or restore of this company is already running"));
    }
    Ok(())
}

async fn create_job(st: &AppState, ctx: &CompanyCtx, kind: &str, status: &str, info: Value) -> AppResult<Job> {
    let mut tx = crate::db::begin(&st.db).await?;
    lock_idle(&mut tx, ctx.id).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO backup_jobs (id, company_id, user_id, kind, status, info, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, now() + interval '1 hour') RETURNING {}",
        job_columns()
    )))
    .bind(Uuid::now_v7())
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(kind)
    .bind(status)
    .bind(info.to_string())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(job_of(&row))
}

/// `work` of job `id`, reporting every minute that it is still at it: a long step without a report of its own (gigabytes
/// copied or checked) is not taken for dead.
async fn alive<T>(st: &AppState, id: Uuid, work: impl std::future::Future<Output = T>) -> T {
    let beat = async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let sql = "UPDATE backup_jobs SET updated_at = now(), expires_at = now() + interval '1 hour' WHERE id = $1";
            if let Err(e) = sqlx::query(sql).bind(id).execute(&st.db).await {
                tracing::warn!("backup job {id} could not report: {e}");
            }
        }
    };
    tokio::select! {
        out = work => out,
        never = beat => never,
    }
}

const SCRATCH: &str = "fiscenvo-backup-";
/// The file in a scratch folder that the process using it keeps locked; the system lets go of it when that process ends,
/// however it ends.
const SCRATCH_LOCK: &str = "lock";
/// Its name until it is locked.
const FRESH_LOCK: &str = "lock.new";

/// A scratch directory for one job's zip files, removed when dropped; one its process left behind is removed by the
/// housekeeping (`sweep_scratch`).
struct Scratch {
    dir: PathBuf,
    lock: Option<std::fs::File>,
}

impl Scratch {
    fn new(job: Uuid) -> AppResult<Self> {
        Self::make(&std::env::temp_dir(), job).map_err(|e| AppError::internal(format!("backup scratch: {e}")))
    }

    fn make(tmp: &FsPath, job: Uuid) -> std::io::Result<Self> {
        let dir = tmp.join(format!("{SCRATCH}{job}-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)?;
        // Locked before it gets its name, so a lock that is there and free is one whose process is gone.
        let fresh = dir.join(FRESH_LOCK);
        let lock = std::fs::File::create(&fresh)?;
        #[allow(clippy::incompatible_msrv)] // as `local.rs`: the code needs a newer Rust than Cargo.toml's floor
        let lock = lock.try_lock().is_ok().then_some(lock);
        if lock.is_some() {
            std::fs::rename(&fresh, dir.join(SCRATCH_LOCK))?;
        }
        Ok(Self { dir, lock })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.lock = None; // Windows deletes no open file
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Whether `name` is one [`Scratch::make`] gives: the job's id and a random one.
fn is_scratch(name: &str) -> bool {
    name.strip_prefix(SCRATCH).and_then(|ids| ids.split_at_checked(36)).is_some_and(|(job, own)| {
        let own = own.strip_prefix('-').filter(|own| own.len() == 32);
        job.parse::<Uuid>().is_ok() && own.is_some_and(|own| own.parse::<Uuid>().is_ok())
    })
}

/// Deletes the scratch folders that a server stopped in the middle of a backup or restore left in `tmp`. Only one made
/// here: by its name and the lock file inside. Never one in use, by this process or another, whatever database it works
/// on: its lock is held. A folder whose lock never got its name (made where files cannot be locked) goes once nothing in
/// it changed for a day.
pub fn sweep_scratch(tmp: &FsPath) {
    let day = std::time::Duration::from_secs(24 * 3600);
    for entry in std::fs::read_dir(tmp).into_iter().flatten().flatten() {
        let named = entry.file_name().to_str().is_some_and(is_scratch);
        if !named || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let abandoned = match std::fs::File::open(dir.join(SCRATCH_LOCK)) {
            #[allow(clippy::incompatible_msrv)]
            Ok(lock) => lock.try_lock().is_ok(),
            Err(_) => {
                let files = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.metadata());
                let mut changed = files.chain([entry.metadata()]).map(|m| m.and_then(|m| m.modified()));
                dir.join(FRESH_LOCK).is_file()
                    && changed.all(|at| at.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > day)))
            }
        };
        if abandoned {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => tracing::info!("removed the scratch folder of an interrupted backup: {}", dir.display()),
                Err(e) => tracing::warn!("scratch folder {} not removed: {e}", dir.display()),
            }
        }
    }
}

fn too_long() -> AppError {
    io("ended after 6 hours")
}

fn io(e: impl std::fmt::Display) -> AppError {
    AppError::internal(format!("backup: {e}"))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(io)
}

/// Records how a background job ended (a job the member deleted meanwhile is left alone).
async fn finish(st: &AppState, id: Uuid, result: AppResult<&'static str>, mut info: Value) {
    let status = match result {
        Ok(status) => status,
        Err(e) => {
            let (code, detail) = failure(&e);
            if code == "cancelled" {
                return;
            }
            info["error"] = json!(code);
            info["detail"] = json!(detail);
            "failed"
        }
    };
    if let Err(e) = report(&st.db, id, status, &info).await {
        tracing::warn!("backup job {id} could not record its end: {e:?}");
    }
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExportIn {
    /// The member's account password, confirming a decrypted copy leaves the server.
    password: String,
    /// The backup password that encrypts the parts.
    zip_password: String,
    part_size_mb: u64,
}

async fn start_export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<ExportIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    auth::password_rules(&mut e, "zip_password", &req.zip_password, &ctx.auth.email);
    if !(1..=4096).contains(&req.part_size_mb) {
        e.add("part_size_mb", "invalid");
    }
    e.finish()?;
    auth::confirm_password(&st, ctx.auth.user_id, &req.password).await?;
    let job = create_job(&st, &ctx, "export", "running", json!({ "part_size_mb": req.part_size_mb })).await?;
    let (password, limit) = (Zeroizing::new(req.zip_password), req.part_size_mb * 1024 * 1024);
    let (id, st2, ctx2) = (job.id, st.clone(), ctx.clone());
    // The key stays in this task's memory only while it runs.
    tokio::spawn(async move {
        let mut info = json!({ "part_size_mb": req.part_size_mb });
        let work = alive(&st2, id, export(&st2, &ctx2, id, password, limit, &mut info));
        let result = tokio::time::timeout(LONGEST, work).await.unwrap_or_else(|_| Err(too_long())).map(|_| "ready");
        finish(&st2, id, result, info).await;
    });
    ctx.audit(&st.db, "data.export_started", json!({ "format": "full", "job": id })).await;
    Ok((StatusCode::ACCEPTED, Json(job_out(&st, &ctx, &job).await?)))
}

/// Adds one entry on a blocking thread (deflate and AES), keeping the writer.
async fn add(w: &mut Option<PartsWriter>, name: String, data: Vec<u8>) -> AppResult<()> {
    let mut writer = w.take().expect("the writer is back after every entry");
    let writer = blocking(move || writer.add(&name, &data).map(|_| writer)).await?.map_err(io)?;
    if writer.part_count() > archive::MAX_PARTS {
        return Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "too_many_parts",
            "The backup would need more than 256 parts: choose a larger part size",
        ));
    }
    *w = Some(writer);
    Ok(())
}

fn bytea(v: &Value) -> AppResult<Option<Vec<u8>>> {
    match v.as_str() {
        None => Ok(None),
        Some(s) => {
            let hex = s.strip_prefix("\\x").ok_or_else(|| io("unexpected bytea"))?;
            data_encoding::HEXLOWER_PERMISSIVE.decode(hex.as_bytes()).map(Some).map_err(io)
        }
    }
}

fn file_extension(bytes: &[u8]) -> &'static str {
    match crate::expenses::file_type(bytes) {
        Some("application/pdf") => ".pdf",
        Some("image/png") => ".png",
        Some("image/jpeg") => ".jpg",
        Some("image/webp") => ".webp",
        _ => "",
    }
}

/// Streams the company out table by table in one consistent snapshot. Memory holds one row and one data
/// entry (up to 4 MiB) at a time; parts grow on disk and move to the database in 4 MiB chunks.
async fn export(
    st: &AppState,
    ctx: &CompanyCtx,
    job: Uuid,
    password: Zeroizing<String>,
    limit: u64,
    info: &mut Value,
) -> AppResult<()> {
    let _place = place(st, job, "running", info).await?;
    let scratch = Scratch::new(job)?;
    let mut writer = Some(PartsWriter::new(&scratch.dir, limit, password.clone()));
    let entry_limit = (limit / 8).clamp(64 * 1024, CHUNK as u64) as usize;
    let cols = tables::columns(&st.db).await?;
    let profile = ctx.profile(&st.db).await?;
    let mut tx = ctx.snapshot(&st.db).await?;
    crate::db::may_rest(&mut tx, "10min").await?;
    // The till commits its tenders before issue. An interrupted sale or refund must
    // be resumed on its original register before its ids can change on restore.
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.company_id = $1 AND i.status = 'draft')",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    if pending {
        return Err(AppError::conflict("pos_pending", "Finish the pending register sale or refund before backing up"));
    }
    let schema: i64 =
        sqlx::query_scalar("SELECT COALESCE(max(version), 0) FROM _sqlx_migrations").fetch_one(&mut *tx).await?;
    // What its VAT group's returns gave it, those in effect only: the restored company has no registration to leave a
    // share of a return reopened since without effect (`vat_group::shares`).
    let shares = crate::vat_group::shares_in(&mut tx, ctx).await?;
    let all: Vec<&str> = std::iter::once("companies").chain(tables::EXPORTED.iter().map(|(t, _)| *t)).collect();
    let (mut counts, mut files, mut rows_done) = (BTreeMap::new(), 0u64, 0u64);
    let mut last_report = OffsetDateTime::now_utc();
    for (i, table) in all.iter().enumerate() {
        let order = if cols.get(*table).is_some_and(|c| c.iter().any(|c| c == "id")) { " ORDER BY id" } else { "" };
        let sql = format!("SELECT to_jsonb(t)::text FROM {table} t WHERE {}{order}", tables::scope(table));
        let encrypted = tables::encrypted(table);
        let skipped: Vec<&str> = tables::skipped(table).collect();
        let (mut buf, mut seq, mut n) = (Vec::new(), 0u32, 0u64);
        let mut stream = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql)).bind(ctx.id).fetch(&mut *tx);
        while let Some(text) = stream.try_next().await? {
            let mut row: Map<String, Value> = serde_json::from_str(&text).map_err(io)?;
            if *table == "companies" {
                row.retain(|k, _| tables::COMPANY_COLUMNS.contains(&k.as_str()));
            }
            for c in &skipped {
                row.insert(c.to_string(), Value::Null);
            }
            for c in &encrypted {
                let Some(cipher) = bytea(row.get(*c).unwrap_or(&Value::Null))? else { continue };
                let aad = tables::aad(table, c, &row, ctx.id).ok_or_else(|| io(format!("no key for {table}.{c}")))?;
                let plain = crypto::decrypt(&ctx.dek, aad.as_bytes(), &cipher)
                    .map_err(|_| io(format!("cannot decrypt {aad}")))?;
                let value = if *table == "companies" && *c == "vat_group_shares_enc" {
                    json!({ "json": shares })
                } else if tables::is_file(c) {
                    let id = row.get("id").and_then(Value::as_str).unwrap_or("company");
                    let name = format!("files/{table}/{c}/{id}{}", file_extension(&plain));
                    add(&mut writer, name.clone(), plain.to_vec()).await?;
                    files += 1;
                    json!({ "file": name })
                } else {
                    match serde_json::from_slice::<Value>(&plain) {
                        Ok(v) => json!({ "json": v }),
                        Err(_) => json!({ "b64": crypto::b64u(&plain) }),
                    }
                };
                row.insert(c.to_string(), value);
            }
            serde_json::to_writer(&mut buf, &row).map_err(io)?;
            buf.push(b'\n');
            n += 1;
            if buf.len() >= entry_limit {
                seq += 1;
                add(&mut writer, format!("data/{table}/{seq:06}.jsonl"), std::mem::take(&mut buf)).await?;
                // A long table still reports, so the job is not taken for dead.
                if (OffsetDateTime::now_utc() - last_report).whole_seconds() >= 5 {
                    last_report = OffsetDateTime::now_utc();
                    info["rows"] = json!(rows_done + n);
                    report(&st.db, job, "running", info).await?;
                }
            }
        }
        drop(stream);
        if !buf.is_empty() {
            seq += 1;
            add(&mut writer, format!("data/{table}/{seq:06}.jsonl"), buf).await?;
        }
        counts.insert(table.to_string(), n);
        rows_done += n;
        if (OffsetDateTime::now_utc() - last_report).whole_seconds() >= 2 || i + 1 == all.len() {
            last_report = OffsetDateTime::now_utc();
            *info = json!({ "part_size_mb": info["part_size_mb"], "tables": all.len(), "tables_done": i + 1, "rows": rows_done });
            report(&st.db, job, "running", info).await?;
        }
    }
    tx.rollback().await?;

    let writer = writer.expect("writer");
    let manifest = Manifest {
        format: archive::FORMAT.into(),
        version: archive::VERSION,
        export_id: job,
        exported_at: rfc3339(OffsetDateTime::now_utc()),
        generator: crate::version::product(),
        schema,
        company_id: ctx.id,
        company_name: profile.display_name().to_string(),
        parts: writer.part_count().max(1),
        tables: counts,
        files,
        entries: writer.entries.clone(),
        excluded: tables::excluded(),
        kdf: archive::new_kdf(st.cfg.kdf),
        integrity: crate::chain::heads(&st.db, ctx.id).await?,
    };
    let entries = manifest.entries.len();
    let paths = blocking(move || -> AppResult<Vec<PathBuf>> {
        let signed = archive::sign(&manifest, &password)?;
        writer.finish(&signed).map_err(io)
    })
    .await??;
    let mut parts = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        let size = store_part(st, job, i as i32 + 1, path).await?;
        parts.push(json!({ "n": i + 1, "size": size, "downloaded": false }));
        report(&st.db, job, "running", info).await?;
    }
    info["parts"] = json!(parts);
    info["entries"] = json!(entries);
    info["files"] = json!(files);
    Ok(())
}

/// Copies a finished part into `backup_chunks`, 4 MiB at a time.
async fn store_part(st: &AppState, job: Uuid, part: i32, path: &FsPath) -> AppResult<u64> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await.map_err(io)?;
    let (mut seq, mut size) = (0i32, 0u64);
    loop {
        let mut buf = Vec::with_capacity(CHUNK);
        (&mut file).take(CHUNK as u64).read_to_end(&mut buf).await.map_err(io)?;
        if buf.is_empty() {
            break;
        }
        size += buf.len() as u64;
        sqlx::query("INSERT INTO backup_chunks (job_id, part, seq, bytes) VALUES ($1, $2, $3, $4)")
            .bind(job)
            .bind(part)
            .bind(seq)
            .bind(buf)
            .execute(&st.db)
            .await?;
        seq += 1;
    }
    Ok(size)
}

/// Streams one part. It stays until its browser says it has all of it ([`received`]) or the job expires: the server
/// cannot see whether the last bytes arrived.
async fn download(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, n)): Path<(Uuid, Uuid, i32)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let j = load_job(&st, &ctx, id).await?;
    let size = part_size(&j, n)?;
    let count = j.info["parts"].as_array().map_or(0, Vec::len) as u64;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_chunks WHERE job_id = $1 AND part = $2")
        .bind(id)
        .bind(n)
        .fetch_one(&st.db)
        .await?;
    if left == 0 {
        return Err(AppError::new(StatusCode::GONE, "part_downloaded", "This part was already downloaded"));
    }
    let name = part_name(ctx.profile(&st.db).await?.display_name(), j.created_at.date(), n as u64, count);
    let db = st.db.clone();
    let stream = futures_util::stream::unfold(0i64, move |seq| {
        let db = db.clone();
        async move {
            if seq >= left {
                return None;
            }
            // The hour the job is kept starts again with every chunk: neither the part being read nor those still to come
            // go under a slow connection.
            if let Err(e) = sqlx::query(
                "UPDATE backup_jobs SET updated_at = now(), expires_at = now() + interval '1 hour' WHERE id = $1",
            )
            .bind(id)
            .execute(&db)
            .await
            {
                return Some((Err(std::io::Error::other(e)), left));
            }
            let chunk: Result<Vec<u8>, sqlx::Error> =
                sqlx::query_scalar("SELECT bytes FROM backup_chunks WHERE job_id = $1 AND part = $2 AND seq = $3")
                    .bind(id)
                    .bind(n)
                    .bind(seq as i32)
                    .fetch_one(&db)
                    .await;
            Some(match chunk {
                Ok(bytes) => (Ok(Bytes::from(bytes)), seq + 1),
                Err(e) => (Err(std::io::Error::other(e)), left),
            })
        }
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

/// The size of part `n` of a finished export.
fn part_size(j: &Job, n: i32) -> AppResult<u64> {
    let size = j.info["parts"].as_array().into_iter().flatten().find(|p| p["n"] == n).and_then(|p| p["size"].as_u64());
    match (size, j.kind.as_str(), j.status.as_str()) {
        (Some(size), "export", "ready") => Ok(size),
        _ => Err(AppError::not_found()),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReceivedIn {
    /// The bytes that arrived: the whole part, or it is downloaded again.
    size: u64,
}

/// The member has the whole part: it is deleted here. With the last one the backup is in someone's hands: only then the
/// audit log says `data.exported`, once (what `setup::certification` looks for). Said again, it changes nothing.
async fn received(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, n)): Path<(Uuid, Uuid, i32)>,
    Input(req): Input<ReceivedIn>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    if req.size != part_size(&load_job(&st, &ctx, id).await?, n)? {
        return Err(AppError::field("size", "invalid"));
    }
    let mut tx = crate::db::begin(&st.db).await?;
    let complete: Option<bool> = sqlx::query_scalar(
        "UPDATE backup_jobs SET updated_at = now(), expires_at = now() + interval '1 hour', info = jsonb_set(info, '{parts}', \
         (SELECT jsonb_agg(CASE WHEN p->>'n' = $2::text THEN p || '{\"downloaded\": true}' ELSE p END) \
          FROM jsonb_array_elements(info->'parts') p)) \
         WHERE id = $1 AND info->'parts' @> jsonb_build_array(jsonb_build_object('n', $2, 'downloaded', false)) \
         RETURNING NOT info->'parts' @> '[{\"downloaded\": false}]'",
    )
    .bind(id)
    .bind(n)
    .fetch_optional(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM backup_chunks WHERE job_id = $1 AND part = $2").bind(id).bind(n).execute(&mut *tx).await?;
    if complete == Some(true) {
        ctx.audit_tx(&mut tx, "data.exported", json!({ "format": "full", "job": id })).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

/// Starts an upload. Owners only: a restore writes every record of the company.
async fn start_restore(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Owner)?;
    let job = create_job(&st, &ctx, "restore", "uploading", json!({})).await?;
    Ok((StatusCode::CREATED, Json(job_out(&st, &ctx, &job).await?)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChunkIn {
    /// Which uploaded file (1, 2, …: the browser numbers the files it sends).
    file: i32,
    seq: i32,
    /// Base64, at most 4 MiB decoded.
    data: String,
}

async fn upload(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ChunkIn>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Owner)?;
    let j = load_job(&st, &ctx, id).await?;
    if j.kind != "restore" || running(&j.status) || j.status == "restored" {
        return Err(AppError::conflict("not_uploading", "This restore no longer takes files"));
    }
    let bytes =
        base64::engine::general_purpose::STANDARD.decode(req.data).map_err(|_| AppError::field("data", "invalid"))?;
    // One file per part of the backup.
    if !(1..=archive::MAX_PARTS as i32).contains(&req.file)
        || !(0..4096).contains(&req.seq)
        || bytes.is_empty()
        || bytes.len() > CHUNK
    {
        return Err(AppError::field("data", "invalid"));
    }
    let mut tx = crate::db::begin(&st.db).await?;
    // The job's row stays locked until the chunk is in: a check cannot start on a half-written file.
    let sql = format!("SELECT {STATUS} FROM backup_jobs WHERE id = $1 FOR UPDATE");
    let status: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if running(&status) || status == "restored" {
        return Err(AppError::conflict("not_uploading", "This restore no longer takes files"));
    }
    // The cap is the member's across jobs and companies: count and insert one upload of theirs at a time.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("backup_uploads:{}", ctx.auth.user_id))
        .execute(&mut *tx)
        .await?;
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM backup_chunks c JOIN backup_jobs j ON j.id = c.job_id \
         WHERE j.user_id = $1 AND j.kind = 'restore' AND j.expires_at > now() \
           AND NOT (c.job_id = $2 AND c.part = $3 AND c.seq = $4)",
    )
    .bind(ctx.auth.user_id)
    .bind(id)
    .bind(req.file)
    .bind(req.seq)
    .fetch_one(&mut *tx)
    .await?;
    if held >= UPLOAD_CHUNKS {
        return Err(AppError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "backup_too_large",
            "Restores take at most 16 GiB of uploads at a time: start over or wait for older uploads to expire",
        ));
    }
    sqlx::query(
        "INSERT INTO backup_chunks (job_id, part, seq, bytes) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (job_id, part, seq) DO UPDATE SET bytes = EXCLUDED.bytes",
    )
    .bind(id)
    .bind(req.file)
    .bind(req.seq)
    .bind(bytes)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE backup_jobs SET status = 'uploading', info = '{}', updated_at = now(), \
         expires_at = now() + interval '1 hour' WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunIn {
    password: String,
    /// Check and summarise only.
    dry_run: bool,
}

async fn run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RunIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Owner)?;
    let j = load_job(&st, &ctx, id).await?;
    if req.password.is_empty() {
        return Err(AppError::field("password", "required"));
    }
    if j.kind != "restore" || running(&j.status) || j.status == "restored" || (!req.dry_run && j.status != "checked") {
        return Err(AppError::conflict("not_checked", "Check the backup first"));
    }
    if !req.dry_run && !tables::is_empty(&st.db, ctx.id).await? {
        return Err(AppError::conflict("company_not_empty", "Restore into a new, empty company"));
    }
    let status = if req.dry_run { "checking" } else { "restoring" };
    // Starts only from the state checked above (a second click, or an upload meanwhile, finds it changed).
    let mut tx = crate::db::begin(&st.db).await?;
    lock_idle(&mut tx, ctx.id).await?;
    let started = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE backup_jobs SET status = $2, info = '{{}}', updated_at = now(), expires_at = now() + interval '1 hour' \
         WHERE id = $1 AND {STATUS} = $3"
    )))
    .bind(id)
    .bind(status)
    .bind(&j.status)
    .execute(&mut *tx)
    .await?;
    if started.rows_affected() == 0 {
        return Err(AppError::conflict("backup_running", "This restore was started or changed meanwhile"));
    }
    tx.commit().await?;
    let (password, apply, st2, ctx2) = (Zeroizing::new(req.password), !req.dry_run, st.clone(), ctx.clone());
    tokio::spawn(async move {
        let mut info = json!({});
        let work = alive(&st2, id, restore(&st2, &ctx2, id, &password, apply, &mut info));
        let result = tokio::time::timeout(LONGEST, work).await.unwrap_or_else(|_| Err(too_long()));
        if let Err(AppError::Api { code, .. }) = &result {
            ctx2.audit(&st2.db, "data.import_refused", json!({ "format": "full", "job": id, "reason": code })).await;
        }
        // A restore recorded its end with its records (`apply_rows`).
        if !(apply && result.is_ok()) {
            finish(&st2, id, result.map(|()| "checked"), info).await;
        }
    });
    let j = load_job(&st, &ctx, id).await?;
    Ok((StatusCode::ACCEPTED, Json(job_out(&st, &ctx, &j).await?)))
}

/// Copies the uploaded files to scratch files and checks them completely.
async fn open_uploads(st: &AppState, job: Uuid, scratch: &Scratch, password: &str) -> AppResult<PartsReader> {
    let files: Vec<i32> = sqlx::query_scalar("SELECT DISTINCT part FROM backup_chunks WHERE job_id = $1 ORDER BY part")
        .bind(job)
        .fetch_all(&st.db)
        .await?;
    if files.is_empty() {
        return Err(Refusal { code: "missing_part", detail: "1".into() }.into());
    }
    let mut paths = Vec::new();
    for f in files {
        let path = scratch.dir.join(format!("upload-{f}.zip"));
        let mut out = tokio::fs::File::create(&path).await.map_err(io)?;
        let mut chunks = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT bytes FROM backup_chunks WHERE job_id = $1 AND part = $2 ORDER BY seq",
        )
        .bind(job)
        .bind(f)
        .fetch(&st.db);
        while let Some(bytes) = chunks.try_next().await? {
            out.write_all(&bytes).await.map_err(io)?;
        }
        out.flush().await.map_err(io)?;
        paths.push(path);
    }
    let password = Zeroizing::new(password.to_string());
    // The manifest's Argon2id (parameters from the file) counts against the server's KDF concurrency.
    let permit = st.guard.kdf_permit().await?;
    let mut reader = blocking(move || PartsReader::open_parts(&paths, &password)).await??;
    drop(permit);
    Ok(blocking(move || reader.check_entries().map(|()| reader)).await??)
}

/// Reads an entry on a blocking thread, keeping the reader.
async fn read(reader: &mut Option<PartsReader>, name: &str) -> AppResult<Vec<u8>> {
    let mut r = reader.take().expect("the reader is back after every entry");
    let name = name.to_string();
    let (r, bytes) = blocking(move || {
        let bytes = r.read(&name);
        (r, bytes)
    })
    .await?;
    *reader = Some(r);
    Ok(bytes?)
}

/// The rows of `table`, one JSON object per line of its data entries.
fn data_entries(m: &Manifest, table: &str) -> Vec<String> {
    let prefix = format!("data/{table}/");
    let mut names: Vec<String> =
        m.entries.iter().filter(|e| e.name.starts_with(&prefix)).map(|e| e.name.clone()).collect();
    names.sort();
    names
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = AppResult<Map<String, Value>>> + '_ {
    bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).map_err(|_| Refusal { code: "entry_altered", detail: String::new() }.into()))
}

/// Replaces every id of the backup (as a value or a key) by its new id.
fn remap(v: &mut Value, ids: &HashMap<Uuid, Uuid>) {
    let mapped = |s: &str| (s.len() == 36).then(|| s.parse::<Uuid>().ok()).flatten().and_then(|u| ids.get(&u));
    match v {
        Value::String(s) => {
            if let Some(n) = mapped(s) {
                *s = n.to_string();
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| remap(x, ids)),
        Value::Object(o) => {
            if o.keys().any(|k| mapped(k).is_some()) {
                *o = std::mem::take(o).into_iter().map(|(k, v)| (mapped(&k).map_or(k, |n| n.to_string()), v)).collect();
            }
            // Clearing accounts, receipts, refunds and active or retired payment links
            // all name the installation in a typed provider field. Leave free text alone.
            if let Some(Value::String(provider)) = o.get_mut("provider")
                && let Some(id) = provider.strip_prefix("plugin:").and_then(mapped)
            {
                *provider = format!("plugin:{id}");
            }
            o.values_mut().for_each(|x| remap(x, ids));
        }
        _ => {}
    }
}

/// Sales documents as the app itself stores them: the row's kind is the document's, only issued documents
/// carry payments, and payments are well formed (as `io::restored_payments` checks the JSON backup's).
/// Filed periods are not checked here: the backup brings its own returns, and its payments were checked
/// against them when they were recorded.
async fn check_documents(reader: &mut Option<PartsReader>, m: &Manifest) -> AppResult<()> {
    let mut cheques = HashMap::new();
    for name in data_entries(m, "cheques") {
        let bytes = read(reader, &name).await?;
        for row in lines(&bytes) {
            let row = row?;
            if row.get("direction").and_then(Value::as_str) == Some("in") {
                let invalid = || Refusal { code: "invalid_record", detail: name.clone() };
                let id = row.get("id").and_then(Value::as_str).and_then(|s| s.parse().ok()).ok_or_else(invalid)?;
                let data = row.get("data").and_then(|d| d.get("json")).ok_or_else(invalid)?;
                cheques.insert(id, serde_json::from_value(data.clone()).map_err(|_| invalid())?);
            }
        }
    }
    for name in data_entries(m, "invoices") {
        let bytes = read(reader, &name).await?;
        for row in lines(&bytes) {
            let row = row?;
            let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default();
            let doc = row.get("data").and_then(|d| d.get("json")).cloned();
            let ok =
                doc.and_then(|d| serde_json::from_value::<crate::invoices::InvoiceDoc>(d).ok()).is_some_and(|doc| {
                    text("kind") == doc.input.kind
                        && ["draft", "issued"].contains(&text("status"))
                        && text("id").parse().is_ok_and(|id| {
                            crate::io::restored_payments(&doc, text("status") == "issued", &[], Some((id, &cheques)))
                                .is_ok()
                        })
                });
            if !ok {
                return Err(Refusal { code: "invalid_record", detail: name }.into());
            }
        }
    }
    Ok(())
}

/// What the backup holds, by module, and what was left out (shown before restoring).
async fn summary(st: &AppState, reader: &mut Option<PartsReader>) -> AppResult<Value> {
    let m = reader.as_ref().expect("reader").manifest.clone();
    let mut modules: BTreeMap<&str, u64> = BTreeMap::new();
    for (t, n) in &m.tables {
        *modules.entry(tables::module(t)).or_default() += n;
    }
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in &m.excluded {
        groups.entry(e.group.clone()).or_default().push(e.reason.clone());
    }
    for reasons in groups.values_mut() {
        reasons.dedup();
    }
    let missing = missing_plugins(st, reader, &m).await?.len();
    Ok(json!({
        "company": m.company_name, "exported_at": m.exported_at, "generator": m.generator, "parts": m.parts,
        "modules": modules, "tables": m.tables, "files": m.files, "excluded": groups, "plugins_skipped": missing,
    }))
}

/// Plugin installs whose package this server does not have (they are skipped).
async fn missing_plugins(st: &AppState, reader: &mut Option<PartsReader>, m: &Manifest) -> AppResult<Vec<String>> {
    let mut missing = Vec::new();
    for name in data_entries(m, "plugin_installs") {
        let bytes = read(reader, &name).await?;
        for row in lines(&bytes) {
            let hash = row?.get("package_hash").and_then(Value::as_str).unwrap_or_default().to_string();
            let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM plugin_packages WHERE hash = $1)")
                .bind(&hash)
                .fetch_one(&st.db)
                .await?;
            if !known {
                missing.push(hash);
            }
        }
    }
    Ok(missing)
}

async fn restore(
    st: &AppState,
    ctx: &CompanyCtx,
    job: Uuid,
    password: &str,
    apply: bool,
    info: &mut Value,
) -> AppResult<()> {
    let _place = place(st, job, if apply { "restoring" } else { "checking" }, info).await?;
    let scratch = Scratch::new(job)?;
    let mut reader = Some(open_uploads(st, job, &scratch, password).await?);
    let m = reader.as_ref().expect("reader").manifest.clone();
    let schema: i64 =
        sqlx::query_scalar("SELECT COALESCE(max(version), 0) FROM _sqlx_migrations").fetch_one(&st.db).await?;
    if m.schema > schema {
        return Err(Refusal { code: "newer_version", detail: m.generator.clone() }.into());
    }
    check_documents(&mut reader, &m).await?;
    let summary = summary(st, &mut reader).await?;
    let sealed = crypto::encrypt(&ctx.dek, format!("backup_jobs:{job}").as_bytes(), summary.to_string().as_bytes());
    *info = json!({ "summary_enc": crypto::b64u(&sealed), "rows": m.tables.values().sum::<u64>(), "files": m.files });
    if !apply {
        return Ok(());
    }
    report(&st.db, job, "restoring", info).await?;
    apply_rows(st, ctx, job, &mut reader, &m, info).await
}

/// Another id of the same millisecond and place among those made then (UUID version 7): only its random end is new. What
/// asks when a record was made reads it off the id (`items::ensure_uncounted`).
fn renewed(old: Uuid) -> Uuid {
    if old.get_version_num() != 7 {
        return Uuid::now_v7();
    }
    let mut bytes = old.into_bytes();
    bytes[12..].copy_from_slice(&crypto::random_bytes::<4>());
    Uuid::from_bytes(bytes)
}

/// Writes the backup into this (empty) company in one transaction: new ids for every row, every value
/// re-encrypted with this company's key, numbering sequences and settings as they were.
async fn apply_rows(
    st: &AppState,
    ctx: &CompanyCtx,
    job: Uuid,
    reader: &mut Option<PartsReader>,
    m: &Manifest,
    info: &mut Value,
) -> AppResult<()> {
    let cols = tables::columns(&st.db).await?;
    let fks = tables::foreign_keys(&st.db).await?;
    let order = tables::import_order(&fks);
    let skip_plugins: Vec<String> = missing_plugins(st, reader, m).await?;

    // New ids that keep when their records were made (`renewed`), and with it their order.
    // shortcut: the old → new map stays in memory (about 64 bytes a record) and the restore is one
    // transaction; fine for an SME's books, move the map into a temporary table for very large tenants.
    let mut ids: HashMap<Uuid, Uuid> = HashMap::from([(m.company_id, ctx.id)]);
    // Bank receipts also name their line inside a reference. Only rewrite it
    // for the invoice the line links to, including a match interrupted at this point.
    let mut matched = HashMap::new();
    for table in &order {
        for name in data_entries(m, table) {
            let bytes = read(reader, &name).await?;
            for row in lines(&bytes) {
                let row = row?;
                if let Some(old) = row.get("id").and_then(Value::as_str).and_then(|s| s.parse::<Uuid>().ok()) {
                    let new = *ids.entry(old).or_insert_with(|| renewed(old));
                    if *table == "bank_transactions"
                        && let Some(links) =
                            row.get("data").and_then(|d| d.pointer("/json/links")).and_then(Value::as_array)
                    {
                        for link in links {
                            if link["kind"] == "invoice"
                                && let Some(id) = link["id"].as_str().and_then(|s| s.parse::<Uuid>().ok())
                            {
                                matched.insert((id, old), new);
                            }
                        }
                    }
                }
            }
        }
    }

    // The excise cutoffs this backup is too old to carry: movements, rounding, laboratory evidence, duty paid.
    let mut old_excise = [false; 4];
    // Restoring replaces the books and their filing locks. Exclude ordinary
    // postings before checking emptiness, just as when filing a return. A second restore into the same company
    // waits here (the company row, FOR UPDATE), then finds it no longer empty.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    if !sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(tables::emptiness_sql()))
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(AppError::conflict("company_not_empty", "Restore into a new, empty company"));
    }
    for table in order.iter().rev().filter(|t| tables::is_default(t) && **t != "revisions") {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE {}", tables::scope(table))))
            .bind(ctx.id)
            .execute(&mut *tx)
            .await?;
    }
    let mut users: HashMap<Uuid, bool> = HashMap::new();
    // Rows land in this company only, under new ids, referring to rows of this backup: the file is signed by
    // whoever chose its password, so it may name another company or its records.
    let new_ids: HashSet<Uuid> = ids.values().copied().collect();
    let ours = |v: &Value| v.as_str().and_then(|s| s.parse::<Uuid>().ok()).is_some_and(|u| new_ids.contains(&u));
    let mut old_rules: Vec<&str> = Vec::new();
    let (mut done, total) = (0u64, m.tables.values().sum::<u64>().max(1));
    let mut last_report = OffsetDateTime::now_utc();
    for table in std::iter::once("companies").chain(order.iter().copied()) {
        let columns = cols.get(table).cloned().unwrap_or_default();
        let user_cols: Vec<&str> = fks
            .iter()
            .filter(|(t, c, to)| t == table && to == "users" && c.len() == 1)
            .map(|(_, c, _)| c[0].as_str())
            .collect();
        let refs: Vec<&str> = fks
            .iter()
            .filter(|(t, c, to)| t == table && c.len() == 1 && tables::EXPORTED.iter().any(|(e, _)| e == to))
            .map(|(_, c, _)| c[0].as_str())
            .chain(columns.iter().any(|c| c == "id").then_some("id"))
            // An invoice or a quote, without a foreign key; its reminder stages are unique across companies. Its
            // customer (the timeline) has none either.
            .chain((table == "sales_emails").then_some("doc_id"))
            .chain((table == "sales_emails").then_some("customer_id"))
            .collect();
        let has_company = columns.iter().any(|c| c == "company_id");
        let skipped: Vec<&str> = tables::skipped(table).collect();
        let encrypted = tables::encrypted(table);
        let mut batch: Vec<String> = Vec::new();
        let mut batch_cols: Vec<String> = Vec::new();
        let mut size = 0;
        for name in data_entries(m, table) {
            let bytes = read(reader, &name).await?;
            for row in lines(&bytes) {
                let mut row = Value::Object(row?);
                let key = tables::KEYED.contains(&table).then(|| row.get("id").cloned()).flatten();
                if table == "invoices"
                    && let Some(id) = row["id"].as_str().and_then(|s| s.parse::<Uuid>().ok())
                    && let Some(payments) = row.pointer_mut("/data/json/payments").and_then(Value::as_array_mut)
                {
                    for payment in payments {
                        if let Some(Value::String(reference)) = payment.get_mut("reference") {
                            crate::bank::remap_payment_reference(reference, |old| matched.get(&(id, old)).copied());
                        }
                    }
                }
                remap(&mut row, &ids);
                let Value::Object(mut row) = row else { unreachable!() };
                // The bank knows the instruction by the id it had (or its own key, when it came from a restore too).
                if let (Some(key), Some(doc)) =
                    (key, row.get_mut("data").and_then(|d| d.get_mut("json")).and_then(Value::as_object_mut))
                {
                    doc.entry("key").or_insert(key);
                }
                if table == "plugin_installs"
                    && skip_plugins.iter().any(|h| row.get("package_hash").and_then(Value::as_str) == Some(h))
                {
                    continue;
                }
                if has_company {
                    row.insert("company_id".into(), json!(ctx.id));
                }
                // A send's customer (its timeline) purged after the send (backups made before `trash::purge` cleared
                // it): the send stays, its document reference is checked below.
                if table == "sales_emails" && row.get("customer_id").is_some_and(|v| !v.is_null() && !ours(v)) {
                    row.insert("customer_id".into(), Value::Null);
                }
                // A mandate of a backup made before migration 0316: its signed form's id is read out of the sealed
                // record at the next visit (`direct_debits::index_forms`), and its trash is kept until then.
                if table == "dd_mandates" {
                    row.entry("form_indexed").or_insert(json!(false));
                }
                // Rebuild retention from the restored receipts even if the backup predates migration 0522.
                if table == "files" {
                    row.insert("excise_evidence".into(), Value::Null);
                }
                // A Tax Group the company was in comes back as its own closed copy, under an id the group the other
                // members keep does not have: the company taken out of it, its group years are those of the returns
                // filed with it (`tax_group::Membership`), and the copy is never a group to work with
                // (`consolidation::open_kept`) that would write into those members.
                if table == "tax_group_records" {
                    row.insert("group_id".into(), json!(Uuid::now_v7()));
                    let restored = json!(ctx.id);
                    if let Some(Value::Array(companies)) =
                        row.get_mut("data").and_then(|d| d.pointer_mut("/json/companies"))
                    {
                        companies.retain(|c| *c != restored);
                    }
                }
                for c in &refs {
                    if row.get(*c).is_some_and(|v| !v.is_null() && !ours(v)) {
                        return Err(Refusal { code: "invalid_record", detail: name.clone() }.into());
                    }
                }
                for c in &skipped {
                    row.insert(c.to_string(), Value::Null);
                }
                for c in &user_cols {
                    let Some(user) = row.get(*c).and_then(Value::as_str).and_then(|s| s.parse::<Uuid>().ok()) else {
                        continue;
                    };
                    let known = match users.get(&user) {
                        Some(known) => *known,
                        None => {
                            // People this member shares a company with: probing any other id would tell who
                            // has an account here, and show their name in the restored history.
                            let known: bool = sqlx::query_scalar(
                                "SELECT EXISTS (SELECT 1 FROM memberships a JOIN memberships b USING (company_id) \
                                 WHERE a.user_id = $1 AND b.user_id = $2)",
                            )
                            .bind(ctx.auth.user_id)
                            .bind(user)
                            .fetch_one(&mut *tx)
                            .await?;
                            *users.entry(user).or_insert(known)
                        }
                    };
                    if !known {
                        row.insert(c.to_string(), Value::Null); // someone else, or of another server
                    }
                }
                for c in &encrypted {
                    let plain = match row.get(*c) {
                        None | Some(Value::Null) => continue,
                        Some(v) => match (
                            v.get("json"),
                            v.get("b64").and_then(Value::as_str),
                            v.get("file").and_then(Value::as_str),
                        ) {
                            (Some(doc), _, _) => serde_json::to_vec(doc).map_err(io)?,
                            (_, Some(b), _) => crypto::b64u_decode(b).ok_or_else(|| invalid(table))?,
                            (_, _, Some(f)) => read(reader, f).await?,
                            _ => return Err(invalid(table)),
                        },
                    };
                    let aad = tables::aad(table, c, &row, ctx.id).ok_or_else(|| invalid(table))?;
                    let sealed = Zeroizing::new(plain);
                    let cipher = crypto::encrypt(&ctx.dek, aad.as_bytes(), &sealed);
                    row.insert(c.to_string(), json!(format!("\\x{}", crypto::hex(&cipher))));
                }
                if table == "companies" {
                    old_excise =
                        ["excise_movements_from", "excise_half_up_from", "excise_evidence_from", "excise_paid_from"]
                            .map(|c| !row.contains_key(c));
                    old_rules = ["ledger_rules_from", "ledger_rules2_from"]
                        .into_iter()
                        .filter(|c| !row.contains_key(*c))
                        .collect();
                    restore_company(&mut tx, ctx, row, &columns).await?;
                    continue;
                }
                if batch_cols.is_empty() {
                    batch_cols = columns.iter().filter(|c| row.contains_key(c.as_str())).cloned().collect();
                }
                let text = Value::Object(row).to_string();
                size += text.len();
                batch.push(text);
                if size >= BATCH {
                    done += insert(&mut tx, table, &batch_cols, &mut batch).await?;
                    size = 0;
                }
            }
            if (OffsetDateTime::now_utc() - last_report).whole_seconds() >= 2 {
                last_report = OffsetDateTime::now_utc();
                info["done"] = json!(done);
                info["progress"] = json!(done * 100 / total);
                report(&st.db, job, "restoring", info).await?;
            }
        }
        done += insert(&mut tx, table, &batch_cols, &mut batch).await?;
    }
    // Read the remapped receipts before committing. A supplied flag cannot
    // release their evidence and an ordinary file stays eligible for purge.
    crate::excise::index_declarations(&mut tx, ctx).await?;
    // A backup made before the FTA account was sealed carries its amounts as they were: sealed here.
    crate::tax_account::restored(&mut tx, ctx).await?;
    if old_excise.contains(&true) {
        // Apply the original upgrades (migrations 0521, 0097, 0230 and 0190) at restore time only to fields absent from
        // the archive. An explicit NULL is already a decision for this company.
        sqlx::query(
            "WITH saved AS (
                 SELECT max(period_end) AS last_period, max(period_end) FILTER (WHERE kind='excise') AS last_excise
                 FROM filings WHERE company_id=$1 AND status IN ('approved','submitted','filed')
             )
             UPDATE companies SET
                 excise_movements_from = CASE WHEN $2 THEN greatest(books_closed_until,last_period)+1
                                              ELSE excise_movements_from END,
                 excise_half_up_from = CASE WHEN $3 THEN greatest(books_closed_until,last_excise)+1
                                            ELSE excise_half_up_from END,
                 excise_evidence_from = CASE WHEN $4 THEN greatest(books_closed_until,last_excise)+1
                                             ELSE excise_evidence_from END,
                 excise_paid_from = CASE WHEN $5 THEN greatest(books_closed_until,last_period)+1
                                         ELSE excise_paid_from END
             FROM saved WHERE id=$1",
        )
        .bind(ctx.id)
        .bind(old_excise[0])
        .bind(old_excise[1])
        .bind(old_excise[2])
        .bind(old_excise[3])
        .execute(&mut *tx)
        .await?;
    }
    if !m.tables.contains_key("project_time_billings") {
        // Migration 0582: the time each draft invoice holds, which an older backup knows by the entries' own link only.
        sqlx::query(
            "INSERT INTO project_time_billings (invoice_id, company_id, entry_id, entry_version) \
             SELECT t.invoice_id, t.company_id, t.id, t.updated_at \
             FROM time_entries t JOIN invoices i ON i.id = t.invoice_id AND i.company_id = t.company_id \
             WHERE i.status = 'draft' AND t.company_id = $1",
        )
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    }
    for rules in old_rules {
        // Apply the same cutoff as migrations 0540 and 0990, once the returns have been restored.
        // An explicit null in a newer backup already means the current rules apply throughout.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE companies c SET {rules} = greatest(c.books_closed_until, (
                 SELECT max(period_end) FROM filings WHERE company_id=c.id AND status IN ('approved','submitted','filed')
             ), (
                 SELECT max(period_end) FROM vat_group_periods WHERE company_id=c.id
             )) + 1 WHERE c.id=$1"
        )))
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    }
    // Invalidate every prior period check, even when the close date is unchanged. The company the backup came from may
    // still be in use: this one sends and issues nothing on its own until told (`registry::automate`).
    sqlx::query("UPDATE companies SET filed_seq = filed_seq + 1, automation_paused = true WHERE id = $1")
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    let details = json!({ "format": "full", "job": job, "rows": done, "files": m.files });
    ctx.audit_tx(&mut tx, "data.imported", details).await?;
    // The job's end with its records: a server that stops right after the commit has not failed the restore.
    info["restored"] = json!(done);
    report(&mut *tx, job, "restored", info).await?;
    tx.commit().await?;
    Ok(())
}

/// Whether the company's audit log shows `action` for a record (`details.{field}` = `id`) made at `created_at`, or
/// the record came with a full backup restored after it was made: the audit log stays on the server that wrote it
/// (`tables::EXCLUDED`), so what it would tell of a restored record is unknown and counts as done.
pub async fn logged_or_restored(
    st: &AppState,
    ctx: &CompanyCtx,
    action: &str,
    field: &str,
    id: Uuid,
    created_at: OffsetDateTime,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND ((action = $2 AND details->>$3 = $4) \
         OR (action = 'data.imported' AND details->>'format' = 'full' AND created_at > $5)))",
    )
    .bind(ctx.id)
    .bind(action)
    .bind(field)
    .bind(id.to_string())
    .bind(created_at)
    .fetch_one(&st.db)
    .await?)
}

fn invalid(table: &str) -> AppError {
    Refusal { code: "entry_altered", detail: format!("data/{table}") }.into()
}

async fn insert(tx: &mut sqlx::PgConnection, table: &str, cols: &[String], batch: &mut Vec<String>) -> AppResult<u64> {
    if batch.is_empty() {
        return Ok(0);
    }
    let list = cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    let rows = format!("[{}]", batch.join(","));
    let n = batch.len() as u64;
    batch.clear();
    // Table and column names come from `tables::EXPORTED` and the database catalog, never from the file.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {table} ({list}) SELECT {list} FROM jsonb_populate_recordset(NULL::{table}, $1::text::jsonb)"
    )))
    .bind(rows)
    .execute(&mut *tx)
    .await?;
    Ok(n)
}

/// The company row: profile, logo, settings and numbering of the backup; this company's keys stay.
async fn restore_company(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    mut row: Map<String, Value>,
    columns: &[String],
) -> AppResult<()> {
    // Migration 0100 for older backups. An explicit null means this company already recorded payments.
    row.entry("bills_open_from").or_insert_with(|| json!(crate::invoices::today().to_string()));
    let cols: Vec<&String> = columns
        .iter()
        .filter(|c| tables::COMPANY_COLUMNS.contains(&c.as_str()) && row.contains_key(c.as_str()))
        .collect();
    let list = cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE companies SET ({list}) = (SELECT {list} FROM jsonb_populate_record(NULL::companies, $1::text::jsonb)) WHERE id = $2"
    )))
    .bind(Value::Object(row).to_string())
    .bind(ctx.id)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scratch folder of a job at work stays, whichever process works on it and whatever its database says; one whose
    /// process is gone goes at the next round, one that could not be locked once it lay still for a day; a folder this
    /// program did not make stays.
    #[test]
    fn scratch_folders_left_behind_are_removed() {
        let tmp = std::env::temp_dir().join(format!("fiscenvo-sweep-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let at_work = Scratch::make(&tmp, Uuid::now_v7()).unwrap();
        std::fs::write(at_work.dir.join("part-001.zip"), b"x").unwrap();
        // The lock goes with the process; the folder and its files stay.
        let mut dead = std::mem::ManuallyDrop::new(Scratch::make(&tmp, Uuid::now_v7()).unwrap());
        std::fs::write(dead.dir.join("upload-1.zip"), b"x").unwrap();
        dead.lock = None;
        let made = |name: &str, file: &str, hours: u64| {
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), b"x").unwrap();
            let then = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
            for path in [dir.join(file), dir.clone()] {
                std::fs::File::open(path).unwrap().set_modified(then).unwrap();
            }
            dir
        };
        let name = || format!("{SCRATCH}{}-{}", Uuid::now_v7(), Uuid::new_v4().simple());
        let old = made(&name(), FRESH_LOCK, 25);
        let recent = made(&name(), FRESH_LOCK, 23);
        // Somebody else's, whatever they are called and however long they lay there.
        let others = [
            made("someone-elses-folder", SCRATCH_LOCK, 100),
            made(&format!("{SCRATCH}december"), SCRATCH_LOCK, 100),
            made(&format!("{SCRATCH}{}", Uuid::now_v7()), SCRATCH_LOCK, 100),
            made(&format!("{}-copy", name()), SCRATCH_LOCK, 100),
            made(&name(), "company-part-01-of-01.zip", 100),
        ];
        sweep_scratch(&tmp);
        assert_eq!([&at_work.dir, &recent].map(|d| d.exists()), [true; 2]);
        assert_eq!([&dead.dir, &old].map(|d| d.exists()), [false; 2]);
        assert_eq!(others.each_ref().map(|d| d.exists()), [true; 5], "{others:?}");
        let dir = at_work.dir.clone();
        drop(at_work);
        assert!(!dir.exists(), "removed with its job");
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn names_and_remap() {
        assert_eq!(slug("Falcon Trading L.L.C."), "falcon-trading-l-l-c");
        assert_eq!(slug("شركة"), "company");
        let d = time::macros::date!(2026 - 12 - 12);
        assert_eq!(part_name("Falcon", d, 1, 3), "falcon-2026-12-12-part-01-of-03.zip");
        let (a, b, x) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::new_v4());
        let ids = HashMap::from([(a, b)]);
        let mut v = json!({ "id": a.to_string(), "other": x.to_string(), "nested": [{ a.to_string(): a.to_string() }],
                            "file": format!("files/expenses/attachment_enc/{a}.pdf") });
        v["provider"] = json!(format!("plugin:{a}"));
        v["payments"] = json!([{"provider":format!("plugin:{a}")}, {"provider":format!("plugin:{x}")}]);
        v["note"] = v["provider"].clone();
        remap(&mut v, &ids);
        assert_eq!(v["provider"], format!("plugin:{b}"));
        assert_eq!(v["payments"][0]["provider"], v["provider"]);
        assert_eq!(v["payments"][1]["provider"], format!("plugin:{x}"));
        assert_eq!(v["note"], format!("plugin:{a}"));
        assert_eq!(v["id"], b.to_string());
        assert_eq!(v["other"], x.to_string(), "ids not in the backup stay");
        assert_eq!(v["nested"][0][b.to_string()], b.to_string(), "map keys too");
        assert_eq!(v["file"], format!("files/expenses/attachment_enc/{a}.pdf"), "entry names are not ids");
    }

    /// More parts than a restore takes fail the export with a clear reason, instead of making a backup that
    /// cannot be restored.
    #[tokio::test]
    async fn exports_stop_at_the_part_limit() {
        let dir = std::env::temp_dir().join(format!("fiscenvo-parts-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // A 1-byte limit: every entry starts a part of its own.
        let mut w = Some(PartsWriter::new(&dir, 1, Zeroizing::new("a long backup passphrase".into())));
        for i in 0..archive::MAX_PARTS {
            add(&mut w, format!("files/{i}"), vec![1]).await.unwrap();
        }
        let err = add(&mut w, "files/one-more".into(), vec![1]).await.unwrap_err();
        assert!(matches!(err, AppError::Api { code: "too_many_parts", .. }), "{err:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
