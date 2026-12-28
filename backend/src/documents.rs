//! Document inbox: photos of receipts, supplier invoices and PDFs are uploaded, optionally read by
//! the AI assistant, reviewed, and converted into expenses (the file becomes the expense attachment).

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::crypto;
use crate::error::{AppError, AppResult};
use crate::expenses;
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

/// Encrypted part of a document row.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DocData {
    pub filename: String,
    pub uploaded_by: String,
    pub parsed: Option<Value>,
    pub error: Option<String>,
    pub expense_id: Option<Uuid>,
    /// Sent here from Files ("create an expense from this"): the expense is linked back to that file.
    pub file_id: Option<Uuid>,
    /// The version of that file it is a copy of: one document per version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_version: Option<Uuid>,
    /// Photographed page by page: how many pages the PDF holds (`pdf::scan`).
    pub pages: Option<i32>,
    /// Purchases made from it before and deleted: one of them restored has it again (`give_back`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Uuid>,
}

struct Doc {
    id: Uuid,
    status: String,
    mime: String,
    size: i32,
    data: DocData,
    created_at: OffsetDateTime,
    /// The sealed data as read, of a document whose purchase was deleted: it is used again over that version only.
    freed: Option<Vec<u8>>,
}

fn out(d: &Doc) -> Value {
    json!({
        "id": d.id, "status": d.status, "filename": d.data.filename, "mime": d.mime, "size": d.size,
        "uploaded_by": d.data.uploaded_by, "created_at": rfc3339(d.created_at),
        "parsed": d.data.parsed, "error": d.data.error, "expense_id": d.data.expense_id, "file_id": d.data.file_id,
        "pages": d.data.pages,
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/documents", get(list).post(upload))
        .route("/api/companies/{cid}/documents/{id}", get(read).delete(remove))
        .route("/api/companies/{cid}/documents/{id}/file", get(file))
        .route("/api/companies/{cid}/documents/{id}/parse", post(parse))
        .route("/api/companies/{cid}/documents/{id}/parsed", axum::routing::put(store_parsed))
        .route("/api/companies/{cid}/documents/{id}/convert", post(convert))
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Doc> {
    let id: Uuid = r.get("id");
    Ok(Doc {
        id,
        status: r.get("status"),
        mime: r.get("mime"),
        size: r.get("size"),
        data: open_doc(&ctx.dek, "documents", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        freed: None,
    })
}

/// A document whose purchase was deleted can be used again, until that purchase is restored: it is shown as it was
/// before it was converted.
async fn free(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, docs: &mut [(Doc, Vec<u8>)]) -> AppResult<()> {
    let ids: Vec<Uuid> = docs.iter().filter_map(|(d, _)| d.data.expense_id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let live: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM expenses WHERE company_id = $1 AND id = ANY($2) AND deleted_at IS NULL")
            .bind(ctx.id)
            .bind(&ids)
            .fetch_all(db)
            .await?;
    for (d, sealed) in docs {
        if d.status == "converted" && d.data.expense_id.is_some_and(|e| !live.contains(&e)) {
            d.status = if d.data.parsed.is_some() { "parsed" } else { "new" }.into();
            d.data.earlier.extend(d.data.expense_id.take());
            d.freed = Some(std::mem::take(sealed));
        }
    }
    Ok(())
}

/// A restored purchase has the document it was made from again; `409` when another living one has it by now
/// (`expenses::ensure_gone`). Saved anew, so a conversion of the document as it was read before is refused.
pub(crate) async fn give_back(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, expense: Uuid) -> AppResult<()> {
    let docs: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id, data FROM documents WHERE company_id = $1").bind(ctx.id).fetch_all(&mut *tx).await?;
    for (id, data) in docs {
        let d: DocData = open_doc(&ctx.dek, "documents", id, &data)?;
        if d.expense_id != Some(expense) && !d.earlier.contains(&expense) {
            continue;
        }
        // Read again under its lock: a conversion under way holds it.
        let locked: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM documents WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(data) = locked else { continue };
        let mut d: DocData = open_doc(&ctx.dek, "documents", id, &data)?;
        let other = d.expense_id.replace(expense).filter(|o| *o != expense);
        expenses::ensure_gone(tx, ctx, other).await?;
        d.earlier.retain(|e| *e != expense);
        d.earlier.extend(other);
        sqlx::query("UPDATE documents SET status = 'converted', data = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(seal_doc(&ctx.dek, "documents", id, &d))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Doc> {
    let r = sqlx::query(
        "SELECT id, status, mime, size, data, created_at FROM documents WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut doc = [(decode(ctx, &r)?, r.get("data"))];
    free(&st.db, ctx, &mut doc).await?;
    let [(doc, _)] = doc;
    Ok(doc)
}

pub(crate) async fn load_file(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Vec<u8>> {
    let enc: Vec<u8> =
        sqlx::query_scalar("SELECT file_enc FROM documents WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    Ok(crypto::decrypt(&ctx.dek, format!("documents-file:{id}").as_bytes(), &enc)?.to_vec())
}

async fn save(st: &AppState, ctx: &CompanyCtx, d: &Doc) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, d).await?;
    tx.commit().await?;
    Ok(())
}

/// Saves unless the document was converted meanwhile: the conversion wins and the late writer gets a
/// 409, so a slow AI read cannot reopen a converted document and a second conversion books nothing.
async fn save_in(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, d: &Doc) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE documents SET status = $3, data = $4, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND (status <> 'converted' OR data = $5)",
    )
    .bind(d.id)
    .bind(ctx.id)
    .bind(&d.status)
    .bind(seal_doc(&ctx.dek, "documents", d.id, &d.data))
    .bind(&d.freed)
    .execute(db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("conflict", "Already saved as an expense"));
    }
    Ok(())
}

pub(crate) async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let rows = sqlx::query(
        "SELECT id, status, mime, size, data, created_at FROM documents WHERE company_id = $1 AND deleted_at IS NULL \
         ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut docs: Vec<(Doc, Vec<u8>)> =
        rows.iter().map(|r| Ok((decode(&ctx, r)?, r.get("data")))).collect::<AppResult<_>>()?;
    free(&st.db, &ctx, &mut docs).await?;
    Ok(Json(docs.iter().map(|(d, _)| out(d)).collect()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UploadIn {
    filename: String,
    file: Option<String>,
    /// Instead of `file`: photos of the pages of one paper document, in their order (`pdf::scan`).
    pages: Vec<String>,
}

/// The most pages one scan takes; the request body limit (`auth::BODY_LIMIT`) bounds their size together.
const MAX_PAGES: usize = 30;

async fn upload(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<UploadIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("doc-upload:{}", ctx.auth.user_id), 300, 3600).await?;
    // Keep only the base name: clients may send a path.
    let mut filename = crate::files::base_name(&req.filename);
    let mut e = Errors::default();
    e.text("filename", &filename, 1, 200);
    if req.pages.len() > MAX_PAGES {
        e.add("pages", "too_long");
    }
    if !req.pages.is_empty() && req.file.is_some() {
        e.add("file", "invalid"); // one or the other
    }
    e.finish()?;
    let (bytes, mime, pages) = if req.pages.is_empty() {
        let (bytes, mime) =
            expenses::parse_file(req.file.as_deref().ok_or_else(|| AppError::field("file", "required"))?)?;
        (bytes, mime, None)
    } else {
        let mut photos = Vec::with_capacity(req.pages.len());
        for (i, page) in req.pages.iter().enumerate() {
            let field = || format!("pages.{i}");
            // Each page within the size of one file, under its own name.
            let (bytes, mime) = expenses::parse_file(page).map_err(|e| match e {
                AppError::Validation(fields) => {
                    AppError::Validation(fields.into_iter().map(|(_, c)| (field(), c)).collect())
                }
                other => other,
            })?;
            if mime == "application/pdf" {
                return Err(AppError::field(field(), "invalid_image"));
            }
            photos.push((bytes, mime));
        }
        // FTA Decision 4/2026 Art. 2: every page, in the order of the original, in one copy.
        let pdf =
            crate::pdf::scan(&filename, &photos).map_err(|i| AppError::field(format!("pages.{i}"), "invalid_image"))?;
        filename = format!("{}.pdf", filename.rsplit_once('.').map_or(filename.as_str(), |(stem, _)| stem));
        (pdf, "application/pdf", Some(photos.len() as i32))
    };
    let data = DocData { filename, uploaded_by: ctx.auth.name.clone(), pages, ..Default::default() };
    let doc = insert(&st, &ctx, data, &bytes, mime).await?;
    Ok((StatusCode::CREATED, Json(out(&doc))).into_response())
}

/// A copy of a file of Files in the inbox, to be read and turned into an expense linked back to it. One document per
/// version of the file, so that two people cannot book one receipt twice: the one there already is the answer, out of the
/// trash when it was put there.
pub(crate) async fn insert_from_file(
    st: &AppState,
    ctx: &CompanyCtx,
    filename: String,
    bytes: &[u8],
    mime: &str,
    (file, version): (Uuid, Uuid),
) -> AppResult<Value> {
    let data = DocData {
        filename,
        uploaded_by: ctx.auth.name.clone(),
        file_id: Some(file),
        file_version: Some(version),
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    // Held until the document is in: a second person asking meanwhile finds it.
    let since: OffsetDateTime =
        sqlx::query_scalar("SELECT created_at FROM file_versions WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(version)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
    // shortcut: opens every document of the inbox, as its list does; keep the version in a column when inboxes grow large.
    let rows = sqlx::query(
        "SELECT id, status, mime, size, data, created_at FROM documents WHERE company_id = $1 \
         ORDER BY deleted_at IS NULL, created_at",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut copies: Vec<(Doc, Vec<u8>)> =
        rows.iter().map(|r| Ok((decode(ctx, r)?, r.get("data")))).collect::<AppResult<_>>()?;
    // One made before the version was kept is of the version that was current then.
    copies.retain(|(d, _)| {
        d.data.file_id == Some(file) && d.data.file_version.map_or(d.created_at >= since, |v| v == version)
    });
    free(&mut *tx, ctx, &mut copies).await?;
    // Of several made before: the one with a living purchase, else the last one not in the trash.
    if let Some((doc, _)) = copies.iter().max_by_key(|(d, _)| d.status == "converted") {
        let back = sqlx::query(
            "UPDATE documents SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND deleted_at IS NOT NULL",
        )
        .bind(doc.id)
        .execute(&mut *tx)
        .await?;
        if back.rows_affected() == 1 {
            ctx.audit_tx(&mut tx, "document.restored", json!({ "id": doc.id })).await?;
        }
        tx.commit().await?;
        return Ok(out(doc));
    }
    let doc = insert_doc(&mut tx, ctx, data, bytes, mime).await?;
    tx.commit().await?;
    uploaded(st, ctx, &doc).await;
    Ok(out(&doc))
}

/// The one way a document enters the inbox: its file and data sealed with the company key. On the caller's
/// transaction (a supplier's upload lands with the claim on it, supplier_portal.rs); returns its id.
pub(crate) async fn insert_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    data: &DocData,
    bytes: &[u8],
    mime: &str,
) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    store(tx, ctx, id, data, bytes, mime).await?;
    Ok(id)
}

async fn store(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    data: &DocData,
    bytes: &[u8],
    mime: &str,
) -> AppResult<()> {
    sqlx::query("INSERT INTO documents (id, company_id, status, mime, size, file_enc, data) VALUES ($1, $2, 'new', $3, $4, $5, $6)")
        .bind(id)
        .bind(ctx.id)
        .bind(mime)
        .bind(bytes.len() as i32)
        .bind(crypto::encrypt(&ctx.dek, format!("documents-file:{id}").as_bytes(), bytes))
        .bind(seal_doc(&ctx.dek, "documents", id, data))
        .execute(tx)
        .await?;
    Ok(())
}

async fn insert(st: &AppState, ctx: &CompanyCtx, data: DocData, bytes: &[u8], mime: &str) -> AppResult<Doc> {
    let mut tx = ctx.begin(&st.db).await?;
    let doc = insert_doc(&mut tx, ctx, data, bytes, mime).await?;
    tx.commit().await?;
    uploaded(st, ctx, &doc).await;
    Ok(doc)
}

async fn insert_doc(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    data: DocData,
    bytes: &[u8],
    mime: &str,
) -> AppResult<Doc> {
    let id = Uuid::now_v7();
    let doc = Doc {
        id,
        status: "new".into(),
        mime: mime.into(),
        size: bytes.len() as i32,
        data,
        created_at: OffsetDateTime::now_utc(),
        freed: None,
    };
    store(tx, ctx, id, &doc.data, bytes, mime).await?;
    Ok(doc)
}

async fn uploaded(st: &AppState, ctx: &CompanyCtx, d: &Doc) {
    let details = json!({ "document_id": d.id, "mime": d.mime, "file_id": d.data.file_id });
    ctx.audit(&st.db, "document.uploaded", details).await;
}

pub(crate) async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(out(&load(&st, &ctx, id).await?)))
}

async fn file(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Response> {
    let doc = load(&st, &ctx, id).await?;
    let bytes = load_file(&st, &ctx, id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, doc.mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

/// Runs the AI reader. AI failures are recorded on the document (status `failed`) instead of being lost.
async fn parse(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut doc = load(&st, &ctx, id).await?;
    if doc.status == "converted" {
        return Err(AppError::conflict("conflict", "Already saved as an expense"));
    }
    let bytes = load_file(&st, &ctx, id).await?;
    match expenses::suggest(&st, &ctx, bytes, &doc.mime).await {
        Ok(mut result) => {
            result["at"] = json!(rfc3339(OffsetDateTime::now_utc()));
            doc.data.parsed = Some(result);
            doc.data.error = None;
            doc.status = "parsed".into();
        }
        Err(AppError::Api { code: "ai_error" | "ai_key_rejected" | "ai_no_credit", message, .. }) => {
            doc.data.error = Some(message);
            doc.status = "failed".into();
        }
        Err(AppError::Validation(fields)) if fields.iter().any(|(_, c)| *c == "unsupported_for_provider") => {
            doc.data.error = Some("This AI provider cannot read PDFs; upload a photo or use Claude or Gemini".into());
            doc.status = "failed".into();
        }
        Err(e) => return Err(e),
    }
    save(&st, &ctx, &doc).await?;
    Ok(Json(out(&doc)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ParsedIn {
    raw: Value,
    engine: String,
}

/// Stores a result read on the user's device (OCR / Chrome built-in model). Re-validated here like AI output.
async fn store_parsed(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ParsedIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    if !["ocr", "gemini-nano"].contains(&req.engine.as_str()) {
        return Err(AppError::field("engine", "invalid"));
    }
    let mut doc = load(&st, &ctx, id).await?;
    if doc.status == "converted" {
        return Err(AppError::conflict("conflict", "Already saved as an expense"));
    }
    let mut result = expenses::sanitize(&req.raw);
    result["at"] = json!(rfc3339(OffsetDateTime::now_utc()));
    result["engine"] = json!(req.engine);
    doc.data.parsed = Some(result);
    doc.data.error = None;
    doc.status = "parsed".into();
    save(&st, &ctx, &doc).await?;
    ctx.audit(&st.db, "document.read_on_device", json!({ "document_id": id, "engine": req.engine })).await;
    Ok(Json(out(&doc)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConvertIn {
    expense: expenses::ExpenseIn,
}

async fn convert(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ConvertIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut doc = load(&st, &ctx, id).await?;
    if doc.status == "converted" {
        return Err(AppError::conflict("conflict", "Already saved as an expense"));
    }
    let mut data = req.expense.data;
    data.normalize();
    data.payments = Some(Vec::new());
    expenses::plan_bill(&st, &ctx, &mut data, req.expense.pay_later).await?;
    let date = expenses::validate_entry(&st, &ctx, &mut data).await.map_err(|e| match e {
        AppError::Validation(fields) => {
            AppError::Validation(fields.into_iter().map(|(f, c)| (format!("expense.{f}"), c)).collect())
        }
        other => other,
    })?;
    let bytes = load_file(&st, &ctx, id).await?;
    // One commit for the expense and the converted mark: a retry or a second tab gets a 409 and its
    // expense is rolled back. Duplicates are checked as for an expense entered by hand.
    let file = Some((bytes.as_slice(), doc.mime.as_str()));
    let (expense, mut tx) = expenses::insert_tx(&st, &ctx, data, date, file, req.expense.allow_duplicate).await?;
    // The purchase's first file, with its pages when they were photographed one by one.
    expenses::add_version(&mut tx, &ctx, expense.id, &bytes, &doc.mime, doc.data.pages).await?;
    doc.data.expense_id = Some(expense.id);
    doc.status = "converted".into();
    save_in(&mut tx, &ctx, &doc).await?;
    if let Some(file) = doc.data.file_id {
        let label = format!("{} · {}", expense.data.supplier_name, expense.data.date);
        crate::files::add_link_in(
            &mut tx,
            &ctx,
            file,
            crate::files::RecordLink { kind: "expense".into(), id: expense.id, label },
        )
        .await?;
    }
    ctx.audit_tx(&mut tx, "document.converted", json!({ "document_id": id, "expense_id": expense.id })).await?;
    tx.commit().await?;
    expenses::inserted(&st, &ctx, &expense).await;
    Ok(Json(json!({ "document": out(&doc), "expense": expenses::to_json_for(&st, &ctx, &expense).await? })))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    crate::trash::move_to_trash(&st, &ctx, "document", id).await?;
    Ok(StatusCode::NO_CONTENT)
}
