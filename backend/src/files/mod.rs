//! Files (docs/FILES.md): the company's document store. Nested folders, each optionally limited to an
//! access area and/or to named members (on top of the `files` area of `access.rs`); files with versions,
//! tags, a date and links to records; a view of the files other modules keep (expense receipts, contracts,
//! the document inbox) without copying them; retention per folder; and public links (`links.rs`).
//!
//! Names, tags, links, access rules and retention are sealed with the company key like every record; the
//! plaintext columns hold ids, the folder tree, types, sizes and timestamps. Search runs in memory per
//! request over the decrypted names, tags, descriptions, dates and link labels. File contents are not
//! indexed: there is no PDF text extractor among the dependencies, and parsing untrusted PDFs by hand is
//! neither cheap nor safe.

pub mod links;
pub mod scan;

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Month, OffsetDateTime};
use uuid::Uuid;

use crate::access::Area;
use crate::agent::ChatAction;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::filings::CtCalendar;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, crypto, rfc3339};

/// One upload. shortcut: a file is one request body (base64 under the 8 MiB limit), like receipts and
/// contracts; raise it with chunked uploads if companies need larger files.
pub const FILE_MAX: usize = 5 * 1024 * 1024;
const MAX_TAGS: usize = 20;
const MAX_LINKS: usize = 20;
/// Folder nesting stops here (and a crafted backup cannot make the tree walk forever).
const MAX_DEPTH: usize = 12;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "file_folders.data",
        aad: "file_folders",
        select: "SELECT id, data FROM file_folders WHERE company_id = $1",
        update: "UPDATE file_folders SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "files.data",
        aad: "files",
        select: "SELECT id, data FROM files WHERE company_id = $1",
        update: "UPDATE files SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "file_versions.data",
        aad: "file_versions",
        select: "SELECT id, data FROM file_versions WHERE company_id = $1",
        update: "UPDATE file_versions SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "file_versions.file_enc",
        aad: "file_versions-file",
        select: "SELECT id, file_enc AS data FROM file_versions WHERE company_id = $1",
        update: "UPDATE file_versions SET file_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "file_links.key_enc",
        aad: "file_links-key",
        select: "SELECT id, key_enc AS data FROM file_links WHERE company_id = $1",
        update: "UPDATE file_links SET key_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "file_links.data",
        aad: "file_links",
        select: "SELECT id, data FROM file_links WHERE company_id = $1",
        update: "UPDATE file_links SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct FolderData {
    pub name: String,
    /// Only members who reach this area see the folder (view to read, full to change its files).
    pub area: Option<Area>,
    /// Only these members see it (owners and admins always do: they manage the folders).
    pub members: Vec<Uuid>,
    /// Full calendar years of retention after the latest version.
    pub retention_years: Option<u32>,
    /// Set only by the archive writer. A name, even a matching path, grants no archive identity.
    pub(crate) managed_archive: bool,
}

#[derive(Clone, Debug)]
pub struct Folder {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub data: FolderData,
    pub deleted: bool,
    pub updated_at: OffsetDateTime,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct FileData {
    pub name: String,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// The document's own date (search). Retention follows the latest version.
    pub date: Option<String>,
    pub links: Vec<RecordLink>,
    pub archived: bool,
    pub uploaded_by: String,
    /// Custom fields of files (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

/// A record the file belongs to. The label is taken when linking, so search finds the file by it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RecordLink {
    pub kind: String,
    pub id: Uuid,
    pub label: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct VersionData {
    pub filename: String,
    pub uploaded_by: String,
    /// A signed copy: the evidence of the acceptance (`links.rs`).
    pub signature: Option<Value>,
}

struct Stored {
    id: Uuid,
    folder_id: Option<Uuid>,
    data: FileData,
    created_at: OffsetDateTime,
    evidence_date: Date,
    updated_at: OffsetDateTime,
    expires_on: Option<Date>,
    version_id: Uuid,
    mime: String,
    size: i32,
    versions: i64,
}

const FILES_SQL: &str = "SELECT f.id, f.folder_id, f.data, f.created_at, f.updated_at, f.expires_on, v.id AS version_id, v.mime, v.size, \
     GREATEST(f.created_at, v.created_at, f.signed_at) AS evidence_at, \
     (SELECT count(*) FROM file_versions c WHERE c.file_id = f.id) AS versions FROM files f \
     JOIN LATERAL (SELECT id, mime, size, created_at FROM file_versions WHERE file_id = f.id ORDER BY created_at DESC, id DESC LIMIT 1) v ON true \
     WHERE f.company_id = $1 AND f.deleted_at IS NULL";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Stored> {
    let id: Uuid = r.get("id");
    Ok(Stored {
        id,
        folder_id: r.get("folder_id"),
        data: open_doc(&ctx.dek, "files", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        evidence_date: r.get::<OffsetDateTime, _>("evidence_at").to_offset(time::macros::offset!(+4)).date(),
        updated_at: r.get("updated_at"),
        expires_on: r.get("expires_on"),
        version_id: r.get("version_id"),
        mime: r.get("mime"),
        size: r.get("size"),
        versions: r.get("versions"),
    })
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    all_from(&st.db, ctx).await
}

async fn all_from(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Vec<Stored>> {
    let rows = sqlx::query(FILES_SQL).bind(ctx.id).fetch_all(db).await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// A live file this member may see (`write`: change), else 404.
async fn load(st: &AppState, ctx: &CompanyCtx, tree: &Tree, id: Uuid, write: bool) -> AppResult<Stored> {
    load_from(&st.db, ctx, tree, id, write).await
}

async fn load_from(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    tree: &Tree,
    id: Uuid,
    write: bool,
) -> AppResult<Stored> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!("{FILES_SQL} AND f.id = $2")))
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let f = decode(ctx, &r)?;
    if !tree.reaches(ctx, f.folder_id, false) || !shown(ctx, &f.data.links) {
        return Err(AppError::not_found());
    }
    if write && !tree.reaches(ctx, f.folder_id, true) {
        return Err(crate::access::restricted());
    }
    Ok(f)
}

// ---------------------------------------------------------------------------
// Folder tree, access and retention
// ---------------------------------------------------------------------------

/// The company's folders, and its Corporate Tax calendar for what the tax archive keeps. Live folders only, unless
/// loaded for the trash.
pub struct Tree(HashMap<Uuid, Folder>, CtCalendar);

/// Whether this member reaches an area: their role's own level (an accountant never sees payroll) and their
/// restrictions (`CompanyCtx::reaches` checks the restrictions only).
pub fn sees(ctx: &CompanyCtx, area: Area, write: bool) -> bool {
    let need = if write { crate::access::Level::Full } else { crate::access::Level::View };
    crate::access::role_level(ctx.role, area) >= need && ctx.reaches(area, write)
}

fn allowed(ctx: &CompanyCtx, d: &FolderData, write: bool) -> bool {
    (!d.managed_archive || ctx.role >= Role::Admin)
        && d.area.is_none_or(|a| sees(ctx, a, write))
        && (d.members.is_empty() || ctx.role >= Role::Admin || d.members.contains(&ctx.auth.user_id))
}

/// Folder changes, admissions and trash operations share the archive lock. Read the
/// hierarchy **after** acquiring it, on the connection that will commit the change.
pub(crate) async fn lock_hierarchy(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("tax-archive:{}", ctx.id))
        .execute(tx)
        .await?;
    Ok(())
}

impl Tree {
    pub async fn load(st: &AppState, ctx: &CompanyCtx, with_deleted: bool) -> AppResult<Tree> {
        Self::read(&st.db, ctx, with_deleted).await
    }

    async fn locked(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, with_deleted: bool) -> AppResult<Tree> {
        lock_hierarchy(tx, ctx).await?;
        Self::read(tx, ctx, with_deleted).await
    }

    async fn read(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, with_deleted: bool) -> AppResult<Tree> {
        let rows = sqlx::query(
            "SELECT f.id, f.parent_id, f.data, f.updated_at, f.deleted_at IS NOT NULL AS deleted, c.ct_year_end_month, \
                    c.ct_first_period_start, c.ct_first_period_end, c.ct_transitions \
             FROM file_folders f JOIN companies c ON c.id = f.company_id \
             WHERE f.company_id = $1 AND ($2 OR f.deleted_at IS NULL)",
        )
        .bind(ctx.id)
        .bind(with_deleted)
        .fetch_all(db)
        .await?;
        let mut map = HashMap::new();
        let calendar = rows.first().map_or(Ok((12, None, Vec::new())), crate::filings::ct_calendar)?;
        for r in rows {
            let id: Uuid = r.get("id");
            let data = open_doc(&ctx.dek, "file_folders", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            let (parent_id, deleted, updated_at) = (r.get("parent_id"), r.get("deleted"), r.get("updated_at"));
            map.insert(id, Folder { id, parent_id, data, deleted, updated_at });
        }
        Ok(Tree(map, calendar))
    }

    /// The folder and its ancestors, nearest first; `None` when a folder of the chain is missing (deleted) or
    /// the chain is too deep. The root (`None`) has an empty chain.
    fn chain(&self, id: Option<Uuid>) -> Option<Vec<&Folder>> {
        let mut out = Vec::new();
        let mut cur = id;
        while let Some(i) = cur {
            if out.len() >= MAX_DEPTH {
                return None;
            }
            let f = self.0.get(&i)?;
            out.push(f);
            cur = f.parent_id;
        }
        Some(out)
    }

    /// Whether this member sees the folder (`write`: may change what is in it): every folder of its chain
    /// lets them in. The root is the files area itself.
    pub fn reaches(&self, ctx: &CompanyCtx, id: Option<Uuid>, write: bool) -> bool {
        self.chain(id).is_some_and(|c| c.iter().all(|f| allowed(ctx, &f.data, write)))
    }

    /// Live: the folder and its ancestors are not in the trash.
    fn live(&self, id: Option<Uuid>) -> bool {
        self.chain(id).is_some_and(|c| c.iter().all(|f| !f.deleted))
    }

    /// The longest retention of the folder and its ancestors.
    pub fn retention(&self, id: Option<Uuid>) -> Option<u32> {
        self.chain(id)
            .unwrap_or_default()
            .iter()
            .filter_map(|f| {
                f.data.retention_years.max(f.data.managed_archive.then_some(crate::return_file::ARCHIVE_YEARS))
            })
            .max()
    }

    fn path(&self, id: Option<Uuid>) -> String {
        let mut names: Vec<&str> = self.chain(id).unwrap_or_default().iter().map(|f| f.data.name.as_str()).collect();
        names.reverse();
        names.join(" / ")
    }

    fn get(&self, id: Uuid) -> Option<&Folder> {
        self.0.get(&id)
    }
}

/// The last protected day, counting full years after the latest version's UAE year.
/// UAE record keeping (docs/FILES.md "Retention"): 5 years for accounting and VAT
/// records, 7 for Corporate Tax, 15 for VAT records of real estate, counted from the end of the tax period.
pub fn keep_until(latest: Date, years: u32) -> Date {
    let year = latest.year().saturating_add(years.min(100) as i32);
    Date::from_calendar_date(year, Month::December, 31).unwrap_or(Date::MAX)
}

/// Holds `folder` until the commit if it is live (the top level always is), so it cannot go to the trash meanwhile:
/// `trash::move_to_trash` locks it before checking that it is empty, and sees what was put in it. A file or folder
/// left live in a trashed folder would be hidden, then purged with it.
pub(crate) async fn hold_folder(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    folder: Option<Uuid>,
) -> AppResult<bool> {
    let Some(id) = folder else { return Ok(true) };
    Ok(sqlx::query("SELECT 1 FROM file_folders WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR SHARE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .is_some())
}

/// The tax archive also keeps what supports a Corporate Tax return as long as the law does, which a Tax Period that is
/// not the calendar year ends later than the folder's full calendar years.
fn file_keep(tree: &Tree, f: &Stored, folder: Option<Uuid>) -> Option<Date> {
    let years = tree.retention(folder).map(|y| keep_until(f.evidence_date, y));
    let archive = tree.chain(folder).is_some_and(|c| c.iter().any(|f| f.data.managed_archive));
    years.max(archive.then(|| crate::filings::ct_records_until(&tree.1, f.evidence_date)))
}

fn retained(until: Date) -> AppError {
    AppError::conflict("retention", format!("This file is kept until {until} (its folder's retention period)"))
}

// ---------------------------------------------------------------------------
// File types
// ---------------------------------------------------------------------------

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

/// What a file is, from its bytes (never the client's word) and, for Office files and text, its name:
/// PDF, PNG, JPEG, WebP, Word, Excel, PowerPoint (OOXML), CSV and plain text. Anything else is refused.
pub fn sniff(bytes: &[u8], filename: &str) -> Option<&'static str> {
    if let Some(m) = crate::expenses::file_type(bytes) {
        return Some(m);
    }
    let ext = filename.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    if bytes.starts_with(b"PK\x03\x04") {
        let (main, mime) = match ext.as_str() {
            "docx" => ("word/document.xml", DOCX),
            "xlsx" => ("xl/workbook.xml", XLSX),
            "pptx" => ("ppt/presentation.xml", PPTX),
            _ => return None,
        };
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
        // Macros are refused: a VBA project, also under another part name the content types point at.
        let types = match zip.by_name("[Content_Types].xml") {
            Ok(f) => {
                // Read as Office reads it: whole (padding would push a type past a cut), with references decoded.
                let mut t = Vec::new();
                std::io::Read::read_to_end(&mut std::io::Read::take(f, (1 << 20) + 1), &mut t).ok()?;
                let text = String::from_utf8(t).ok().filter(|t| t.len() <= 1 << 20)?;
                let doc = crate::validate::xml(&text).ok()?;
                let values: Vec<String> =
                    doc.descendants().flat_map(|n| n.attributes()).map(|a| a.value().to_ascii_lowercase()).collect();
                values.join(" ")
            }
            Err(zip::result::ZipError::FileNotFound) => String::new(),
            Err(_) => return None, // encrypted or broken
        };
        let vba = zip.file_names().filter_map(Result::ok).any(|n| n.to_ascii_lowercase().contains("vbaproject"));
        if vba || types.contains("vbaproject") || types.contains("macroenabled") {
            return None;
        }
        return zip.by_name(main).is_ok().then_some(mime);
    }
    if matches!(ext.as_str(), "txt" | "csv") && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        return Some(if ext == "csv" { "text/csv" } else { "text/plain" });
    }
    None
}

/// Shown in the browser (PDF and images); everything else downloads.
pub fn previewable(mime: &str) -> bool {
    mime == "application/pdf" || mime.starts_with("image/")
}

/// The base name a client sent (it may send a path), at most 200 characters: no control characters and no
/// bidirectional overrides (`x\u{202e}fdp.exe` shows as `xexe.pdf`), no trailing dots or spaces (Windows drops
/// them, so `..` is no name). Every upload's name goes through here.
pub fn base_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let clean: String = base.chars().filter(|c| !c.is_control() && !bidi(*c)).collect();
    clean.trim().trim_end_matches(['.', ' ']).chars().take(200).collect::<String>().trim_end_matches(['.', ' ']).into()
}

/// Bytes and type of an upload checked for size and type.
pub fn check_file(bytes: Vec<u8>, filename: &str) -> AppResult<(Vec<u8>, &'static str)> {
    if bytes.is_empty() {
        return Err(AppError::field("file", "required"));
    }
    if bytes.len() > FILE_MAX {
        return Err(AppError::field("file", "file_too_large"));
    }
    let mime = sniff(&bytes, filename).ok_or_else(|| AppError::field("file", "file_type"))?;
    Ok((bytes, mime))
}

fn parse_upload(data_url: Option<&str>, filename: &str) -> AppResult<(Vec<u8>, &'static str)> {
    let bytes = data_url
        .ok_or_else(|| AppError::field("file", "required"))?
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    check_file(bytes, filename)
}

// ---------------------------------------------------------------------------
// Links to records
// ---------------------------------------------------------------------------

pub const LINK_KINDS: [&str; 19] = [
    "customer",
    "invoice",
    "sales_order",
    "delivery_note",
    "expense",
    "supplier",
    // The evidence of a supplier check (FTA Decision 13/2026 Art. 5(3), `verification.rs`).
    "supplier_check",
    "employee",
    "applicant",
    "project",
    "deal",
    "contract",
    // The evidence behind an entry (B081): a journal's workings, a bank line's advice, an asset's invoice, a purchase
    // order's quote, a pay run's WPS file, a payment batch's approval, a facility's agreement.
    "journal",
    "fixed_asset",
    "bank_transaction",
    "bank_facility",
    "purchase_order",
    "payroll_run",
    "payment_batch",
];

/// The area whose records a link points at, and the other areas those records show (a delivery note's
/// stock location): linking, and seeing the link, need a view of each. Employees are HR's (People), as their
/// documents are.
pub fn link_scope(kind: &str) -> Option<(Area, &'static [Area])> {
    Some(match kind {
        "customer" | "invoice" | "sales_order" => (Area::Sales, &[]),
        "delivery_note" => (Area::Sales, &[Area::Inventory]),
        "expense" | "supplier" | "supplier_check" => (Area::Purchases, &[]),
        "employee" | "applicant" => (Area::People, &[]),
        "project" => (Area::Projects, &[]),
        "deal" | "contract" => (Area::Crm, &[]),
        "journal" | "fixed_asset" => (Area::Accounting, &[]),
        "bank_transaction" | "bank_facility" => (Area::Bank, &[]),
        "purchase_order" => (Area::Purchases, &[]),
        // A pay run shows salaries: payroll's owners and admins (the area's role ceiling).
        "payroll_run" => (Area::Payroll, &[]),
        "payment_batch" => (Area::Purchases, &[Area::Bank]),
        _ => return None,
    })
}

/// This member sees records of this kind (every area involved, with the role's own ceiling).
pub fn sees_link(ctx: &CompanyCtx, kind: &str) -> bool {
    link_scope(kind).is_some_and(|(a, also)| sees(ctx, a, false) && also.iter().all(|x| sees(ctx, *x, false)))
}

/// A file linked to an employee or an applicant is their personal data: only members who reach People see
/// it at all (docs/FILES.md "Links to records"). Links to other records are left out of what a member who
/// cannot see them is shown (`file_json`), the file is not.
fn shown(ctx: &CompanyCtx, links: &[RecordLink]) -> bool {
    sees(ctx, Area::People, false) || !people_linked(links)
}

fn people_linked(links: &[RecordLink]) -> bool {
    links.iter().any(|l| matches!(l.kind.as_str(), "employee" | "applicant"))
}

/// Whether this member may change what is in the folder (and manage its links): a role that keeps books,
/// the files area in full, and every folder of the chain.
pub fn can_write(ctx: &CompanyCtx, tree: &Tree, folder: Option<Uuid>) -> bool {
    ctx.role >= Role::Accountant && sees(ctx, Area::Files, true) && tree.reaches(ctx, folder, true)
}

/// A live file this member sees (its folders and `shown`; `write`: may change): automation rules and custom
/// fields (`custom_fields::visible`).
pub async fn visible(st: &AppState, ctx: &CompanyCtx, id: Uuid, write: bool) -> AppResult<bool> {
    let Some(r) =
        sqlx::query("SELECT folder_id, data FROM files WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
    else {
        return Ok(false);
    };
    if !sees(ctx, Area::Files, false) {
        return Ok(false);
    }
    let d: FileData = open_doc(&ctx.dek, "files", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    let tree = Tree::load(st, ctx, false).await?;
    let folder = r.get("folder_id");
    Ok(tree.reaches(ctx, folder, false) && shown(ctx, &d.links) && (!write || can_write(ctx, &tree, folder)))
}

async fn sealed<T: serde::de::DeserializeOwned>(
    st: &AppState,
    ctx: &CompanyCtx,
    sql: &'static str,
    table: &str,
    id: Uuid,
) -> AppResult<T> {
    let data: Vec<u8> =
        sqlx::query_scalar(sql).bind(id).bind(ctx.id).fetch_optional(&st.db).await?.ok_or_else(AppError::not_found)?;
    open_doc(&ctx.dek, table, id, &data)
}

/// The record's label, checking it exists and this member may see it.
async fn label(st: &AppState, ctx: &CompanyCtx, kind: &str, id: Uuid) -> AppResult<String> {
    link_scope(kind).ok_or_else(AppError::not_found)?;
    if !sees_link(ctx, kind) {
        return Err(crate::access::restricted());
    }
    let numbered = |table: &str| {
        let sql = format!("SELECT number FROM {table} WHERE id = $1 AND company_id = $2");
        async move {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .bind(ctx.id)
                .fetch_optional(&st.db)
                .await?
                .ok_or_else(AppError::not_found)
        }
    };
    Ok(match kind {
        "customer" => crate::customers::load(&st.db, ctx, id).await?.data.name,
        "sales_order" => numbered("sales_orders").await?,
        "delivery_note" => numbered("delivery_notes").await?,
        "supplier" => crate::suppliers::load(st, ctx, id).await?.data.name,
        "supplier_check" => crate::verification::label(st, ctx, id).await?,
        "applicant" => crate::recruit::applicant_name(st, ctx, id).await?,
        "invoice" => {
            let i = crate::invoices::load_any(st, ctx, id, false).await?;
            i.number.unwrap_or_else(|| format!("Draft · {}", i.doc.input.issue_date))
        }
        "expense" => {
            let e = crate::expenses::load_one(st, ctx, id).await?;
            format!("{} · {}", e.data.supplier_name, e.data.date)
        }
        "project" => crate::projects::load_project(st, ctx, id).await?.data.name,
        "employee" => {
            let sql = "SELECT data FROM employees WHERE id = $1 AND company_id = $2";
            sealed::<crate::payroll::EmployeeData>(st, ctx, sql, "employees", id).await?.name
        }
        "deal" => {
            let sql = "SELECT data FROM crm_deals WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL";
            sealed::<crate::crm::DealData>(st, ctx, sql, "crm_deals", id).await?.title
        }
        "journal" => {
            let sql = "SELECT data FROM journals WHERE id = $1 AND company_id = $2";
            let j = sealed::<crate::ledger::JournalData>(st, ctx, sql, "journals", id).await?;
            format!("{} · {}", j.date, j.memo.chars().take(80).collect::<String>())
        }
        "fixed_asset" => crate::ledger::asset_name(st, ctx, id).await?,
        "bank_transaction" => {
            let l = crate::bank::line_facts(st, ctx, id).await?;
            format!("{} · {} {}", l.date, l.amount, l.currency)
        }
        "bank_facility" => crate::facilities::label(st, ctx, id).await?,
        "purchase_order" => numbered("purchase_orders").await?,
        "payment_batch" => numbered("payment_batches").await?,
        "payroll_run" => {
            let month: Option<time::Date> =
                sqlx::query_scalar("SELECT month FROM payroll_runs WHERE id = $1 AND company_id = $2")
                    .bind(id)
                    .bind(ctx.id)
                    .fetch_optional(&st.db)
                    .await?;
            let month = month.ok_or_else(AppError::not_found)?;
            format!("Payroll {}-{:02}", month.year(), month.month() as u8)
        }
        _ => {
            let sql = "SELECT data FROM contracts WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL";
            sealed::<crate::contracts::ContractData>(st, ctx, sql, "contracts", id).await?.title
        }
    })
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct LinkIn {
    pub kind: String,
    pub id: Option<Uuid>,
}

/// The links a member asks for. Links the file already has stay as they are (a member who cannot see an
/// invoice keeps the file's link to it); new ones need the record to exist and a view of its area.
async fn resolve(st: &AppState, ctx: &CompanyCtx, asked: &[LinkIn], had: &[RecordLink]) -> AppResult<Vec<RecordLink>> {
    let mut e = Errors::default();
    if asked.len() > MAX_LINKS {
        e.add("links", "too_long");
    }
    let mut out: Vec<RecordLink> = Vec::new();
    for (i, l) in asked.iter().take(MAX_LINKS).enumerate() {
        let (Some(id), true) = (l.id, LINK_KINDS.contains(&l.kind.as_str())) else {
            e.add(format!("links.{i}"), "invalid");
            continue;
        };
        if out.iter().any(|x| x.kind == l.kind && x.id == id) {
            continue;
        }
        if let Some(old) = had.iter().find(|x| x.kind == l.kind && x.id == id) {
            out.push(old.clone());
            continue;
        }
        match label(st, ctx, &l.kind, id).await {
            Ok(label) => out.push(RecordLink { kind: l.kind.clone(), id, label }),
            Err(AppError::Api { code: "not_found", .. }) => e.add(format!("links.{i}"), "not_found"),
            Err(err) => return Err(err),
        }
    }
    e.finish()?;
    Ok(out)
}

/// One record a member names (a bank facility's order, project or contract): checked as a file's new link is.
pub(crate) async fn resolve_one(st: &AppState, ctx: &CompanyCtx, l: &LinkIn) -> AppResult<Option<RecordLink>> {
    let Some(id) = l.id else { return Ok(None) };
    match label(st, ctx, &l.kind, id).await {
        Ok(label) => Ok(Some(RecordLink { kind: l.kind.clone(), id, label })),
        Err(AppError::Api { code: "not_found", .. }) => Err(AppError::field("link", "not_found")),
        Err(e) => Err(e),
    }
}

/// The names of the live files this member sees linked to records of `kind`, by record: the evidence a register lists.
pub(crate) async fn linked_names(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<HashMap<Uuid, Vec<String>>> {
    let mut out: HashMap<Uuid, Vec<String>> = HashMap::new();
    if !sees(ctx, Area::Files, false) || !sees_link(ctx, kind) {
        return Ok(out);
    }
    let tree = Tree::load(st, ctx, false).await?;
    for f in load_all(st, ctx).await? {
        if !tree.reaches(ctx, f.folder_id, false) || !shown(ctx, &f.data.links) {
            continue;
        }
        for l in f.data.links.iter().filter(|l| l.kind == kind) {
            out.entry(l.id).or_default().push(f.data.name.clone());
        }
    }
    Ok(out)
}

/// Adds a link to a file inside a transaction (an expense made from the file, `documents::convert`). A file
/// deleted meanwhile is left alone. The limit counts the links it has now, under its lock.
pub async fn add_link_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, file: Uuid, link: RecordLink) -> AppResult<()> {
    let Some(data): Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM files WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(file)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    let mut d: FileData = open_doc(&ctx.dek, "files", file, &data)?;
    if !d.links.iter().any(|l| l.kind == link.kind && l.id == link.id) {
        if d.links.len() >= MAX_LINKS {
            return Err(AppError::field("links", "too_long"));
        }
        d.links.push(link);
        sqlx::query("UPDATE files SET data = $2, updated_at = now() WHERE id = $1")
            .bind(file)
            .bind(seal_doc(&ctx.dek, "files", file, &d))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct FileIn {
    pub name: String,
    pub folder_id: Option<Uuid>,
    pub tags: Vec<String>,
    pub date: Option<String>,
    pub description: Option<String>,
    pub archived: bool,
    pub links: Vec<LinkIn>,
    pub custom_fields: crate::custom_fields::Values,
    /// Optional expiry. Plaintext on the row (`files.expires_on`); housekeeping has no company key. On an edit,
    /// absent keeps the file's date and `""` clears it.
    pub expires_on: Option<String>,
}

impl FileIn {
    /// Trims and de-duplicates (tags case-insensitively), then checks the fields.
    fn normalize(&mut self) -> AppResult<()> {
        self.name = base_name(&self.name);
        let mut tags: Vec<String> = Vec::new();
        for t in self.tags.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
            if !tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                tags.push(t.to_string());
            }
        }
        self.tags = tags;
        self.description = self.description.take().map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        self.date = self.date.take().filter(|d| !d.trim().is_empty());
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 200);
        if self.tags.len() > MAX_TAGS {
            e.add("tags", "too_long");
        }
        for (i, t) in self.tags.iter().enumerate() {
            e.text(&format!("tags.{i}"), t, 1, 40);
        }
        e.opt_text("description", &self.description, 2000);
        if self.date.as_deref().is_some_and(|d| v::parse_date(d).is_none()) {
            e.add("date", "invalid_date");
        }
        if self.expires_on.as_deref().is_some_and(|d| !d.trim().is_empty() && v::parse_date(d.trim()).is_none()) {
            e.add("expires_on", "invalid_date");
        }
        e.finish()
    }
}

/// A file as this member sees it: links to records of areas they cannot see are left out (they stay on the
/// file when it is saved).
fn file_json(tree: &Tree, ctx: &CompanyCtx, f: &Stored) -> Value {
    let links: Vec<&RecordLink> = f.data.links.iter().filter(|l| sees_link(ctx, &l.kind)).collect();
    json!({
        "id": f.id, "folder_id": f.folder_id, "folder": tree.path(f.folder_id), "name": f.data.name, "tags": f.data.tags,
        "description": f.data.description, "date": f.data.date, "links": links, "archived": f.data.archived,
        "custom_fields": f.data.custom_fields,
        "uploaded_by": f.data.uploaded_by, "mime": f.mime, "size": f.size, "versions": f.versions,
        "expires_on": f.expires_on.map(|d| d.to_string()),
        "version_id": f.version_id, "keep_until": file_keep(tree, f, f.folder_id).map(|d| d.to_string()),
        "can_write": can_write(ctx, tree, f.folder_id),
        "created_at": rfc3339(f.created_at), "updated_at": rfc3339(f.updated_at),
    })
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/files", get(list).post(upload))
        .route("/api/companies/{cid}/files/folders", get(list_folders).post(create_folder))
        .route("/api/companies/{cid}/files/folders/{id}", axum::routing::put(update_folder).delete(remove_folder))
        .route("/api/companies/{cid}/files/attachments", get(attachments))
        .route("/api/companies/{cid}/files/expiring", get(expiring_list))
        .route("/api/companies/{cid}/files/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/files/{id}/content", get(content))
        .route("/api/companies/{cid}/files/{id}/versions", post(add_version))
        .route("/api/companies/{cid}/files/{id}/expense", post(to_inbox))
        .merge(links::routes())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ListQuery {
    /// The folder to list (none: the top level).
    pub folder: Option<Uuid>,
    /// Search in every folder: names, tags, descriptions, link labels.
    pub q: Option<String>,
    pub tag: Option<String>,
    /// `kind:id` (the files of one record) or `kind` (files linked to any record of that kind).
    pub link: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Include archived files.
    pub archived: bool,
    /// Every folder, without a search.
    pub all: bool,
}

/// Files matching a query, newest first, among those this member sees.
async fn find(st: &AppState, ctx: &CompanyCtx, tree: &Tree, q: &ListQuery) -> AppResult<Vec<Value>> {
    let text = q.q.as_deref().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let tag = q.tag.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let link = q.link.as_deref().filter(|s| !s.is_empty()).map(|l| match l.split_once(':') {
        Some((k, id)) => (k, id.parse::<Uuid>().ok()),
        None => (l, None),
    });
    let date = |s: &Option<String>, f: &'static str| {
        s.as_deref()
            .filter(|d| !d.is_empty())
            .map(|d| v::parse_date(d).ok_or_else(|| AppError::field(f, "invalid_date")))
    };
    let (from, to) = (date(&q.from, "from").transpose()?, date(&q.to, "to").transpose()?);
    let search = text.is_some() || tag.is_some() || link.is_some() || from.is_some() || to.is_some() || q.all;
    // The files of a kind of record this member cannot see are none of theirs to list.
    if link.is_some_and(|(kind, _)| !sees_link(ctx, kind)) {
        return Ok(Vec::new());
    }
    let mut out: Vec<&Stored> = Vec::new();
    let all = load_all(st, ctx).await?;
    for f in &all {
        if (!search && f.folder_id != q.folder)
            || (f.data.archived && !q.archived)
            || !tree.reaches(ctx, f.folder_id, false)
            || !shown(ctx, &f.data.links)
        {
            continue;
        }
        if let Some(t) = &text {
            let hay = [f.data.name.as_str(), f.data.description.as_deref().unwrap_or("")]
                .into_iter()
                .chain(f.data.tags.iter().map(String::as_str))
                .chain(f.data.links.iter().filter(|l| sees_link(ctx, &l.kind)).map(|l| l.label.as_str()))
                .any(|s| s.to_lowercase().contains(t.as_str()));
            if !hay {
                continue;
            }
        }
        if tag.is_some_and(|t| !f.data.tags.iter().any(|x| x.eq_ignore_ascii_case(t))) {
            continue;
        }
        if let Some((kind, id)) = link {
            if !f.data.links.iter().any(|l| l.kind == kind && id.is_none_or(|i| l.id == i)) {
                continue;
            }
        }
        let day = f.data.date.as_deref().and_then(v::parse_date).unwrap_or(f.created_at.date());
        if from.is_some_and(|d| day < d) || to.is_some_and(|d| day > d) {
            continue;
        }
        out.push(f);
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.updated_at));
    Ok(out.into_iter().map(|f| file_json(tree, ctx, f)).collect())
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    // What arrived through upload links lands here first (the server holds no company key between visits).
    links::absorb(&st, &ctx).await?;
    let tree = Tree::load(&st, &ctx, false).await?;
    if q.folder.is_some_and(|f| !tree.reaches(&ctx, Some(f), false)) {
        return Err(AppError::not_found());
    }
    Ok(Json(find(&st, &ctx, &tree, &q).await?))
}

/// The top folder of what the app archives at filing and at closing (docs/FILES.md "Tax archive").
pub const ARCHIVE: &str = "Tax archive";

/// The folder at `path` from the root, each made when missing: the first with `years` of retention, all for the Tax
/// area only, and the first for owners and admins only (it holds the audit trail, which only they read: `team.rs`).
/// Made under a lock, so two archives at once share their folders.
pub(crate) async fn archive_folder(st: &AppState, ctx: &CompanyCtx, path: &[&str], years: u32) -> AppResult<Uuid> {
    archive_folder_for(st, ctx, path, years, Area::Tax).await
}

/// `archive_folder` whose last folder, when made, is for the `last` area (a payroll run's files: Payroll).
async fn archive_folder_for(st: &AppState, ctx: &CompanyCtx, path: &[&str], years: u32, last: Area) -> AppResult<Uuid> {
    let mut tx = ctx.begin(&st.db).await?;
    lock_hierarchy(&mut tx, ctx).await?;
    let mut parent: Option<Uuid> = None;
    for (depth, name) in path.iter().enumerate() {
        let area = Some(if depth + 1 == path.len() { last } else { Area::Tax });
        let rows: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT id, data FROM file_folders WHERE company_id = $1 AND parent_id IS NOT DISTINCT FROM $2 AND deleted_at IS NULL",
        )
        .bind(ctx.id)
        .bind(parent)
        .fetch_all(&mut *tx)
        .await?;
        let mut found = None;
        let mut keep = years.max(crate::return_file::ARCHIVE_YEARS);
        for (id, sealed) in rows {
            let folder = open_doc::<FolderData>(&ctx.dek, "file_folders", id, &sealed)?;
            if folder.name != *name {
                continue;
            }
            if folder.managed_archive && folder.area == area {
                found = Some(id);
                break;
            }
            // Older versions had no marker. Preserve a longer period already
            // chosen for the archive without adopting anyone's folder.
            if depth == 0 && folder.area == Some(Area::Tax) {
                keep = keep.max(folder.retention_years.unwrap_or_default());
            }
        }
        let id = match found {
            Some(id) => id,
            None => {
                let id = Uuid::now_v7();
                let data = FolderData {
                    name: name.to_string(),
                    area,
                    members: Vec::new(),
                    retention_years: (depth == 0).then_some(keep),
                    managed_archive: true,
                };
                sqlx::query("INSERT INTO file_folders (id, company_id, parent_id, data) VALUES ($1, $2, $3, $4)")
                    .bind(id)
                    .bind(ctx.id)
                    .bind(parent)
                    .bind(seal_doc(&ctx.dek, "file_folders", id, &data))
                    .execute(&mut *tx)
                    .await?;
                id
            }
        };
        parent = Some(id);
    }
    tx.commit().await?;
    Ok(parent.expect("a path"))
}

/// Renames the tax archive's folder `name`, if there is one, in the caller's transaction (`return_file::set_aside`).
pub(crate) async fn rename_archived(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    name: &str,
    to: &str,
) -> AppResult<()> {
    let tree = Tree::locked(&mut *tx, ctx, false).await?;
    let root = tree.0.values().find(|f| f.parent_id.is_none() && f.data.managed_archive && f.data.name == ARCHIVE);
    let Some(root) = root.map(|f| f.id) else { return Ok(()) };
    for f in tree.0.values().filter(|f| f.parent_id == Some(root) && f.data.managed_archive && f.data.name == name) {
        let data = FolderData { name: to.into(), ..f.data.clone() };
        sqlx::query("UPDATE file_folders SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
            .bind(f.id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "file_folders", f.id, &data))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Keeps `bytes` as file `name` in `folder`: a new version of the file of that name when there is one (an archive made
/// again keeps the earlier copy as a version), else a new file.
pub(crate) async fn archive_file(
    st: &AppState,
    ctx: &CompanyCtx,
    folder: Uuid,
    name: &str,
    bytes: &[u8],
    mime: &str,
) -> AppResult<Uuid> {
    let by = ctx.auth.name.clone();
    let version = VersionData { filename: name.into(), uploaded_by: by.clone(), signature: None };
    // Under the archive's lock (`archive_folder`), held to the commit: two copies at once make one file, two versions.
    let mut tx = ctx.begin(&st.db).await?;
    let tree = Tree::locked(&mut tx, ctx, false).await?;
    if !tree.live(Some(folder)) || tree.get(folder).is_none_or(|f| !f.data.managed_archive) {
        return Err(AppError::not_found());
    }
    let id =
        match all_from(&mut *tx, ctx).await?.into_iter().find(|f| f.folder_id == Some(folder) && f.data.name == name) {
            Some(f) => {
                add_version_in(&mut tx, ctx, f.id, bytes, mime, &version).await?;
                f.id
            }
            None => {
                let date = Some(crate::invoices::today().to_string());
                let data = FileData { name: name.into(), date, uploaded_by: by, ..Default::default() };
                insert_in(&mut tx, ctx, Some(folder), &data, bytes, mime, &version).await?
            }
        };
    tx.commit().await?;
    Ok(id)
}

/// A bank file exactly as it left for the bank (a payment batch's pain.001 or CSV, a payroll run's WPS salary file in
/// its Payroll folder), kept in Tax archive → Bank files, which only owners and admins open, and linked to its record. The same name again
/// (a batch's file downloaded twice) is a new version of it.
pub(crate) async fn archive_bank_file(
    st: &AppState,
    ctx: &CompanyCtx,
    name: &str,
    bytes: &[u8],
    mime: &str,
    (kind, record): (&str, Uuid),
) -> AppResult<Uuid> {
    let link = RecordLink { kind: kind.into(), id: record, label: label(st, ctx, kind, record).await? };
    let years = crate::return_file::ARCHIVE_YEARS;
    // Salaries: for owners and admins who reach Payroll too.
    let folder = match kind {
        "payroll_run" => archive_folder_for(st, ctx, &[ARCHIVE, "Bank files", "Payroll"], years, Area::Payroll).await?,
        _ => archive_folder(st, ctx, &[ARCHIVE, "Bank files"], years).await?,
    };
    let id = archive_file(st, ctx, folder, name, bytes, mime).await?;
    let mut tx = ctx.begin(&st.db).await?;
    add_link_in(&mut tx, ctx, id, link).await?;
    tx.commit().await?;
    Ok(id)
}

/// The tax archive's folders by name, each with the names of its files, whoever asks: what `return_file` keeps complete.
pub(crate) async fn archive_contents(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(String, Vec<String>)>> {
    let tree = Tree::load(st, ctx, false).await?;
    let root = tree.0.values().find(|f| f.parent_id.is_none() && f.data.managed_archive && f.data.name == ARCHIVE);
    let Some(root) = root.map(|f| f.id) else { return Ok(Vec::new()) };
    let files = load_all(st, ctx).await?;
    let folders = tree.0.values().filter(|f| f.parent_id == Some(root) && f.data.managed_archive);
    let inside = |id: Uuid| files.iter().filter(|f| f.folder_id == Some(id)).map(|f| f.data.name.clone()).collect();
    Ok(folders.map(|f| (f.data.name.clone(), inside(f.id))).collect())
}

/// The archive's periods and their files (Tax → Archive), newest folder first; `null` before anything was archived.
pub(crate) async fn archive_listing(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let tree = Tree::load(st, ctx, false).await?;
    let root = tree
        .0
        .values()
        .find(|f| f.parent_id.is_none() && f.data.managed_archive && f.data.name == ARCHIVE)
        .map(|f| f.id);
    // As Files shows it: a member the folder is closed to sees nothing of it.
    let Some(root) = root.filter(|r| tree.reaches(ctx, Some(*r), false)) else { return Ok(Value::Null) };
    let files = load_all(st, ctx).await?;
    let mut periods: Vec<&Folder> = tree
        .0
        .values()
        .filter(|f| f.parent_id == Some(root) && f.data.managed_archive && tree.reaches(ctx, Some(f.id), false))
        .collect();
    periods.sort_by_key(|p| std::cmp::Reverse(p.id));
    let list: Vec<Value> = periods
        .iter()
        .map(|p| {
            let inside: Vec<Value> =
                files.iter().filter(|f| f.folder_id == Some(p.id)).map(|f| file_json(&tree, ctx, f)).collect();
            json!({ "folder_id": p.id, "name": p.data.name, "files": inside })
        })
        .collect();
    Ok(json!({ "folder_id": root, "retention_years": tree.retention(Some(root)), "periods": list }))
}

/// A document the app made as evidence for records (a notice to a customer), kept at the top level of Files and
/// linked to them, dated today.
pub(crate) async fn store_generated(
    st: &AppState,
    ctx: &CompanyCtx,
    name: &str,
    bytes: &[u8],
    mime: &str,
    links: Vec<RecordLink>,
) -> AppResult<Uuid> {
    let by = ctx.auth.name.clone();
    let date = Some(crate::invoices::today().to_string());
    let data = FileData { name: name.into(), date, links, uploaded_by: by.clone(), ..Default::default() };
    let version = VersionData { filename: name.into(), uploaded_by: by, signature: None };
    let mut tx = ctx.begin(&st.db).await?;
    let id = insert_in(&mut tx, ctx, None, &data, bytes, mime, &version).await?;
    tx.commit().await?;
    Ok(id)
}

/// For a non-root upload, validate the folder under the hierarchy lock first.
async fn insert_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    folder: Option<Uuid>,
    data: &FileData,
    bytes: &[u8],
    mime: &str,
    version: &VersionData,
) -> AppResult<Uuid> {
    if !hold_folder(tx, ctx, folder).await? {
        return Err(AppError::field("folder_id", "not_found"));
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO files (id, company_id, folder_id, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(folder)
        .bind(seal_doc(&ctx.dek, "files", id, data))
        .execute(&mut *tx)
        .await?;
    add_version_in(tx, ctx, id, bytes, mime, version).await?;
    Ok(id)
}

async fn add_version_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    file: Uuid,
    bytes: &[u8],
    mime: &str,
    data: &VersionData,
) -> AppResult<Uuid> {
    let vid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_versions (id, file_id, company_id, mime, size, file_enc, data) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(vid)
    .bind(file)
    .bind(ctx.id)
    .bind(mime)
    .bind(bytes.len() as i32)
    .bind(crypto::encrypt(&ctx.dek, format!("file_versions-file:{vid}").as_bytes(), bytes))
    .bind(seal_doc(&ctx.dek, "file_versions", vid, data))
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE files SET updated_at = now() WHERE id = $1").bind(file).execute(&mut *tx).await?;
    Ok(vid)
}

/// Stores a signed copy of version `of` (its evidence in `data.signature`): the current version while the text it signs is
/// (that version, or an earlier signed copy of it), else right under the version that replaced that text.
async fn add_signed_in(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    file: Uuid,
    of: Uuid,
    bytes: &[u8],
    data: &VersionData,
) -> AppResult<Uuid> {
    let vid = add_version_in(&mut *tx, ctx, file, bytes, "application/pdf", data).await?;
    // Its retention runs from the signature, wherever the signed copy stands among the versions.
    sqlx::query(
        "UPDATE files SET signed_at = GREATEST(signed_at, (SELECT max(done_at) FROM file_links \
         WHERE file_id = $1 AND kind = 'signature' AND status = 'signed')) WHERE id = $1",
    )
    .bind(file)
    .execute(&mut *tx)
    .await?;
    let rows = sqlx::query(
        "SELECT id, data, created_at FROM file_versions WHERE file_id = $1 AND company_id = $2 AND id <> $3 \
         ORDER BY created_at, id",
    )
    .bind(file)
    .bind(ctx.id)
    .bind(vid)
    .fetch_all(&mut *tx)
    .await?;
    let signed = |d: &VersionData| d.signature.as_ref().map(|s| s["sha256"].clone());
    for r in rows.iter().skip_while(|r| r.get::<Uuid, _>("id") != of).skip(1) {
        let later: VersionData =
            open_doc(&ctx.dek, "file_versions", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        if signed(&later) != signed(data) {
            sqlx::query("UPDATE file_versions SET created_at = $2 WHERE id = $1")
                .bind(vid)
                .bind(r.get::<OffsetDateTime, _>("created_at") - time::Duration::microseconds(1))
                .execute(&mut *tx)
                .await?;
            break;
        }
    }
    Ok(vid)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UploadIn {
    #[serde(flatten)]
    meta: FileIn,
    filename: String,
    file: Option<String>,
}

async fn upload(State(st): State<AppState>, ctx: CompanyCtx, Input(mut req): Input<UploadIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("file-upload:{}", ctx.auth.user_id), 500, 3600).await?;
    let filename = base_name(&req.filename);
    if req.meta.name.trim().is_empty() {
        req.meta.name = filename.clone();
    }
    req.meta.normalize()?;
    let (bytes, mime) = parse_upload(req.file.as_deref(), &filename)?;
    let links = resolve(&st, &ctx, &req.meta.links, &[]).await?;
    crate::custom_fields::check(&st, &ctx, "file", None, &mut req.meta.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let tree = Tree::locked(&mut tx, &ctx, false).await?;
    if !tree.reaches(&ctx, req.meta.folder_id, false) {
        return Err(AppError::field("folder_id", "not_found"));
    }
    if !tree.reaches(&ctx, req.meta.folder_id, true) {
        return Err(crate::access::restricted());
    }
    let m = req.meta;
    let data = FileData {
        name: m.name,
        tags: m.tags,
        description: m.description,
        date: m.date,
        links,
        archived: false,
        uploaded_by: ctx.auth.name.clone(),
        custom_fields: m.custom_fields,
    };
    let version = VersionData { filename, uploaded_by: ctx.auth.name.clone(), signature: None };
    let id = insert_in(&mut tx, &ctx, m.folder_id, &data, &bytes, mime, &version).await?;
    let expires = expiry_date(&m.expires_on);
    sqlx::query("UPDATE files SET expires_on = $3 WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(expires)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "file.uploaded", json!({ "file_id": id, "folder_id": m.folder_id, "mime": mime })).await;
    crate::rules::emit(&st, ctx.id, "file", id, "created", &[], &[]).await;
    let f = load(&st, &ctx, &tree, id, false).await?;
    Ok((StatusCode::CREATED, Json(file_json(&tree, &ctx, &f))).into_response())
}

async fn versions_json(st: &AppState, ctx: &CompanyCtx, file: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT id, mime, size, data, created_at FROM file_versions WHERE file_id = $1 AND company_id = $2 \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(file)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let d: VersionData = open_doc(&ctx.dek, "file_versions", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            // A signed copy's day is the signature's: its row's time only says where it stands (`add_signed_in`).
            let signed = d.signature.as_ref().and_then(|s| s["accepted_at"].as_str().or(s["signed_at"].as_str()));
            let at = signed.map_or_else(|| rfc3339(r.get("created_at")), str::to_string);
            Ok(json!({ "id": id, "filename": d.filename, "uploaded_by": d.uploaded_by, "signature": d.signature,
                       "mime": r.get::<String, _>("mime"), "size": r.get::<i32, _>("size"), "created_at": at }))
        })
        .collect()
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = load(&st, &ctx, &tree, id, false).await?;
    let mut out = file_json(&tree, &ctx, &f);
    out["history"] = json!(versions_json(&st, &ctx, id).await?);
    out["public_links"] = json!(links::of_target(&st, &ctx, &tree, Some(id), None).await?);
    Ok(Json(out))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<FileIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    req.normalize()?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = load(&st, &ctx, &tree, id, true).await?;
    v::check_seen(seen, f.updated_at)?;
    let mut links = resolve(&st, &ctx, &req.links, &f.data.links).await?;
    let fields = crate::custom_fields::check(&st, &ctx, "file", Some(id), &mut req.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let tree = Tree::locked(&mut tx, &ctx, false).await?;
    let current = load_from(&mut *tx, &ctx, &tree, id, true).await?;
    if current.updated_at != f.updated_at {
        return Err(AppError::conflict("conflict", "This file changed. Reload before saving."));
    }
    let f = current;
    if req.folder_id != f.folder_id {
        if !tree.reaches(&ctx, req.folder_id, false) {
            return Err(AppError::field("folder_id", "not_found"));
        }
        if !tree.reaches(&ctx, req.folder_id, true) {
            return Err(crate::access::restricted());
        }
        // A file under retention moves only where it is kept at least as long.
        let now = file_keep(&tree, &f, f.folder_id);
        let then = file_keep(&tree, &f, req.folder_id);
        // Moving evidence to a regular folder could expose it, or let a later
        // policy change remove the minimum retention. Keep its original path.
        let managed = f.folder_id.and_then(|folder| tree.get(folder)).is_some_and(|folder| folder.data.managed_archive);
        if let Some(until) = now.filter(|u| *u >= crate::invoices::today() && (managed || then.is_none_or(|t| t < *u)))
        {
            return Err(retained(until));
        }
    }
    // Links this member is not shown stay as they are.
    for l in f.data.links.iter().filter(|l| !sees_link(&ctx, &l.kind)) {
        if !links.contains(l) {
            links.push(l.clone());
        }
    }
    let data = FileData {
        name: req.name,
        tags: req.tags,
        description: req.description,
        date: req.date,
        links,
        archived: req.archived,
        uploaded_by: f.data.uploaded_by.clone(),
        custom_fields: req.custom_fields,
    };
    let expires = match req.expires_on.as_deref() {
        None => f.expires_on,
        Some(_) => expiry_date(&req.expires_on),
    };
    // Archived: no more reminders. A new date, or the file taken out of the archive: the stages start again.
    if !hold_folder(&mut tx, &ctx, req.folder_id).await? {
        return Err(AppError::field("folder_id", "not_found"));
    }
    sqlx::query(
        "UPDATE files SET folder_id = $3, data = $4, expires_on = $5, \
         reminded = CASE WHEN $6 THEN 0 WHEN expires_on IS DISTINCT FROM $5 OR reminded = 0 THEN NULL ELSE reminded END, \
         updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(req.folder_id)
    .bind(seal_doc(&ctx.dek, "files", id, &data))
    .bind(expires)
    .bind(data.archived)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "file.updated", json!({ "file_id": id, "folder_id": req.folder_id, "archived": data.archived }))
        .await;
    crate::rules::emit(&st, ctx.id, "file", id, "updated", &fields, &[]).await;
    let f = load(&st, &ctx, &tree, id, false).await?;
    Ok(Json(file_json(&tree, &ctx, &f)))
}

/// To the 30-day trash, unless the folder's retention still keeps the file.
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let tree = Tree::load(&st, &ctx, false).await?;
    load(&st, &ctx, &tree, id, true).await?;
    if crate::items::load_items(&st, &ctx)
        .await?
        .iter()
        .any(|i| i.data.excise.as_ref().and_then(|x| x.lab_report.as_ref()).is_some_and(|r| r.file_id == id))
    {
        return Err(AppError::conflict("file_in_use", "An excise item relies on this laboratory report"));
    }
    if crate::direct_debits::form_in_use(&st, &ctx, id).await? {
        return Err(AppError::conflict("file_in_use", "It is the signed form of a direct-debit mandate"));
    }
    crate::trash::move_to_trash(&st, &ctx, "file", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn expiry_date(s: &Option<String>) -> Option<Date> {
    s.as_deref().map(str::trim).filter(|d| !d.is_empty()).and_then(v::parse_date)
}

/// A version's bytes; the current one unless `version` names another.
pub(crate) async fn version_bytes(
    st: &AppState,
    ctx: &CompanyCtx,
    file: Uuid,
    version: Option<Uuid>,
) -> AppResult<(Uuid, String, VersionData, Vec<u8>)> {
    let r = sqlx::query(
        "SELECT id, mime, data, file_enc FROM file_versions WHERE file_id = $1 AND company_id = $2 \
         AND ($3::uuid IS NULL OR id = $3) ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(file)
    .bind(ctx.id)
    .bind(version)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let vid: Uuid = r.get("id");
    let data = open_doc(&ctx.dek, "file_versions", vid, r.get::<Vec<u8>, _>("data").as_slice())?;
    let bytes =
        crypto::decrypt(&ctx.dek, format!("file_versions-file:{vid}").as_bytes(), &r.get::<Vec<u8>, _>("file_enc"))?;
    Ok((vid, r.get("mime"), data, bytes.to_vec()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ContentQuery {
    version: Option<Uuid>,
}

async fn content(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ContentQuery>,
) -> AppResult<Response> {
    let tree = Tree::load(&st, &ctx, false).await?;
    load(&st, &ctx, &tree, id, false).await?;
    let (_, mime, _, bytes) = version_bytes(&st, &ctx, id, q.version).await?;
    let disposition = if previewable(&mime) { "inline" } else { "attachment" };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, disposition.into()),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VersionIn {
    filename: String,
    file: Option<String>,
    /// End the file's open signature requests: they show the text this version replaces.
    end_signatures: bool,
}

/// Replaces the file with a new version; every earlier version stays in its history.
async fn add_version(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<VersionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("file-upload:{}", ctx.auth.user_id), 500, 3600).await?;
    let filename = base_name(&req.filename);
    let (bytes, mime) = parse_upload(req.file.as_deref(), &filename)?;
    let mut tx = ctx.begin(&st.db).await?;
    let tree = Tree::locked(&mut tx, &ctx, false).await?;
    load_from(&mut *tx, &ctx, &tree, id, true).await?;
    let data = VersionData { filename, uploaded_by: ctx.auth.name.clone(), signature: None };
    let vid = add_version_in(&mut tx, &ctx, id, &bytes, mime, &data).await?;
    let ended = if req.end_signatures { links::end_signatures(&mut tx, &ctx, id).await? } else { Vec::new() };
    tx.commit().await?;
    ctx.audit(&st.db, "file.version_added", json!({ "file_id": id, "version_id": vid, "mime": mime })).await;
    for link in ended {
        ctx.audit(&st.db, "file_link.revoked", json!({ "link_id": link })).await;
    }
    let f = load(&st, &ctx, &tree, id, false).await?;
    let mut out = file_json(&tree, &ctx, &f);
    out["history"] = json!(versions_json(&st, &ctx, id).await?);
    out["public_links"] = json!(links::of_target(&st, &ctx, &tree, Some(id), None).await?);
    Ok(Json(out))
}

/// "Create an expense from this": a copy of the current version goes to the document inbox, where the AI
/// reads it and a person reviews it (`documents.rs`); the expense made from it is linked back to the file. A version
/// goes there once: asked again, the answer is the document it is already, with the purchase made from it.
async fn to_inbox(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    if !sees(&ctx, Area::Purchases, true) {
        return Err(crate::access::restricted());
    }
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = load(&st, &ctx, &tree, id, false).await?;
    let (version, mime, v, bytes) = version_bytes(&st, &ctx, id, None).await?;
    if crate::expenses::file_type(&bytes).is_none() {
        return Err(AppError::conflict("file_type", "Only a PDF or a photo can become an expense"));
    }
    let name = if v.filename.is_empty() { f.data.name.clone() } else { v.filename };
    let doc = crate::documents::insert_from_file(&st, &ctx, name, &bytes, &mime, (id, version)).await?;
    Ok(Json(doc))
}

// ---------------------------------------------------------------------------
// Folders
// ---------------------------------------------------------------------------

fn folder_json(tree: &Tree, ctx: &CompanyCtx, f: &Folder) -> Value {
    json!({
        "id": f.id, "parent_id": f.parent_id, "name": f.data.name, "path": tree.path(Some(f.id)),
        "area": f.data.area, "members": f.data.members, "retention_years": f.data.retention_years,
        "managed_archive": f.data.managed_archive,
        "keep_years": tree.retention(Some(f.id)), "can_write": can_write(ctx, tree, Some(f.id)),
        "updated_at": rfc3339(f.updated_at),
    })
}

async fn list_folders(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let tree = Tree::load(&st, &ctx, false).await?;
    let mut out: Vec<(String, Value)> = tree
        .0
        .values()
        .filter(|f| tree.reaches(&ctx, Some(f.id), false))
        .map(|f| (tree.path(Some(f.id)).to_lowercase(), folder_json(&tree, &ctx, f)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Json(out.into_iter().map(|(_, v)| v).collect()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FolderIn {
    name: String,
    parent_id: Option<Uuid>,
    area: Option<Area>,
    members: Vec<Uuid>,
    retention_years: Option<u32>,
}

/// Checks a folder's fields; access and retention are an owner's or an admin's to set.
async fn check_folder(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    req: &mut FolderIn,
    old: Option<&FolderData>,
) -> AppResult<()> {
    req.name = req.name.trim().to_string();
    req.members.sort();
    req.members.dedup();
    let mut e = Errors::default();
    e.text("name", &req.name, 1, 100);
    if req.retention_years.is_some_and(|y| !(1..=50).contains(&y)) {
        e.add("retention_years", "invalid");
    }
    let added = v::new_refs(req.members.iter().copied(), old.iter().flat_map(|o| o.members.iter().copied()));
    if !added.is_empty() {
        let known: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memberships WHERE company_id = $1 AND user_id = ANY($2)")
                .bind(ctx.id)
                .bind(&added)
                .fetch_one(tx)
                .await?;
        if known != added.len() as i64 {
            e.add("members", "not_found");
        }
    }
    e.finish()?;
    let (area, members, years) = old.map_or((None, &[][..], None), |o| (o.area, &o.members[..], o.retention_years));
    if (req.area != area || req.members != members || req.retention_years != years) && ctx.role < Role::Admin {
        return Err(AppError::forbidden());
    }
    Ok(())
}

async fn create_folder(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<FolderIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    check_folder(&mut tx, &ctx, &mut req, None).await?;
    let tree = Tree::locked(&mut tx, &ctx, false).await?;
    if !tree.reaches(&ctx, req.parent_id, false) {
        return Err(AppError::field("parent_id", "not_found"));
    }
    if !tree.reaches(&ctx, req.parent_id, true) {
        return Err(crate::access::restricted());
    }
    if tree.chain(req.parent_id).is_none_or(|c| c.len() + 1 >= MAX_DEPTH) {
        return Err(AppError::field("parent_id", "too_deep"));
    }
    let id = Uuid::now_v7();
    let data = FolderData {
        name: req.name,
        area: req.area,
        members: req.members,
        retention_years: req.retention_years,
        managed_archive: false,
    };
    if !hold_folder(&mut tx, &ctx, req.parent_id).await? {
        return Err(AppError::field("parent_id", "not_found"));
    }
    sqlx::query("INSERT INTO file_folders (id, company_id, parent_id, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(req.parent_id)
        .bind(seal_doc(&ctx.dek, "file_folders", id, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "folder.created",
        json!({ "folder_id": id, "parent_id": req.parent_id, "area": data.area, "members": data.members.len(),
                "retention_years": data.retention_years }),
    )
    .await;
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = tree.get(id).ok_or_else(AppError::not_found)?;
    Ok((StatusCode::CREATED, Json(folder_json(&tree, &ctx, f))))
}

async fn update_folder(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<FolderIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let tree = Tree::locked(&mut tx, &ctx, false).await?;
    if !tree.reaches(&ctx, Some(id), false) {
        return Err(AppError::not_found());
    }
    if !tree.reaches(&ctx, Some(id), true) {
        return Err(crate::access::restricted());
    }
    let old = tree.get(id).ok_or_else(AppError::not_found)?.clone();
    v::check_seen(seen, old.updated_at)?;
    check_folder(&mut tx, &ctx, &mut req, Some(&old.data)).await?;
    if old.data.managed_archive {
        if req.name != old.data.name
            || req.parent_id != old.parent_id
            || req.area != old.data.area
            || req.members != old.data.members
        {
            return Err(archive_protected());
        }
        if (old.parent_id.is_none() && req.retention_years.is_none())
            || req.retention_years.is_some_and(|y| y < crate::return_file::ARCHIVE_YEARS)
        {
            return Err(AppError::field("retention_years", "out_of_range"));
        }
    }
    if req.parent_id != old.parent_id {
        if !tree.reaches(&ctx, req.parent_id, true) {
            return Err(AppError::field("parent_id", "not_found"));
        }
        // Not into itself or below itself, nor deeper than the limit (with its own subfolders).
        let below = tree.chain(req.parent_id).is_none_or(|c| c.iter().any(|f| f.id == id));
        let depth = tree.0.values().filter_map(|f| tree.chain(Some(f.id))).filter(|c| c.iter().any(|x| x.id == id));
        let height = depth.map(|c| c.iter().position(|x| x.id == id).unwrap_or(0) + 1).max().unwrap_or(1);
        if below || tree.chain(req.parent_id).is_none_or(|c| c.len() + height >= MAX_DEPTH) {
            return Err(AppError::field("parent_id", "invalid"));
        }
    }
    // Keeping files for less time (a shorter retention, or a move out of a folder that kept them) is an owner's
    // decision: it opens files to deletion that the company decided to keep.
    let before = tree.retention(Some(id));
    let parent = tree.retention(req.parent_id);
    let after = req.retention_years.into_iter().chain(parent).max();
    if after < before && ctx.role < Role::Owner {
        return Err(AppError::new(StatusCode::FORBIDDEN, "owner_only", "Only an owner can shorten a retention period"));
    }
    let data = FolderData {
        name: req.name,
        area: req.area,
        members: req.members,
        retention_years: req.retention_years,
        managed_archive: old.data.managed_archive,
    };
    if !hold_folder(&mut tx, &ctx, req.parent_id).await? {
        return Err(AppError::field("parent_id", "not_found"));
    }
    sqlx::query(
        "UPDATE file_folders SET parent_id = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(req.parent_id)
    .bind(seal_doc(&ctx.dek, "file_folders", id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let changed = data.area != old.data.area || data.members != old.data.members;
    ctx.audit(
        &st.db,
        "folder.updated",
        json!({ "folder_id": id, "parent_id": req.parent_id, "access_changed": changed,
                "retention_years": data.retention_years, "previous_retention_years": old.data.retention_years }),
    )
    .await;
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = tree.get(id).ok_or_else(AppError::not_found)?;
    Ok(Json(folder_json(&tree, &ctx, f)))
}

fn archive_protected() -> AppError {
    AppError::conflict(
        "managed_archive",
        "The tax archive manages this folder. You can extend retention in its settings.",
    )
}

/// An empty folder goes to the trash (files go one by one, each checked against retention).
async fn remove_folder(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    crate::trash::move_to_trash(&st, &ctx, "folder", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn check_trash(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, kind: &str, id: Uuid) -> AppResult<()> {
    let tree = Tree::locked(tx, ctx, false).await?;
    if kind == "file" {
        let f = load_from(tx, ctx, &tree, id, true).await?;
        if let Some(until) = file_keep(&tree, &f, f.folder_id).filter(|u| *u >= crate::invoices::today()) {
            return Err(retained(until));
        }
        return Ok(());
    }
    if !tree.reaches(ctx, Some(id), false) {
        return Err(AppError::not_found());
    }
    if !tree.reaches(ctx, Some(id), true) {
        return Err(crate::access::restricted());
    }
    if tree.get(id).is_some_and(|f| f.data.managed_archive) {
        return Err(archive_protected());
    }
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM files WHERE folder_id = $1 AND deleted_at IS NULL) \
         OR EXISTS (SELECT 1 FROM file_folders WHERE parent_id = $1 AND deleted_at IS NULL)",
    )
    .bind(id)
    .fetch_one(tx)
    .await?;
    if busy {
        return Err(AppError::conflict("folder_not_empty", "Move or delete what is in the folder first"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The trash (trash.rs)
// ---------------------------------------------------------------------------

/// A trashed file's or folder's label, or `None` when this member may not see where it was.
pub fn trash_label(
    ctx: &CompanyCtx,
    tree: &Tree,
    kind: &str,
    id: Uuid,
    data: &[u8],
    parent: Option<Uuid>,
) -> Option<String> {
    // A folder's own access rules count too, as for restoring it.
    if !tree.reaches(ctx, if kind == "folder" { Some(id) } else { parent }, false) {
        return None;
    }
    let name = if kind == "folder" {
        open_doc::<FolderData>(&ctx.dek, "file_folders", id, data).ok()?.name
    } else {
        Some(open_doc::<FileData>(&ctx.dek, "files", id, data).ok()?).filter(|d| shown(ctx, &d.links))?.name
    };
    let path = tree.path(parent);
    Some(if path.is_empty() { name } else { format!("{path} / {name}") })
}

/// A template may reuse a folder from an earlier copy. Check every new path, including
/// such a parent and its ancestors, before committing the copied tree. What was put below a
/// folder closed to this member here stays out, as he could not make it there himself.
pub(crate) async fn finish_folder_copy(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    created: &[Uuid],
) -> AppResult<()> {
    let tree = Tree::read(&mut *tx, ctx, true).await?;
    let mut closed = Vec::new();
    for &id in created {
        let chain = tree
            .chain(Some(id))
            .filter(|c| c.len() < MAX_DEPTH)
            .ok_or_else(|| AppError::field("parent_id", "invalid"))?;
        if chain.iter().any(|f| f.deleted) {
            return Err(AppError::conflict("folder_in_trash", "Restore the destination folder first"));
        }
        if !chain[1..].iter().all(|f| allowed(ctx, &f.data, true)) {
            closed.push(id);
        }
    }
    sqlx::query("DELETE FROM file_folders WHERE company_id = $1 AND id = ANY($2)")
        .bind(ctx.id)
        .bind(&closed)
        .execute(tx)
        .await?;
    Ok(())
}

/// A trashed file or folder comes back only into a live folder it may still change.
/// In the restore's transaction, under the hierarchy lock: the folder it goes back to is held until it commits
/// (`hold_folder`).
pub(crate) async fn check_restore(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    id: Uuid,
) -> AppResult<()> {
    let tree = Tree::locked(tx, ctx, true).await?;
    let sql = if kind == "folder" {
        "SELECT parent_id FROM file_folders WHERE id = $1 AND company_id = $2"
    } else {
        "SELECT folder_id FROM files WHERE id = $1 AND company_id = $2"
    };
    let parent: Option<Uuid> = sqlx::query_scalar(sql)
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    // A folder's own access rules count too: a member it is closed to does not bring it back.
    if !tree.reaches(ctx, if kind == "folder" { Some(id) } else { parent }, true) {
        return Err(AppError::not_found());
    }
    if !tree.live(parent) || !hold_folder(tx, ctx, parent).await? {
        return Err(AppError::conflict("folder_in_trash", "Restore its folder first"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Files other modules keep, shown here without copying them
// ---------------------------------------------------------------------------

async fn attachments(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let mut out: Vec<(OffsetDateTime, Value)> = Vec::new();
    let base = format!("/api/companies/{}", ctx.id);
    if sees(&ctx, Area::Purchases, false) {
        for e in crate::expenses::load_range_all(&st, &ctx, None, None).await? {
            let Some(mime) = e.attachment_type.clone() else { continue };
            out.push((e.created_at, json!({
                "source": "expense", "id": e.id, "name": format!("{} · {}", e.data.supplier_name, e.data.date), "mime": mime,
                "date": e.data.date, "content": format!("{base}/expenses/{}/attachment", e.id),
                "record": format!("/c/{}/expenses?open={}", ctx.id, e.id),
            })));
        }
        let rows = sqlx::query(
            "SELECT id, mime, data, created_at FROM documents WHERE company_id = $1 AND deleted_at IS NULL",
        )
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
        for r in rows {
            let id: Uuid = r.get("id");
            let d: crate::documents::DocData =
                open_doc(&ctx.dek, "documents", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            let at: OffsetDateTime = r.get("created_at");
            out.push((at, json!({
                "source": "inbox", "id": id, "name": d.filename, "mime": r.get::<String, _>("mime"), "date": at.date().to_string(),
                "content": format!("{base}/documents/{id}/file"), "record": format!("/c/{}/documents?review={id}", ctx.id),
            })));
        }
    }
    // Employee documents (UAE IDs, visas, permits) for members who reach People, opened through People.
    if sees(&ctx, Area::People, false) {
        out.extend(crate::people::document_files(&st, &ctx).await?);
    }
    if sees(&ctx, Area::Crm, false) {
        let rows = sqlx::query(
            "SELECT id, mime, data, created_at FROM contracts WHERE company_id = $1 AND deleted_at IS NULL",
        )
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
        for r in rows {
            let id: Uuid = r.get("id");
            let d: crate::contracts::ContractData =
                open_doc(&ctx.dek, "contracts", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            let at: OffsetDateTime = r.get("created_at");
            out.push((at, json!({
                "source": "contract", "id": id, "name": d.title, "filename": d.filename, "mime": r.get::<String, _>("mime"),
                "date": at.date().to_string(), "content": format!("{base}/contracts/{id}/file"),
                "record": format!("/c/{}/crm?tab=contracts&contract={id}", ctx.id),
            })));
        }
    }
    out.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    Ok(Json(out.into_iter().map(|(_, v)| v).collect()))
}

// ---------------------------------------------------------------------------
// Automation (registry::automate) and the bell
// ---------------------------------------------------------------------------

/// Uploads and signatures that arrived through links become files; reminders go to people asked for a
/// document whose deadline is near.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let absorbed = links::absorb(st, ctx).await?;
    let reminded = links::remind(st, ctx).await?;
    Ok(json!({ "absorbed": absorbed, "reminded": reminded }))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "find_documents",
        description: "Search the company's files (Files): by words in the name, tags, description or the linked record's name, by tag, by linked record (kind and id), or by date. Returns up to 50 files with their folder, tags, date and links.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "query": { "type": "string" }, "tag": { "type": "string" },
                        "linked_kind": { "type": "string", "enum": LINK_KINDS }, "linked_id": { "type": "string" },
                        "from": { "type": "string", "description": "YYYY-MM-DD" }, "to": { "type": "string", "description": "YYYY-MM-DD" } }),
                &[],
            )
        },
    },
    Tool {
        name: "link_document",
        description: "Link a file to a record (customer or supplier contact, invoice, expense, employee, project, deal or contract) so it shows on that record.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "file_id": { "type": "string" }, "kind": { "type": "string", "enum": LINK_KINDS },
                        "record_id": { "type": "string" } }),
                &["file_id", "kind", "record_id"],
            )
        },
    },
    Tool {
        name: "request_document",
        description: "Ask a person to upload a document by a deadline: a member (by email), a contact (customer_id) or anyone (name and email). Creates a private upload link, emails it when an email address is known and mail is set up, and reminds them before the deadline. Uploads land in the chosen folder.",
        access: Access::Critical,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "title": { "type": "string", "description": "what to upload" }, "message": { "type": "string" },
                        "due_date": { "type": "string", "description": "YYYY-MM-DD" }, "member_email": { "type": "string" },
                        "customer_id": { "type": "string" }, "name": { "type": "string" }, "email": { "type": "string" },
                        "folder_id": { "type": "string" } }),
                &["title"],
            )
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let id = |k: &str| s(k).and_then(|x| x.parse::<Uuid>().ok());
    let result: AppResult<ToolOutput> = async {
        let tree = Tree::load(st, ctx, false).await?;
        match name {
            "find_documents" => {
                let link = s("linked_kind").map(|k| match s("linked_id") {
                    Some(i) => format!("{k}:{i}"),
                    None => k,
                });
                let q = ListQuery {
                    q: s("query"),
                    tag: s("tag"),
                    link,
                    from: s("from"),
                    to: s("to"),
                    all: true,
                    ..Default::default()
                };
                let mut files = find(st, ctx, &tree, &q).await?;
                files.truncate(50);
                for f in &mut files {
                    f["url"] = json!(format!("/c/{}/files?file={}", ctx.id, f["id"].as_str().unwrap_or_default()));
                }
                Ok((json!({ "files": files }), None))
            }
            "link_document" => {
                let file = id("file_id").ok_or_else(|| AppError::field("file_id", "required"))?;
                let f = load(st, ctx, &tree, file, true).await?;
                let kind = s("kind").unwrap_or_default();
                let asked = LinkIn { kind, id: id("record_id") };
                let mut wanted: Vec<LinkIn> =
                    f.data.links.iter().map(|l| LinkIn { kind: l.kind.clone(), id: Some(l.id) }).collect();
                wanted.push(asked);
                let links = resolve(st, ctx, &wanted, &f.data.links).await?;
                let asked = wanted.last().expect("just added");
                let added = links.into_iter().find(|l| l.kind == asked.kind && Some(l.id) == asked.id);
                // Added to the file as it is now, under its lock: a colleague's edit meanwhile is kept, and one moved
                // out of this member's reach or deleted meanwhile is left alone.
                if let Some(link) = added.clone() {
                    let mut tx = ctx.begin(&st.db).await?;
                    let tree = Tree::locked(&mut tx, ctx, false).await?;
                    load_from(&mut *tx, ctx, &tree, file, true).await?;
                    add_link_in(&mut tx, ctx, file, link).await?;
                    tx.commit().await?;
                }
                ctx.audit(&st.db, "file.updated", json!({ "file_id": file, "via": "assistant" })).await;
                let label = added.map(|l| l.label).unwrap_or_default();
                let card = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: format!("{} linked to {label}", f.data.name),
                    link: Some(format!("/c/{}/files?file={file}", ctx.id)),
                };
                Ok((json!({ "ok": true, "file_id": file, "linked_to": label }), Some(card)))
            }
            _ => {
                let member = match s("member_email") {
                    Some(email) => Some(
                        sqlx::query_scalar::<_, Uuid>(
                            "SELECT u.id FROM users u JOIN memberships m ON m.user_id = u.id \
                             WHERE m.company_id = $1 \
                             AND (m.valid_until IS NULL OR m.valid_until > now()) AND lower(u.email) = lower($2)",
                        )
                        .bind(ctx.id)
                        .bind(&email)
                        .fetch_optional(&st.db)
                        .await?
                        .ok_or_else(|| AppError::field("member_email", "not_found"))?,
                    ),
                    None => None,
                };
                let req = links::RequestIn {
                    title: s("title").unwrap_or_default(),
                    message: s("message"),
                    due_date: s("due_date"),
                    folder_id: crate::agent::tool_id(input, "folder_id", "folder_id")?,
                    member_id: member,
                    customer_id: crate::agent::tool_id(input, "customer_id", "customer_id")?,
                    name: s("name"),
                    email: s("email"),
                    send: true,
                    ..Default::default()
                };
                let out = links::create_request(st, ctx, req).await?;
                let card = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: format!("Document requested: {}", s("title").unwrap_or_default()),
                    link: Some(format!("/c/{}/files?tab=requests", ctx.id)),
                };
                Ok((out, Some(card)))
            }
        }
    }
    .await;
    Some(result)
}

/// The card of `request_document`: what is asked, of whom, at which address (written into the input) and the text.
pub(crate) async fn describe_request(st: &AppState, ctx: &CompanyCtx, input: &mut Value) -> AppResult<String> {
    let s = |input: &Value, k: &str| crate::sales::text(input, k);
    let who = if let Some(member) = s(input, "member_email") {
        format!("member {member}")
    } else {
        let mut name = s(input, "name").unwrap_or_default();
        let mut email = s(input, "email");
        if let Some(id) = s(input, "customer_id").and_then(|c| c.parse().ok()) {
            let c = crate::customers::load(&st.db, ctx, id).await?;
            (name, email) = (c.data.name, email.or(c.data.email));
        }
        let email = email.filter(|e| !e.trim().is_empty()).ok_or_else(|| AppError::field("email", "required"))?;
        input["email"] = json!(email);
        format!("{name}, {email}")
    };
    let due = s(input, "due_date").map(|d| format!(", by {d}")).unwrap_or_default();
    let message = s(input, "message").map(|m| format!(". Message: \"{m}\"")).unwrap_or_default();
    Ok(format!("Request document by email from {who}{due}: \"{}\"{message}", s(input, "title").unwrap_or_default()))
}

/// Files whose expiry is inside 60 days, for the automation event `file.expiring`.
pub async fn expiring_files(st: &AppState, ctx: &CompanyCtx) -> AppResult<std::collections::BTreeSet<Uuid>> {
    let today = crate::invoices::today();
    let rows = sqlx::query(
        "SELECT id, folder_id FROM files WHERE company_id = $1 AND deleted_at IS NULL AND reminded IS DISTINCT FROM 0 \
         AND expires_on IS NOT NULL AND expires_on <= $2 + 60",
    )
    .bind(ctx.id)
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    let tree = Tree::load(st, ctx, false).await?;
    let mut out = std::collections::BTreeSet::new();
    for r in rows {
        let folder: Option<Uuid> = r.get("folder_id");
        if tree.reaches(ctx, folder, false) {
            out.insert(r.get("id"));
        }
    }
    Ok(out)
}

/// One bell line: how many visible files expire within 60 days. Members who cannot see the folder get nothing.
pub async fn expiry_notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    // The role too: a cashier or an employee reaches no files.
    if !crate::access::Scope::In(Area::Files, &[]).allows_member(ctx.role, &ctx.limits, false) {
        return Ok(Vec::new());
    }
    let n = expiring_files(st, ctx).await?.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![json!({
        "code": "files_expiring", "n": n, "tone": "warn",
        "href": format!("/c/{}/files?tab=expiring", ctx.id),
    })])
}

async fn expiring_list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Viewer)?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let ids = expiring_files(&st, &ctx).await?;
    let all = load_all(&st, &ctx).await?;
    Ok(Json(all.iter().filter(|f| ids.contains(&f.id)).map(|f| file_json(&tree, &ctx, f)).collect()))
}

/// Emails owners and admins who reach Files, once per file and stage (60, 30, 7). The body is a count.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = crate::invoices::today();
    let stages = [60, 30, 7];
    let rows = sqlx::query(
        "SELECT id, company_id, (expires_on - $1)::int8 AS days_left, reminded FROM files \
         WHERE deleted_at IS NULL AND expires_on IS NOT NULL AND reminded IS DISTINCT FROM 0 AND expires_on <= $1 + 60",
    )
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    let mut due: HashMap<Uuid, Vec<(Uuid, i32)>> = HashMap::new();
    for r in &rows {
        if let Some(stage) = crate::people::due_stage(r.get("days_left"), &stages, r.get("reminded")) {
            due.entry(r.get("company_id")).or_default().push((r.get("id"), stage));
        }
    }
    let mut sent = 0;
    for (company, docs) in due {
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'files' IS DISTINCT FROM 'none')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let n = docs.len();
        let body = format!(
            "{n} file(s) expire soon or have expired. Open Fiscenvo → Files → Expiring to see which.\n\n{n} الملفات (الملف) ستنتهي صلاحيتها قريبًا أو انتهت صلاحيتها بالفعل. افتح Fiscenvo → الملفات → الملفات التي ستنتهي صلاحيتها لمعرفة أيها.{}",
            crate::mail::FOOTER
        );
        if to.is_empty() || !crate::mail::send_later(st, to, "Files expiring / الملفات التي تنتهي صلاحيتها".into(), body)
        {
            continue;
        }
        sent += 1;
        for (id, stage) in docs {
            sqlx::query("UPDATE files SET reminded = $2 WHERE id = $1").bind(id).bind(stage).execute(&st.db).await?;
        }
        crate::audit(&st.db, Some(company), None, "file.expiry_reminder", json!({ "files": n }), "").await;
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_counts_from_the_end_of_the_year() {
        let d = |s: &str| v::parse_date(s).unwrap();
        assert_eq!(keep_until(d("2026-01-02"), 5), d("2031-12-31"));
        assert_eq!(keep_until(d("2026-12-31"), 15), d("2041-12-31"));
    }

    #[test]
    fn types_come_from_the_bytes() {
        assert_eq!(sniff(b"%PDF-1.7 ...", "x.exe"), Some("application/pdf"));
        assert_eq!(sniff(b"hello,world\n1,2", "a.csv"), Some("text/csv"));
        assert_eq!(sniff(b"MZ\x90\x00", "a.txt"), None, "not UTF-8 text");
        assert_eq!(sniff(b"<html>", "a.html"), None);
        assert_eq!(sniff(b"PK\x03\x04junk", "a.docx"), None, "a zip without the Word part is not a Word file");
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            w.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut w, b"<w:document/>").unwrap();
            w.finish().unwrap();
        }
        let docx = buf.into_inner();
        assert_eq!(sniff(&docx, "Offer.DOCX"), Some(DOCX));
        assert_eq!(sniff(&docx, "offer.xlsx"), None, "the name must match the content");
        assert!(check_file(vec![b'a'; FILE_MAX + 1], "a.txt").is_err());
        assert_eq!(base_name("C:\\docs\\x.pdf"), "x.pdf");
    }

    fn folder(id: u128, parent: Option<u128>, d: FolderData) -> (Uuid, Folder) {
        let id = Uuid::from_u128(id);
        (
            id,
            Folder {
                id,
                parent_id: parent.map(Uuid::from_u128),
                data: d,
                deleted: false,
                updated_at: OffsetDateTime::UNIX_EPOCH,
            },
        )
    }

    #[test]
    fn retention_is_the_longest_up_the_tree_and_cycles_end() {
        let five = FolderData { retention_years: Some(5), ..Default::default() };
        let fifteen = FolderData { retention_years: Some(15), ..Default::default() };
        let tree = Tree(
            HashMap::from([
                folder(1, None, fifteen),
                folder(2, Some(1), five),
                folder(3, Some(4), FolderData::default()),
                folder(4, Some(3), FolderData::default()),
            ]),
            (12, None, Vec::new()),
        );
        assert_eq!(tree.retention(Some(Uuid::from_u128(2))), Some(15));
        assert_eq!(tree.retention(None), None);
        assert!(tree.chain(Some(Uuid::from_u128(3))).is_none(), "a cycle is cut off");
        assert!(tree.chain(Some(Uuid::from_u128(9))).is_none(), "an unknown folder is not reachable");
    }
}
