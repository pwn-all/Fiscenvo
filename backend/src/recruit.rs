//! Recruitment (docs/PEOPLE.md "Recruitment"): job positions, an optional public careers page with an apply
//! form, an applicant pipeline with configurable stages (notes, interviews with email invitations, rating,
//! offer), hiring into an employee profile, and the retention purge of rejected applicants.
//!
//! The careers page shows what the company publishes (its name and open positions), so that snapshot is
//! stored as published. Applications are personal data: the server seals each one at once to the careers
//! key pair, whose secret key is sealed with the company key; the next owner or admin who lists applicants
//! opens them into records sealed with the company key, like inbound e-invoices (`inbound.rs`).
use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::ReqMeta;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::people::{self, ProfileIn};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, mail, rfc3339};

/// A CV: PDF or a picture, up to 3 MB.
const CV_MAX: usize = 3 * 1024 * 1024;
const JOB_STATUSES: &[&str] = &["draft", "open", "closed"];

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct JobData {
    pub title: String,
    pub department: Option<String>,
    pub location: Option<String>,
    pub contract_type: Option<String>,
    pub description: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct JobIn {
    status: String,
    #[serde(flatten)]
    data: JobData,
}

struct Job {
    id: Uuid,
    status: String,
    data: JobData,
}

impl Job {
    fn to_json(&self) -> Value {
        let mut o = serde_json::to_value(&self.data).expect("serialises");
        o["id"] = json!(self.id);
        o["status"] = json!(self.status);
        o
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Note {
    pub at: String,
    pub by: String,
    pub text: String,
}

/// An interview at `at` (UAE time, `YYYY-MM-DDTHH:MM`) with members of the company.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Interview {
    pub at: String,
    pub minutes: u16,
    pub location: Option<String>,
    pub interviewers: Vec<Uuid>,
    pub by: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Offer {
    pub start_date: Option<String>,
    /// Proposed monthly salary in AED.
    pub salary: Option<Decimal>,
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ApplicantData {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub message: Option<String>,
    /// "careers" (the public page) or "manual".
    pub source: String,
    /// When the applicant accepted the privacy notice on the careers page.
    pub consent_at: Option<String>,
    pub cv_name: Option<String>,
    pub cv_mime: Option<String>,
    /// 1 to 5.
    pub rating: Option<u8>,
    pub offer: Option<Offer>,
    pub notes: Vec<Note>,
    pub interviews: Vec<Interview>,
    pub employee_id: Option<Uuid>,
}

struct Applicant {
    id: Uuid,
    job_id: Option<Uuid>,
    status: String,
    stage: String,
    data: ApplicantData,
    has_cv: bool,
    created_at: OffsetDateTime,
    decided_at: Option<OffsetDateTime>,
}

fn uae_now() -> String {
    let now = OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4));
    format!("{} {:02}:{:02}", now.date(), now.hour(), now.minute())
}

impl Applicant {
    fn to_json(&self, full: bool) -> Value {
        let d = &self.data;
        let now = uae_now().replace(' ', "T");
        let next = d.interviews.iter().map(|i| i.at.as_str()).filter(|at| *at >= now.as_str()).min();
        let mut o = json!({
            "id": self.id, "job_id": self.job_id, "status": self.status, "stage": self.stage, "name": d.name,
            "email": d.email, "phone": d.phone, "source": d.source, "rating": d.rating, "has_cv": self.has_cv,
            "next_interview": next, "notes_count": d.notes.len(), "employee_id": d.employee_id,
            "created_at": rfc3339(self.created_at), "decided_at": self.decided_at.map(rfc3339),
        });
        if full {
            for (k, val) in [
                ("message", json!(d.message)),
                ("consent_at", json!(d.consent_at)),
                ("cv_name", json!(d.cv_name)),
                ("offer", json!(d.offer)),
                ("notes", json!(d.notes)),
                ("interviews", json!(d.interviews)),
            ] {
                o[k] = val;
            }
        }
        o
    }
}

/// What the careers page seals: the application as typed, with the CV.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Application {
    name: String,
    email: String,
    phone: Option<String>,
    message: Option<String>,
    consent_at: String,
    cv_name: Option<String>,
    cv_mime: String,
    cv: String,
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// PDF names that run code or carry other files when the document is opened, and `/Encrypt` (an encrypted
/// file's object streams cannot be read, so it cannot be checked).
const ACTIVE_NAMES: [&[u8]; 8] =
    [b"JavaScript", b"JS", b"Launch", b"EmbeddedFile", b"EmbeddedFiles", b"RichMedia", b"XFA", b"Encrypt"];
/// Most bytes inflated from a PDF's object streams: more is a crafted file (a deflate bomb).
const OBJSTM_MAX: u64 = 32 * 1024 * 1024;

/// Name tokens of PDF bytes with `#xx` escapes decoded (ISO 32000-1 7.3.5: `/J#61vaScript` is `/JavaScript`). A
/// name ends at a delimiter or whitespace (7.2.2); longer ones than any checked name are cut, not kept whole.
fn pdf_names(bytes: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    const END: &[u8] = b"\x00 \t\r\n\x0c()<>[]{}/%";
    let hex = |b: u8| (b as char).to_digit(16);
    let mut i = 0;
    std::iter::from_fn(move || {
        let start = i + bytes.get(i..)?.iter().position(|b| *b == b'/')? + 1;
        let mut name = Vec::new();
        let mut j = start;
        while let Some(&b) = bytes.get(j).filter(|b| !END.contains(b)) {
            let decoded = match (b, bytes.get(j + 1).and_then(|h| hex(*h)), bytes.get(j + 2).and_then(|l| hex(*l))) {
                (b'#', Some(h), Some(l)) => {
                    j += 2;
                    (h * 16 + l) as u8
                }
                _ => b,
            };
            if name.len() <= 16 {
                name.push(decoded);
            }
            j += 1;
        }
        i = j;
        Some(name)
    })
}

/// Whether the PDF runs code or carries other files when it is opened: one of `ACTIVE_NAMES` as a name token,
/// in the file or inside a compressed object stream. An object stream that cannot be read (another filter, a
/// predictor, a broken or oversized stream) counts as active. The one check of every PDF that arrives from outside
/// and is opened in the browser: careers CVs, employees' own documents (people.rs), supplier invoices
/// (supplier_portal.rs), uploads through file request links (files/links.rs).
// shortcut: nothing is virus-scanned; plug in a scanner (ClamAV) when the hosting has one.
pub fn pdf_active(bytes: &[u8]) -> bool {
    use std::io::Read;
    let active = |b: &[u8]| pdf_names(b).any(|n| ACTIVE_NAMES.contains(&n.as_slice()));
    if active(bytes) {
        return true;
    }
    let mut budget = OBJSTM_MAX;
    let (mut at, mut prev) = (0, 0);
    while let Some(kw) = bytes.get(at..).and_then(|b| b.windows(6).position(|w| w == b"stream")).map(|p| p + at) {
        // The dictionary is after the last `obj` before the keyword; never before the previous keyword (linear).
        let region = &bytes[prev..kw];
        (prev, at) = (kw, kw + 6);
        // `stream` then an end of line; not the end of `endstream`.
        let Some(eol) = [b"\r\n".as_slice(), b"\n"].into_iter().find(|e| bytes[at..].starts_with(e)) else { continue };
        if bytes[..kw].ends_with(b"end") {
            continue;
        }
        let dict = &region[region.windows(3).rposition(|w| w == b"obj").unwrap_or(0)..];
        let names: Vec<Vec<u8>> = pdf_names(dict).collect();
        let has = |n: &[u8]| names.iter().any(|x| x == n);
        // A plain object stream was read with the rest of the file.
        if !has(b"ObjStm") || !has(b"Filter") {
            continue;
        }
        let other_filter = names.iter().any(|n| n != b"FlateDecode" && (n.ends_with(b"Decode") || n == b"Crypt"));
        if !has(b"FlateDecode") || other_filter || has(b"DecodeParms") {
            return true;
        }
        // The decoder stops at the end of the zlib data; the budget bounds the work on overlapping streams.
        let mut out = Vec::new();
        let read = flate2::read::ZlibDecoder::new(&bytes[at + eol.len()..]).take(budget + 1).read_to_end(&mut out);
        if read.is_err() || out.len() as u64 > budget || active(&out) {
            return true;
        }
        budget -= out.len() as u64;
    }
    false
}

/// A CV from a data URL: PDF, PNG, JPEG or WebP by its first bytes (never by its name), at most 3 MB, and no
/// PDF with active content.
pub fn parse_cv(data_url: &str) -> AppResult<(Vec<u8>, &'static str)> {
    let bytes = data_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("cv", "invalid"))?;
    if bytes.len() > CV_MAX {
        return Err(AppError::field("cv", "too_large"));
    }
    let mime = crate::expenses::file_type(&bytes).ok_or_else(|| AppError::field("cv", "invalid_file"))?;
    if mime == "application/pdf" && pdf_active(&bytes) {
        return Err(AppError::field("cv", "active_content"));
    }
    Ok((bytes, mime))
}

fn cv_aad(id: Uuid) -> String {
    format!("applicants-cv:{id}")
}

fn careers_aad(cid: Uuid) -> Vec<u8> {
    format!("careers:{cid}").into_bytes()
}

fn sealed_aad(cid: Uuid, id: Uuid) -> Vec<u8> {
    format!("careers-sealed:{cid}:{id}").into_bytes()
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

async fn load_jobs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Job>> {
    let rows = sqlx::query("SELECT id, status, data FROM job_positions WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Job {
                id,
                status: r.get("status"),
                data: open_doc(&ctx.dek, "job_positions", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

const APPLICANT_COLS: &str =
    "id, job_id, status, stage, data, cv_file_enc IS NOT NULL AS has_cv, created_at, decided_at";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Applicant> {
    let id: Uuid = r.get("id");
    Ok(Applicant {
        id,
        job_id: r.get("job_id"),
        status: r.get("status"),
        stage: r.get("stage"),
        data: open_doc(&ctx.dek, "applicants", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        has_cv: r.get("has_cv"),
        created_at: r.get("created_at"),
        decided_at: r.get("decided_at"),
    })
}

/// Opens the applications that arrived sealed to the careers key since a member last looked, a few at a time:
/// each holds a CV of up to 3 MB, and a busy careers page can collect hundreds before anyone looks.
async fn open_pending(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    const BATCH: i64 = 10;
    let pending: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM applicants WHERE company_id = $1 AND sealed IS NOT NULL)")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if !pending {
        return Ok(());
    }
    let enc: Vec<u8> = sqlx::query_scalar("SELECT secret_enc FROM careers WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::internal("sealed applications without a careers key"))?;
    let secret = crypto::decrypt_key(&ctx.dek, &careers_aad(ctx.id), &enc)?;
    let first = people::load_settings(st, ctx).await?.stages.first().map(|s| s.id.clone()).unwrap_or_default();
    loop {
        // Rows another request is opening are skipped: it stores them.
        let mut tx = ctx.begin(&st.db).await?;
        let rows = sqlx::query(
            "SELECT id, sealed FROM applicants WHERE company_id = $1 AND sealed IS NOT NULL \
             ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED",
        )
        .bind(ctx.id)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        for r in &rows {
            let id: Uuid = r.get("id");
            let plain =
                crypto::open_sealed(&secret, &sealed_aad(ctx.id, id), r.get::<Vec<u8>, _>("sealed").as_slice())?;
            let a: Application =
                serde_json::from_slice(&plain).map_err(|_| AppError::internal("unreadable sealed application"))?;
            let cv = crypto::b64u_decode(&a.cv).ok_or_else(|| AppError::internal("unreadable sealed application"))?;
            let data = ApplicantData {
                name: a.name,
                email: Some(a.email),
                phone: a.phone,
                message: a.message,
                source: "careers".into(),
                consent_at: Some(a.consent_at),
                cv_name: a.cv_name,
                cv_mime: Some(a.cv_mime),
                ..Default::default()
            };
            sqlx::query(
                "UPDATE applicants SET data = $3, cv_file_enc = $4, sealed = NULL, stage = $5, updated_at = now() \
                 WHERE id = $1 AND company_id = $2",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "applicants", id, &data))
            .bind(crypto::encrypt(&ctx.dek, cv_aad(id).as_bytes(), &cv))
            .bind(&first)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }
}

async fn load_applicants(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Applicant>> {
    open_pending(st, ctx).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {APPLICANT_COLS} FROM applicants WHERE company_id = $1 AND data IS NOT NULL ORDER BY created_at DESC"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

async fn load_applicant(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, lock: bool) -> AppResult<Applicant> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {APPLICANT_COLS} FROM applicants WHERE id = $1 AND company_id = $2 AND data IS NOT NULL{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

async fn save(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, a: &Applicant) -> AppResult<()> {
    sqlx::query(
        "UPDATE applicants SET job_id = $3, status = $4, stage = $5, data = $6, decided_at = $7, updated_at = now() \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(a.id)
    .bind(ctx.id)
    .bind(a.job_id)
    .bind(&a.status)
    .bind(&a.stage)
    .bind(seal_doc(&ctx.dek, "applicants", a.id, &a.data))
    .bind(a.decided_at)
    .execute(conn)
    .await?;
    Ok(())
}

/// Changes an applicant under its row lock, so notes, interviews and edits never overwrite each other.
/// An applicant's name (a file linked to them, files.rs); hidden from no one who reaches People.
pub async fn applicant_name(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    let mut conn = st.db.acquire().await?;
    Ok(load_applicant(&mut conn, ctx, id, false).await?.data.name)
}

async fn modify(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    change: impl FnOnce(&mut Applicant) -> AppResult<()>,
) -> AppResult<Applicant> {
    let mut tx = ctx.begin(&st.db).await?;
    let mut a = load_applicant(&mut tx, ctx, id, true).await?;
    change(&mut a)?;
    save(&mut tx, ctx, &a).await?;
    tx.commit().await?;
    Ok(a)
}

fn active(a: &Applicant) -> AppResult<()> {
    if a.status == "active" {
        Ok(())
    } else {
        Err(AppError::conflict("not_active", "This applicant was already hired or rejected"))
    }
}

// ---------------------------------------------------------------------------
// The careers page
// ---------------------------------------------------------------------------

/// Republishes the careers page (if the company has one) from the open positions. Never fails the change
/// that triggered it: a failure is logged and the next change catches up.
pub async fn refresh_careers(st: &AppState, ctx: &CompanyCtx) {
    if let Err(e) = Box::pin(refresh(st, ctx)).await {
        tracing::warn!("careers page refresh failed: {e:?}");
    }
}

async fn refresh(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM careers WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if !exists {
        return Ok(());
    }
    let profile = ctx.profile(&st.db).await?;
    let retention = people::load_settings(st, ctx).await?.retention_days;
    let jobs: Vec<Job> = load_jobs(st, ctx).await?.into_iter().filter(|j| j.status == "open").collect();
    let page = json!({
        "company": profile.display_name(), "brand_color": profile.brand_color, "retention_days": retention,
        "jobs": jobs.iter().map(|j| { let mut o = serde_json::to_value(&j.data).expect("serialises"); o["id"] = json!(j.id); o }).collect::<Vec<_>>(),
        "generated_at": rfc3339(OffsetDateTime::now_utc()),
    });
    let open: Vec<Uuid> = jobs.iter().map(|j| j.id).collect();
    sqlx::query("UPDATE careers SET page = $2, open_jobs = $3, refreshed_at = now() WHERE company_id = $1")
        .bind(ctx.id)
        .bind(&page)
        .bind(&open)
        .execute(&st.db)
        .await?;
    Ok(())
}

async fn careers_json(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let r = sqlx::query("SELECT id, active, refreshed_at FROM careers WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    Ok(match r {
        None => json!({ "enabled": false }),
        Some(r) => json!({
            "enabled": true, "active": r.get::<bool, _>("active"), "refreshed_at": rfc3339(r.get("refreshed_at")),
            "url": format!("{}/careers/{}", st.cfg.public_url.trim_end_matches('/'), r.get::<Uuid, _>("id")),
        }),
    })
}

async fn get_careers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(careers_json(&st, &ctx).await?))
}

/// Publishes the careers page: a new link and key pair the first time, else the same link again.
async fn publish(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let (secret, public) = crypto::keypair();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO careers (company_id, id, public_key, secret_enc) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id) DO UPDATE SET active = true",
    )
    .bind(ctx.id)
    .bind(Uuid::new_v4()) // random: the link is the page's only secret
    .bind(public.to_vec())
    .bind(crypto::encrypt(&ctx.dek, &careers_aad(ctx.id), secret.as_ref()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    refresh(&st, &ctx).await?;
    ctx.audit(&st.db, "recruitment.careers_published", json!({})).await;
    Ok(Json(careers_json(&st, &ctx).await?))
}

/// Takes the page offline; the link and key are kept, so applications already sent stay readable.
async fn unpublish(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    sqlx::query("UPDATE careers SET active = false WHERE company_id = $1").bind(ctx.id).execute(&st.db).await?;
    ctx.audit(&st.db, "recruitment.careers_unpublished", json!({})).await;
    Ok(Json(careers_json(&st, &ctx).await?))
}

fn private(body: Value, status: StatusCode) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn public_page(State(st): State<AppState>, meta: ReqMeta, Path(id): Path<Uuid>) -> AppResult<Response> {
    st.guard.hit(&format!("careers-view:{}", meta.ip), 300, 3600).await?;
    let page: Value = sqlx::query_scalar("SELECT page FROM careers WHERE id = $1 AND active")
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(private(page, StatusCode::OK))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApplyIn {
    job_id: Option<Uuid>,
    name: String,
    email: String,
    phone: Option<String>,
    message: Option<String>,
    cv: Option<String>,
    cv_name: Option<String>,
    consent: bool,
    /// Hidden from people: a bot that fills it gets a polite answer and nothing is stored.
    website: Option<String>,
}

/// The apply form: no session, so the application is sealed to the careers key at once. Rate-limited per
/// address (5 an hour) and per page (200 a day).
async fn apply(
    State(st): State<AppState>,
    meta: ReqMeta,
    Path(id): Path<Uuid>,
    Input(req): Input<ApplyIn>,
) -> AppResult<Response> {
    st.guard.hit(&format!("careers-apply:{}", meta.ip), 5, 3600).await?;
    let r = sqlx::query("SELECT company_id, open_jobs, public_key FROM careers WHERE id = $1 AND active")
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let company: Uuid = r.get("company_id");
    if req.website.is_some() {
        return Ok(private(json!({ "received": true }), StatusCode::ACCEPTED));
    }
    let open: Vec<Uuid> = r.get("open_jobs");
    let mut e = Errors::default();
    if !req.job_id.is_some_and(|j| open.contains(&j)) {
        e.add("job_id", if req.job_id.is_none() { "required" } else { "closed" });
    }
    e.text("name", &req.name, 1, 120);
    if !v::is_email(&req.email) {
        e.add("email", if req.email.is_empty() { "required" } else { "invalid_email" });
    }
    e.opt("phone", &req.phone, v::is_phone, "invalid");
    e.opt_text("message", &req.message, 4000);
    e.opt_text("cv_name", &req.cv_name, 200);
    if !req.consent {
        e.add("consent", "required");
    }
    if req.cv.is_none() {
        e.add("cv", "required");
    }
    e.finish()?;
    let (cv, mime) = parse_cv(req.cv.as_deref().unwrap_or_default())?;
    // Counted only for an application that is stored: bots and broken forms do not use up the page's day.
    st.guard.hit(&format!("careers-apply-page:{id}"), 200, 86_400).await?;
    let application = Application {
        name: req.name,
        email: req.email,
        phone: req.phone,
        message: req.message,
        consent_at: rfc3339(OffsetDateTime::now_utc()),
        cv_name: req.cv_name.as_deref().map(crate::files::base_name).filter(|f| !f.is_empty()),
        cv_mime: mime.into(),
        cv: crypto::b64u(&cv),
    };
    let public: [u8; 32] =
        r.get::<Vec<u8>, _>("public_key").try_into().map_err(|_| AppError::internal("bad careers key"))?;
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(&application).expect("serialises"));
    let applicant = Uuid::now_v7();
    sqlx::query("INSERT INTO applicants (id, company_id, job_id, sealed) VALUES ($1, $2, $3, $4)")
        .bind(applicant)
        .bind(company)
        .bind(req.job_id)
        .bind(crypto::seal(&public, &sealed_aad(company, applicant), &plain)?)
        .execute(&st.db)
        .await?;
    crate::audit(
        &st.db,
        Some(company),
        None,
        "recruitment.application_received",
        json!({ "applicant_id": applicant }),
        &meta.ip,
    )
    .await;
    Ok(private(json!({ "received": true }), StatusCode::ACCEPTED))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/recruitment";
    Router::new()
        .route(&format!("{p}/jobs"), get(list_jobs).post(create_job))
        .route(&format!("{p}/jobs/{{id}}"), axum::routing::put(update_job).delete(delete_job))
        .route(&format!("{p}/careers"), get(get_careers).post(publish).delete(unpublish))
        .route(&format!("{p}/applicants"), get(list).post(create))
        .route(&format!("{p}/applicants/{{id}}"), get(read).put(update).delete(remove))
        .route(&format!("{p}/applicants/{{id}}/cv"), get(cv))
        .route(&format!("{p}/applicants/{{id}}/notes"), post(add_note))
        .route(&format!("{p}/applicants/{{id}}/interviews"), post(schedule))
        .route(&format!("{p}/applicants/{{id}}/reject"), post(reject))
        .route(&format!("{p}/applicants/{{id}}/hire"), post(hire))
}

pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/careers/{id}", get(public_page)).route("/api/careers/{id}/apply", post(apply))
}

fn check_job(j: &JobIn) -> AppResult<()> {
    let mut e = Errors::default();
    if !JOB_STATUSES.contains(&j.status.as_str()) {
        e.add("status", "invalid");
    }
    e.text("title", &j.data.title, 1, 120);
    e.opt_text("department", &j.data.department, 120);
    e.opt_text("location", &j.data.location, 120);
    e.opt_text("description", &j.data.description, 5000);
    if j.data.contract_type.as_deref().is_some_and(|t| !people::CONTRACT_TYPES.contains(&t)) {
        e.add("contract_type", "invalid");
    }
    e.finish()
}

async fn list_jobs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_jobs(&st, &ctx).await?.iter().map(Job::to_json).collect()))
}

async fn create_job(State(st): State<AppState>, ctx: CompanyCtx, Input(j): Input<JobIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    check_job(&j)?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO job_positions (id, company_id, status, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(&j.status)
        .bind(seal_doc(&ctx.dek, "job_positions", id, &j.data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recruitment.job_created", json!({ "job_id": id, "status": j.status })).await;
    refresh_careers(&st, &ctx).await;
    Ok((StatusCode::CREATED, Json(Job { id, status: j.status, data: j.data }.to_json())).into_response())
}

async fn update_job(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(j): Input<JobIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    check_job(&j)?;
    let mut tx = ctx.begin(&st.db).await?;
    let done = sqlx::query(
        "UPDATE job_positions SET status = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&j.status)
    .bind(seal_doc(&ctx.dek, "job_positions", id, &j.data))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    tx.commit().await?;
    ctx.audit(&st.db, "recruitment.job_updated", json!({ "job_id": id, "status": j.status })).await;
    refresh_careers(&st, &ctx).await;
    Ok(Json(Job { id, status: j.status, data: j.data }.to_json()))
}

async fn delete_job(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    // Its applicants stay, without a position.
    let done = sqlx::query("DELETE FROM job_positions WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "recruitment.job_deleted", json!({ "job_id": id })).await;
    refresh_careers(&st, &ctx).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_applicants(&st, &ctx).await?.iter().map(|a| a.to_json(false)).collect()))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut conn = st.db.acquire().await?;
    Ok(Json(load_applicant(&mut conn, &ctx, id, false).await?.to_json(true)))
}

/// What an owner or admin types about an applicant.
#[derive(Deserialize, Default)]
#[serde(default)]
struct ApplicantIn {
    name: String,
    email: Option<String>,
    phone: Option<String>,
    message: Option<String>,
    job_id: Option<Uuid>,
    stage: Option<String>,
    rating: Option<u8>,
    offer: Option<Offer>,
    /// A data URL; only when adding an applicant by hand.
    cv: Option<String>,
    cv_name: Option<String>,
}

async fn check_applicant(st: &AppState, ctx: &CompanyCtx, a: &ApplicantIn) -> AppResult<String> {
    let mut e = Errors::default();
    e.text("name", &a.name, 1, 120);
    e.opt("email", &a.email, v::is_email, "invalid_email");
    e.opt("phone", &a.phone, v::is_phone, "invalid");
    e.opt_text("message", &a.message, 4000);
    if a.rating.is_some_and(|r| !(1..=5).contains(&r)) {
        e.add("rating", "out_of_range");
    }
    if let Some(o) = &a.offer {
        e.opt("offer.start_date", &o.start_date, |d| v::parse_date(d).is_some(), "invalid_date");
        if let Some(s) = o.salary {
            e.decimal("offer.salary", s, Decimal::ZERO, Decimal::from(10_000_000), 2);
        }
        e.opt_text("offer.note", &o.note, 1000);
    }
    let stages = people::load_settings(st, ctx).await?.stages;
    let stage = a.stage.clone().or_else(|| stages.first().map(|s| s.id.clone())).unwrap_or_default();
    if !stages.iter().any(|s| s.id == stage) {
        e.add("stage", "invalid");
    }
    if let Some(j) = a.job_id {
        if !load_jobs(st, ctx).await?.iter().any(|x| x.id == j) {
            e.add("job_id", "not_found");
        }
    }
    e.finish()?;
    Ok(stage)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(a): Input<ApplicantIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let stage = check_applicant(&st, &ctx, &a).await?;
    let cv = a.cv.as_deref().map(parse_cv).transpose()?;
    let id = Uuid::now_v7();
    let data = ApplicantData {
        name: a.name,
        email: a.email,
        phone: a.phone,
        message: a.message,
        source: "manual".into(),
        cv_name: a.cv_name.as_deref().map(crate::files::base_name).filter(|f| !f.is_empty() && cv.is_some()),
        cv_mime: cv.as_ref().map(|c| c.1.to_string()),
        rating: a.rating,
        offer: a.offer,
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO applicants (id, company_id, job_id, stage, data, cv_file_enc) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(a.job_id)
    .bind(&stage)
    .bind(seal_doc(&ctx.dek, "applicants", id, &data))
    .bind(cv.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, cv_aad(id).as_bytes(), b)))
    .execute(&mut *tx)
    .await?;
    let a = load_applicant(&mut tx, &ctx, id, false).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recruitment.applicant_created", json!({ "applicant_id": id })).await;
    Ok((StatusCode::CREATED, Json(a.to_json(true))).into_response())
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(input): Input<ApplicantIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let stage = check_applicant(&st, &ctx, &input).await?;
    let mut moved = false;
    let a = modify(&st, &ctx, id, |a| {
        active(a)?;
        let d = &mut a.data;
        (d.name, d.email, d.phone, d.message, d.rating, d.offer) =
            (input.name, input.email, input.phone, input.message, input.rating, input.offer);
        moved = a.stage != stage;
        (a.job_id, a.stage) = (input.job_id, stage);
        Ok(())
    })
    .await?;
    ctx.audit(&st.db, "recruitment.applicant_updated", json!({ "applicant_id": id, "stage": a.stage })).await;
    if moved {
        crate::rules::emit(&st, ctx.id, "applicant", id, "stage_changed", &[], &[]).await;
    }
    Ok(Json(a.to_json(true)))
}

/// Deletes an applicant and their CV for good (an erasure request, UAE PDPL Art. 15).
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let done = sqlx::query("DELETE FROM applicants WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "recruitment.applicant_deleted", json!({ "applicant_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The CV, always as a download: it came from outside, so the app never shows it inline.
async fn cv(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let mut conn = st.db.acquire().await?;
    let a = load_applicant(&mut conn, &ctx, id, false).await?;
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT cv_file_enc FROM applicants WHERE id = $1").bind(id).fetch_one(&mut *conn).await?;
    let bytes = crypto::decrypt(&ctx.dek, cv_aad(id).as_bytes(), &enc.ok_or_else(AppError::not_found)?)?.to_vec();
    Ok((
        [
            (header::CONTENT_TYPE, a.data.cv_mime.unwrap_or_else(|| "application/octet-stream".into())),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "attachment".into()),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoteIn {
    text: String,
}

async fn add_note(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(n): Input<NoteIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    e.text("text", &n.text, 1, 4000);
    e.finish()?;
    let a = modify(&st, &ctx, id, |a| {
        a.data.notes.push(Note { at: rfc3339(OffsetDateTime::now_utc()), by: ctx.auth.name.clone(), text: n.text });
        Ok(())
    })
    .await?;
    ctx.audit(&st.db, "recruitment.note_added", json!({ "applicant_id": id })).await;
    Ok(Json(a.to_json(true)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InterviewIn {
    at: String,
    minutes: u16,
    location: Option<String>,
    interviewers: Vec<Uuid>,
    /// Email the invitation to the applicant and the interviewers.
    notify: bool,
}

/// Emails of members of the company among `users`.
async fn member_emails(st: &AppState, ctx: &CompanyCtx, users: &[Uuid]) -> AppResult<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT u.id, u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 AND u.id = ANY($2)",
    )
    .bind(ctx.id)
    .bind(users)
    .fetch_all(&st.db)
    .await?)
}

fn job_title(jobs: &[Job], id: Option<Uuid>) -> String {
    jobs.iter().find(|j| Some(j.id) == id).map(|j| j.data.title.clone()).unwrap_or_default()
}

async fn schedule(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(i): Input<InterviewIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if i.notify {
        crate::integrations::require_full_scope(&ctx.auth)?; // emails go out
    }
    let fmt = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]");
    let mut e = Errors::default();
    if time::PrimitiveDateTime::parse(&i.at, fmt).is_err() {
        e.add("at", if i.at.is_empty() { "required" } else { "invalid_date" });
    }
    if !(5..=480).contains(&i.minutes) {
        e.add("minutes", "out_of_range");
    }
    e.opt_text("location", &i.location, 300);
    let members = member_emails(&st, &ctx, &i.interviewers).await?;
    if i.interviewers.len() > 10
        || members.len() != i.interviewers.iter().collect::<std::collections::HashSet<_>>().len()
    {
        e.add("interviewers", "invalid");
    }
    e.finish()?;
    let interview = Interview {
        at: i.at,
        minutes: i.minutes,
        location: i.location,
        interviewers: i.interviewers,
        by: ctx.auth.name.clone(),
    };
    let a = modify(&st, &ctx, id, |a| {
        active(a)?;
        a.data.interviews.push(interview.clone());
        Ok(())
    })
    .await?;
    ctx.audit(&st.db, "recruitment.interview_scheduled", json!({ "applicant_id": id, "notify": i.notify })).await;
    let mut out = a.to_json(true);
    if i.notify {
        let company = ctx.profile(&st.db).await?.display_name().to_string();
        let job = job_title(&load_jobs(&st, &ctx).await?, a.job_id);
        let mailer = crate::smtp::mailer(&st, &ctx).await?;
        let (subject, to_applicant, to_team) = interview_mail(&company, &job, &a.data.name, &interview);
        let mut sent = 0;
        if let Some(email) = a.data.email.clone() {
            sent += usize::from(mail::send_later_with(mailer.clone(), vec![email], subject.clone(), to_applicant));
        }
        let team: Vec<String> = members.into_iter().map(|m| m.1).collect();
        let n = team.len();
        if n > 0 && mail::send_later_with(mailer, team, subject, to_team) {
            sent += n;
        }
        out["emailed"] = json!(sent);
    }
    Ok(Json(out))
}

/// The invitation: (subject, to the applicant, to the interviewers), English and Arabic.
fn interview_mail(company: &str, job: &str, name: &str, i: &Interview) -> (String, String, String) {
    let when = format!("{} (UAE time), {} min", i.at.replace('T', " "), i.minutes);
    let place = i.location.clone().unwrap_or_else(|| "—".into());
    let role = if job.is_empty() { String::new() } else { format!(" — {job}") };
    let subject = format!("Interview{role} · {company} / مقابلة");
    let applicant = format!(
        "Dear {name},\n\nThank you for applying to {company}. We would like to invite you to an interview{role}.\n\n\
         When: {when}\nWhere: {place}\n\nPlease reply to this email to confirm or to ask for another time.\n\n\
         عزيزي/عزيزتي {name}،\n\nشكرًا لتقدّمك إلى {company}. يسعدنا دعوتك إلى مقابلة{role}.\n\n\
         الموعد: {when}\nالمكان: {place}\n\nيرجى الرد على هذه الرسالة للتأكيد أو لطلب موعد آخر.{}",
        mail::FOOTER
    );
    let team = format!(
        "Interview with {name}{role}.\n\nWhen: {when}\nWhere: {place}\n\nThe applicant's details are in Fiscenvo → Recruitment.\n\n\
         مقابلة مع {name}{role}.\n\nالموعد: {when}\nالمكان: {place}\n\nتفاصيل المتقدّم في Fiscenvo ← التوظيف.{}",
        mail::FOOTER
    );
    (subject, applicant, team)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RejectIn {
    /// Email the applicant that the application was not successful.
    notify: bool,
    message: Option<String>,
}

async fn reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(r): Input<RejectIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if r.notify {
        crate::integrations::require_full_scope(&ctx.auth)?;
    }
    let mut e = Errors::default();
    e.opt_text("message", &r.message, 2000);
    e.finish()?;
    let a = modify(&st, &ctx, id, |a| {
        active(a)?;
        a.status = "rejected".into();
        a.decided_at = Some(OffsetDateTime::now_utc());
        Ok(())
    })
    .await?;
    ctx.audit(&st.db, "recruitment.applicant_rejected", json!({ "applicant_id": id, "notify": r.notify })).await;
    let mut out = a.to_json(true);
    if let (true, Some(email)) = (r.notify, a.data.email.clone()) {
        let company = ctx.profile(&st.db).await?.display_name().to_string();
        let job = job_title(&load_jobs(&st, &ctx).await?, a.job_id);
        let (subject, body) = rejection_mail(&company, &job, &a.data.name, r.message.as_deref());
        out["emailed"] =
            json!(mail::send_later_with(crate::smtp::mailer(&st, &ctx).await?, vec![email], subject, body));
    }
    Ok(Json(out))
}

fn rejection_mail(company: &str, job: &str, name: &str, message: Option<&str>) -> (String, String) {
    let role = if job.is_empty() { String::new() } else { format!(" ({job})") };
    let extra = message.map(|m| format!("\n\n{m}")).unwrap_or_default();
    (
        format!("Your application to {company} / طلبك لدى {company}"),
        format!(
            "Dear {name},\n\nThank you for your interest in {company} and for the time you gave to your application{role}. \
             After careful consideration we will not take it further.{extra}\n\nWe wish you every success.\n\n\
             عزيزي/عزيزتي {name}،\n\nشكرًا لاهتمامك بـ{company} وللوقت الذي خصصته لطلبك{role}. بعد دراسة متأنية، \
             لن نمضي قدمًا في طلبك.\n\nنتمنى لك كل التوفيق.{}",
            mail::FOOTER
        ),
    )
}

/// Hires an applicant: a new employee profile (People) from the form, which the app prefills from the
/// application and the offer; anything left empty is filled from them here too. The pay is added in Payroll.
async fn hire(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut p): Input<ProfileIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let jobs = load_jobs(&st, &ctx).await?;
    let mut conn = st.db.acquire().await?;
    let a = load_applicant(&mut conn, &ctx, id, false).await?;
    drop(conn);
    active(&a)?;
    prefill(&mut p, &a.data, jobs.iter().find(|j| Some(j.id) == a.job_id).map(|j| &j.data));
    people::check_profile(&st, &ctx, None, &p).await?;
    people::checked_fields(&st, &ctx, None, &mut p).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut a = load_applicant(&mut tx, &ctx, id, true).await?;
    active(&a)?;
    let person = people::store_profile(&mut tx, &ctx, None, &p).await?;
    a.status = "hired".into();
    a.decided_at = Some(OffsetDateTime::now_utc());
    a.data.employee_id = Some(person.id);
    save(&mut tx, &ctx, &a).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recruitment.applicant_hired", json!({ "applicant_id": id, "employee_id": person.id })).await;
    people::emit(&st, &ctx, person.id, "created", &[]).await;
    Ok((StatusCode::CREATED, Json(json!({ "applicant": a.to_json(true), "employee": person.to_json() })))
        .into_response())
}

/// Fills what the hiring form left empty from the application, the offer and the position.
fn prefill(p: &mut ProfileIn, a: &ApplicantData, job: Option<&JobData>) {
    if p.name.is_empty() {
        p.name = a.name.clone();
    }
    let me = &mut p.hr.personal;
    me.email = me.email.take().or_else(|| a.email.clone());
    me.phone = me.phone.take().or_else(|| a.phone.clone());
    if p.joining_date.is_empty() {
        p.joining_date = a.offer.as_ref().and_then(|o| o.start_date.clone()).unwrap_or_default();
    }
    if let Some(j) = job {
        p.designation = p.designation.take().or_else(|| Some(j.title.clone()));
        p.department = p.department.take().or_else(|| j.department.clone());
        p.hr.contract_type = p.hr.contract_type.take().or_else(|| j.contract_type.clone());
    }
}

// ---------------------------------------------------------------------------
// Retention (hourly housekeeping, no company key) and the assistant
// ---------------------------------------------------------------------------

/// Deletes rejected applicants, with their CVs, once the company's retention period has passed (UAE PDPL,
/// Federal Decree-Law No. 45 of 2021, Art. 5(7): not kept once the purpose is exhausted). Audited per company.
pub async fn purge(db: &sqlx::PgPool) -> AppResult<u64> {
    let gone: Vec<(Uuid, i64)> = sqlx::query_as(
        "WITH gone AS (DELETE FROM applicants a WHERE a.status = 'rejected' AND a.decided_at < now() - make_interval(days => \
           COALESCE((SELECT s.retention_days FROM people_settings s WHERE s.company_id = a.company_id), $1)) \
         RETURNING company_id) SELECT company_id, count(*) FROM gone GROUP BY company_id",
    )
    .bind(180)
    .fetch_all(db)
    .await?;
    let mut total = 0;
    for (company, n) in gone {
        crate::audit(db, Some(company), None, "recruitment.applicants_purged", json!({ "count": n }), "").await;
        total += n as u64;
    }
    Ok(total)
}

/// Positions and applicants for the assistant (`list_applicants`).
pub async fn summary(st: &AppState, ctx: &CompanyCtx, status: Option<&str>) -> AppResult<Value> {
    let jobs = load_jobs(st, ctx).await?;
    let stages: HashMap<String, String> =
        people::load_settings(st, ctx).await?.stages.into_iter().map(|s| (s.id, s.name)).collect();
    let applicants: Vec<Value> = load_applicants(st, ctx)
        .await?
        .iter()
        .filter(|a| status.is_none_or(|s| a.status == s))
        .take(100)
        .map(|a| {
            let mut o = a.to_json(false);
            o["job"] = json!(job_title(&jobs, a.job_id));
            o["stage_name"] = json!(stages.get(&a.stage));
            o
        })
        .collect();
    Ok(json!({ "jobs": jobs.iter().map(Job::to_json).collect::<Vec<_>>(), "applicants": applicants }))
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "job_positions.data",
        aad: "job_positions",
        select: "SELECT id, data FROM job_positions WHERE company_id = $1",
        update: "UPDATE job_positions SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "applicants.data",
        aad: "applicants",
        select: "SELECT id, data FROM applicants WHERE company_id = $1 AND data IS NOT NULL",
        update: "UPDATE applicants SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "applicants.cv_file_enc",
        aad: "applicants-cv",
        select: "SELECT id, cv_file_enc AS data FROM applicants WHERE company_id = $1 AND cv_file_enc IS NOT NULL",
        update: "UPDATE applicants SET cv_file_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "careers.secret_enc",
        aad: "careers",
        select: "SELECT company_id AS id, secret_enc AS data FROM careers WHERE company_id = $1",
        update: "UPDATE careers SET secret_enc = $2 WHERE company_id = $1",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn data_url(bytes: &[u8]) -> String {
        format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    #[test]
    fn cvs_are_checked_by_content_and_size() {
        assert!(parse_cv(&data_url(b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj")).is_ok());
        let err = |b: &[u8]| match parse_cv(&data_url(b)) {
            Err(AppError::Validation(f)) => f[0].1,
            other => panic!("{:?}", other.map(|x| x.1)),
        };
        assert_eq!(err(b"MZ\x90\x00 an executable named cv.pdf"), "invalid_file");
        assert_eq!(err(b"%PDF-1.7\n<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >>"), "active_content");
        assert_eq!(err(b"%PDF-1.7\n<< /S /Launch /F (cmd.exe) >>"), "active_content");
        assert_eq!(err(b"%PDF-1.7\n<< /Names << /EmbeddedFiles 3 0 R >> >>"), "active_content");
        assert!(parse_cv(&data_url(b"%PDF-1.7\n/JSONData is not a script name")).is_ok(), "a name token, not a prefix");
        for tail in [b"[/JS]".as_slice(), b"<</S/JavaScript%c\n>>", b"/JS)", b"/XFA}", b"/Launch\x00", b"/JS"] {
            assert!(pdf_active(&[b"%PDF-1.7\n".as_slice(), tail].concat()), "{}", String::from_utf8_lossy(tail));
        }
        let mut big = b"%PDF-1.7\n".to_vec();
        big.resize(CV_MAX + 1, b' ');
        assert_eq!(err(&big), "too_large");
    }

    #[test]
    fn hiring_prefills_from_the_application() {
        let a = ApplicantData {
            name: "Mariam Khan".into(),
            email: Some("mariam@example.ae".into()),
            offer: Some(Offer { start_date: Some("2027-01-03".into()), ..Default::default() }),
            ..Default::default()
        };
        let job = JobData { title: "Accountant".into(), department: Some("Finance".into()), ..Default::default() };
        let mut p = ProfileIn { nationality: "IN".into(), ..Default::default() };
        prefill(&mut p, &a, Some(&job));
        assert_eq!((p.name.as_str(), p.joining_date.as_str()), ("Mariam Khan", "2027-01-03"));
        assert_eq!((p.designation.as_deref(), p.department.as_deref()), (Some("Accountant"), Some("Finance")));
        assert_eq!(p.hr.personal.email.as_deref(), Some("mariam@example.ae"));
    }

    #[test]
    fn emails_name_the_role_and_time() {
        let i = Interview {
            at: "2027-01-05T10:30".into(),
            minutes: 45,
            location: Some("Office 12, DIFC".into()),
            ..Default::default()
        };
        let (subject, applicant, team) = interview_mail("Falcon LLC", "Accountant", "Mariam", &i);
        assert!(subject.contains("Accountant") && applicant.contains("2027-01-05 10:30 (UAE time), 45 min"));
        assert!(applicant.contains("Office 12, DIFC") && team.contains("Interview with Mariam"));
        let (_, body) = rejection_mail("Falcon LLC", "", "Mariam", Some("We keep your CV for six months."));
        assert!(body.contains("will not take it further") && body.contains("six months"));
    }
}
