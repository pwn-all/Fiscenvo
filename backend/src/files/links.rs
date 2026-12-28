//! Public links of the files (docs/FILES.md "Links"): a file or a folder shared, a signature asked for, a
//! document requested from someone.
//!
//! Zero-knowledge like share links and portals (`sales.rs`, `portal.rs`): the page and its files are encrypted
//! with a random 256-bit key (AES-256-GCM, which the visitor's browser opens with WebCrypto) that exists in
//! plain form only in the link's URL fragment (`/f/{id}#{key}`) and, sealed with the company key, in
//! `file_links.key_enc`. The page proves it holds the key with `X-Link-Proof: b64u(SHA-256("fiscenvo-files:" ‖
//! key))`; only SHA-256 of the proof is stored. What arrives through a link (a signer's typed name, an
//! uploaded file) is encrypted by the browser with the same key, so the server cannot read it either; the
//! next member request that holds the company key ([`absorb`]) turns it into files.
//!
//! A signature here is a simple electronic signature (Federal Decree-Law No. 46 of 2021, Art. 1 and 18(1)):
//! the signer's typed name and acceptance, with the time, IP address and browser the server saw, and the
//! SHA-256 of the exact document. It is not a reliable or qualified electronic signature (Art. 19, 20) and
//! is not equal to a handwritten one (Art. 18(3)); docs/FILES.md lists what it fits.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::{FileData, LinkIn, RecordLink, Tree, VersionData};
use crate::access::Area;
use crate::auth::ReqMeta;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, rfc3339};

/// Uploads one request link takes.
const MAX_UPLOADS: i32 = 10;
/// Files a folder link holds (its files when it was made).
const FOLDER_FILES: usize = 50;
const FOLDER_BYTES: usize = 100 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct LinkData {
    pub sales: bool,
    /// Who it is for (a signer, the person asked for a document).
    pub name: Option<String>,
    pub email: Option<String>,
    /// What to upload (a request).
    pub title: Option<String>,
    pub message: Option<String>,
    /// Received files are linked to these records (a request).
    pub links: Vec<RecordLink>,
    /// The version sent for signature and its SHA-256.
    pub version_id: Option<Uuid>,
    pub hash: Option<String>,
    /// The signature's evidence, once a member's visit turned it into a signed copy.
    pub evidence: Option<Value>,
    pub requested_by: String,
    /// The link was emailed: reminders go by email too.
    pub notify: bool,
    /// A request's first upload became a file and automation rules heard of it (`request_fulfilled`, once).
    pub fulfilled: bool,
    /// A UAE PASS signature: the signer process UAE PASS created for it (`uaepass::start`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uaepass: Option<crate::uaepass::Process>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/files/links", get(list))
        .route("/api/companies/{cid}/files/links/{id}", delete(revoke))
        .route("/api/companies/{cid}/files/requests", post(request))
        .route("/api/companies/{cid}/files/{id}/share", post(share_file))
        .route("/api/companies/{cid}/files/{id}/signature", post(sign))
        .route("/api/companies/{cid}/files/folders/{id}/share", post(share_folder))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/file-links/{id}", get(public_view))
        .route("/api/file-links/{id}/items/{item}", get(public_item))
        .route("/api/file-links/{id}/accept", post(public_accept))
        .route("/api/file-links/{id}/uaepass", post(public_uaepass))
        .route("/api/file-links/{id}/upload", post(public_upload))
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

pub fn proof(key: &[u8; 32]) -> [u8; 32] {
    crypto::sha256(&[b"fiscenvo-files:".as_slice(), key].concat())
}

fn seal(key: &[u8; 32], aad: &str, plain: &[u8]) -> ([u8; 12], Vec<u8>) {
    let nonce: [u8; 12] = crypto::random_bytes();
    (nonce, crate::sales::seal_share(key, &nonce, aad.as_bytes(), plain))
}

/// AES-256-GCM as WebCrypto writes it (`ciphertext || tag`).
pub fn open(key: &[u8; 32], nonce: &[u8], aad: &str, blob: &[u8]) -> Option<Vec<u8>> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut buf = blob.to_vec();
    key.open_in_place(nonce, Aad::from(aad.as_bytes()), &mut buf).ok().map(|p| p.to_vec())
}

fn url(st: &AppState, id: Uuid, key: &[u8; 32]) -> String {
    format!("{}/f/{id}#{}", st.cfg.public_url.trim_end_matches('/'), crypto::b64u(key))
}

fn link_key(ctx: &CompanyCtx, id: Uuid, key_enc: &[u8]) -> AppResult<crypto::Secret32> {
    Ok(crypto::decrypt_key(&ctx.dek, format!("file_links-key:{id}").as_bytes(), key_enc)?)
}

// Argon2id through `auth::derive_keys`: bounded to the number of CPUs like logins.
async fn password_hash(st: &AppState, password: &str) -> AppResult<Vec<u8>> {
    let salt: [u8; 16] = crypto::random_bytes();
    let hash = crate::auth::derive_keys(st, password, &salt, st.cfg.kdf).await?.auth_hash;
    Ok([salt.as_slice(), &hash].concat())
}

async fn password_ok(st: &AppState, stored: &[u8], password: &str) -> AppResult<bool> {
    if stored.len() != 48 {
        return Ok(false);
    }
    Ok(crypto::ct_eq(
        &crate::auth::derive_keys(st, password, &stored[..16], st.cfg.kdf).await?.auth_hash,
        &stored[16..],
    ))
}

// ---------------------------------------------------------------------------
// Creating links
// ---------------------------------------------------------------------------

struct NewLink {
    id: Uuid,
    kind: &'static str,
    file_id: Option<Uuid>,
    folder_id: Option<Uuid>,
    recipient_id: Option<Uuid>,
    due_date: Option<time::Date>,
    days: u32,
    password: Option<String>,
    data: LinkData,
    page: Value,
    /// Files sent with the link: (item id, bytes).
    items: Vec<(Uuid, Vec<u8>)>,
}

fn version_changed() -> AppError {
    AppError::conflict("version_changed", "The file changed. Review the current version before requesting a signature")
}

async fn create(st: &AppState, ctx: &CompanyCtx, n: NewLink) -> AppResult<Value> {
    let id = n.id;
    let key = crypto::random_key();
    let has_password = n.password.is_some();
    let password = match n.password {
        Some(p) => Some(password_hash(st, &p).await?),
        None => None,
    };
    let page = serde_json::to_vec(&n.page).expect("page serialises");
    let (nonce, blob) = seal(&key, &format!("files-link:{id}"), &page);
    let expires = OffsetDateTime::now_utc() + Duration::days(n.days.into());
    let mut tx = ctx.begin(&st.db).await?;
    // Trash revokes links under the same lock. A new link must not appear
    // after its file or destination folder has already gone to the trash.
    if n.file_id.is_some() || n.folder_id.is_some() {
        let tree = Tree::locked(&mut tx, ctx, false).await?;
        if let Some(file) = n.file_id {
            let f = super::load_from(&mut *tx, ctx, &tree, file, true).await?;
            // Replaced since it was read (a UAE PASS process takes a while to start): that text is not asked for.
            if n.kind == "signature" && n.data.version_id != Some(f.version_id) {
                return Err(version_changed());
            }
        }
        if !tree.reaches(ctx, n.folder_id, true) {
            return Err(AppError::field("folder_id", "not_found"));
        }
    }
    sqlx::query(
        "INSERT INTO file_links (id, company_id, kind, file_id, folder_id, recipient_id, created_by, due_date, expires_at, \
         key_enc, proof_hash, password, nonce, blob, data) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(n.kind)
    .bind(n.file_id)
    .bind(n.folder_id)
    .bind(n.recipient_id)
    .bind(ctx.auth.user_id)
    .bind(n.due_date)
    .bind(expires)
    .bind(crypto::encrypt(&ctx.dek, format!("file_links-key:{id}").as_bytes(), key.as_ref()))
    .bind(crypto::sha256(&proof(&key)).as_slice())
    .bind(password)
    .bind(nonce.as_slice())
    .bind(blob)
    .bind(seal_doc(&ctx.dek, "file_links", id, &n.data))
    .execute(&mut *tx)
    .await?;
    for (item, bytes) in &n.items {
        let (nonce, blob) = seal(&key, &format!("files-link-item:{id}:{item}"), bytes);
        sqlx::query("INSERT INTO file_link_items (id, link_id, incoming, nonce, blob) VALUES ($1, $2, false, $3, $4)")
            .bind(item)
            .bind(id)
            .bind(nonce.as_slice())
            .bind(blob)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "file_link.created",
        json!({ "link_id": id, "kind": n.kind, "file_id": n.file_id, "folder_id": n.folder_id, "items": n.items.len(),
                "password": has_password }),
    )
    .await;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{LINKS_SQL} AND l.id = $2")))
        .bind(ctx.id)
        .bind(id)
        .fetch_one(&st.db)
        .await?;
    link_json(st, ctx, &row, true)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShareIn {
    days: Option<u32>,
    password: Option<String>,
}

fn check_share(req: &ShareIn) -> AppResult<(u32, Option<String>)> {
    let mut e = Errors::default();
    let days = req.days.unwrap_or(30);
    if !(1..=365).contains(&days) {
        e.add("days", "invalid");
    }
    let password = req.password.clone().filter(|p| !p.is_empty());
    if password.as_ref().is_some_and(|p| !(8..=200).contains(&p.chars().count())) {
        e.add("password", "too_short");
    }
    e.finish()?;
    Ok((days, password))
}

fn sent(item: Uuid, name: &str, mime: &str, size: usize) -> Value {
    json!({ "item": item, "name": name, "mime": mime, "size": size })
}

/// The name a download gets: the version's file name, else the file's.
fn download_name(f: &FileData, v: &VersionData) -> String {
    if v.filename.is_empty() { f.name.clone() } else { v.filename.clone() }
}

/// A short-lived snapshot, not a document folder. Only members with sales access
/// can see these links in Files, even if they can manage the root folder.
pub(crate) async fn sales_pdfs(
    st: &AppState,
    ctx: &CompanyCtx,
    company: &str,
    pdfs: Vec<(String, Vec<u8>)>,
) -> AppResult<String> {
    let mut items = Vec::new();
    let mut files = Vec::new();
    for (name, bytes) in pdfs {
        let item = Uuid::new_v4();
        files.push(sent(item, &name, "application/pdf", bytes.len()));
        items.push((item, bytes));
    }
    let page = json!({"v":1,"kind":"share","company":company,"name":company,"folder":items.len()>1,
        "files":files,"created_at":rfc3339(OffsetDateTime::now_utc())});
    let data = LinkData {
        sales: true,
        title: Some("WhatsApp".into()),
        requested_by: ctx.auth.name.clone(),
        ..Default::default()
    };
    let link = create(
        st,
        ctx,
        NewLink {
            id: Uuid::new_v4(),
            kind: "share",
            file_id: None,
            folder_id: None,
            recipient_id: None,
            due_date: None,
            days: 7,
            password: None,
            data,
            page,
            items,
        },
    )
    .await?;
    link["url"].as_str().map(str::to_owned).ok_or_else(AppError::not_found)
}

async fn share_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ShareIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let (days, password) = check_share(&req)?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = super::load(&st, &ctx, &tree, id, true).await?;
    let (_, mime, ver, bytes) = super::version_bytes(&st, &ctx, id, None).await?;
    let item = Uuid::new_v4();
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let name = download_name(&f.data, &ver);
    let page = json!({ "v": 1, "kind": "share", "company": company, "name": f.data.name,
                       "files": [sent(item, &name, &mime, bytes.len())], "created_at": rfc3339(OffsetDateTime::now_utc()) });
    let data = LinkData { requested_by: ctx.auth.name.clone(), ..Default::default() };
    let n = NewLink {
        id: Uuid::new_v4(),
        kind: "share",
        file_id: Some(id),
        folder_id: None,
        recipient_id: None,
        due_date: None,
        days,
        password,
        data,
        page,
        items: vec![(item, bytes)],
    };
    Ok(Json(create(&st, &ctx, n).await?))
}

/// A folder's files as they are now (not its subfolders), without those linked to an employee or an applicant:
/// a folder link's URL is shown to every member who may change the folder, People or not; such files are
/// shared one by one. shortcut: the link holds a copy made when it was created; files added later need a new
/// link (the server cannot re-encrypt without a member's visit).
async fn share_folder(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ShareIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let (days, password) = check_share(&req)?;
    let tree = Tree::load(&st, &ctx, false).await?;
    if !tree.reaches(&ctx, Some(id), true) {
        return Err(AppError::not_found());
    }
    let folder = tree.get(id).ok_or_else(AppError::not_found)?.data.name.clone();
    let files: Vec<super::Stored> = super::load_all(&st, &ctx)
        .await?
        .into_iter()
        .filter(|f| f.folder_id == Some(id) && !f.data.archived && !super::people_linked(&f.data.links))
        .collect();
    if files.is_empty() {
        return Err(AppError::conflict("folder_empty", "There are no files in this folder to share"));
    }
    if files.len() > FOLDER_FILES {
        return Err(AppError::conflict("too_many_files", "A folder link holds at most 50 files"));
    }
    let (mut listed, mut items, mut total) = (Vec::new(), Vec::new(), 0usize);
    for f in &files {
        let (_, mime, ver, bytes) = super::version_bytes(&st, &ctx, f.id, None).await?;
        total += bytes.len();
        if total > FOLDER_BYTES {
            return Err(AppError::conflict("too_large", "A folder link holds at most 100 MB"));
        }
        let item = Uuid::new_v4();
        listed.push(sent(item, &download_name(&f.data, &ver), &mime, bytes.len()));
        items.push((item, bytes));
    }
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let page = json!({ "v": 1, "kind": "share", "company": company, "name": folder, "folder": true, "files": listed,
                       "created_at": rfc3339(OffsetDateTime::now_utc()) });
    let data = LinkData { requested_by: ctx.auth.name.clone(), ..Default::default() };
    let n = NewLink {
        id: Uuid::new_v4(),
        kind: "share",
        file_id: None,
        folder_id: Some(id),
        recipient_id: None,
        due_date: None,
        days,
        password,
        data,
        page,
        items,
    };
    Ok(Json(create(&st, &ctx, n).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SignIn {
    version_id: Option<Uuid>,
    name: String,
    email: Option<String>,
    message: Option<String>,
    days: Option<u32>,
    /// Email the link to the signer.
    send: bool,
    /// `simple` (the typed acceptance) or `uaepass`. Existing links stay `simple`.
    method: Option<String>,
}

/// Asks an outside person to accept a PDF or an image: they read it, type their name and accept. A member's
/// next visit adds the signed copy (the audit trail, then the document) to the file's versions (`add_signed_in`).
async fn sign(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SignIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let name = req.name.trim().to_string();
    let email = req.email.as_deref().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty());
    let message = req.message.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    let days = req.days.unwrap_or(30);
    let mut e = Errors::default();
    e.text("name", &name, 1, 200);
    e.opt("email", &email, v::is_email, "invalid_email");
    e.opt_text("message", &message, 2000);
    if !(1..=365).contains(&days) {
        e.add("days", "invalid");
    }
    if req.send && email.is_none() {
        e.add("email", "required");
    }
    e.finish()?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let f = super::load(&st, &ctx, &tree, id, true).await?;
    let (vid, mime, ver, bytes) = super::version_bytes(&st, &ctx, id, None).await?;
    if req.version_id.is_some_and(|seen| seen != vid) {
        return Err(version_changed());
    }
    if !super::previewable(&mime) {
        return Err(AppError::conflict("file_type", "Only a PDF or an image can be signed"));
    }
    // The signed copy certifies that the document follows its audit trail page: one it could not embed fails here
    // (never parsed in this process: a crafted file would stop the server).
    if mime == "application/pdf" {
        let (slot, pdf) = (crate::pdf::ProbeSlot::take().await?, bytes.clone());
        if !tokio::task::spawn_blocking(move || crate::pdf::readable(&pdf, &slot)).await.unwrap_or(false) {
            return Err(AppError::conflict("file_type", "This PDF cannot be read; save it again as a PDF and retry"));
        }
    }
    // The preview, hash and both signing methods must refer to the very same immutable version.
    if req.version_id.is_none() {
        return Err(AppError::field("version_id", "required"));
    }
    let hash = crypto::hex(&crypto::sha256(&bytes));
    let item = Uuid::new_v4();
    let link_id = Uuid::new_v4();
    // UAE PASS signs PDFs: the signer process is created now, with the document, while the company key is at hand.
    let uaepass = req.method.as_deref() == Some("uaepass");
    if uaepass && mime != "application/pdf" {
        return Err(AppError::conflict("file_type", "UAE PASS signs PDF documents only"));
    }
    let process = if uaepass { Some(crate::uaepass::start(&st, &ctx, link_id, &bytes).await?) } else { None };
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let mut page = json!({ "v": 1, "kind": "signature", "company": company, "name": f.data.name, "signer": name,
                       "message": message, "sha256": hash, "files": [sent(item, &download_name(&f.data, &ver), &mime, bytes.len())] });
    if let Some((_, sign_url)) = &process {
        page["uaepass_url"] = json!(sign_url);
    }
    let data = LinkData {
        name: Some(name.clone()),
        email: email.clone(),
        message,
        version_id: Some(vid),
        hash: Some(hash),
        requested_by: ctx.auth.name.clone(),
        notify: req.send,
        uaepass: process.as_ref().map(|(p, _)| p.clone()),
        ..Default::default()
    };
    let n = NewLink {
        id: link_id,
        kind: "signature",
        file_id: Some(id),
        folder_id: None,
        recipient_id: None,
        due_date: None,
        days,
        password: None,
        data,
        page,
        items: vec![(item, bytes)],
    };
    let mut out = create(&st, &ctx, n).await?;
    if let Some((p, _)) = &process {
        sqlx::query(
            "UPDATE file_links SET sign_method = 'uaepass', uaepass_process = $3 WHERE id = $1 AND company_id = $2",
        )
        .bind(link_id)
        .bind(ctx.id)
        .bind(crate::uaepass::process_hash(&p.id))
        .execute(&st.db)
        .await?;
        out["method"] = json!("uaepass");
    }
    if let (true, Some(to)) = (req.send, email) {
        let (subject, body) = mail_sign(&company, &f.data.name, out["url"].as_str().unwrap_or_default());
        out["emailed"] = json!(send(&st, &ctx, to, subject, body).await?);
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RequestIn {
    pub title: String,
    pub message: Option<String>,
    pub due_date: Option<String>,
    /// Where the uploads go (none: the top level).
    pub folder_id: Option<Uuid>,
    /// Who is asked: a member, a contact, or a name (and an email address).
    pub member_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub name: Option<String>,
    pub email: Option<String>,
    /// Records the received files are linked to (a contact asked is linked anyway).
    pub links: Vec<LinkIn>,
    pub days: Option<u32>,
    /// Email the link (and the reminders).
    pub send: bool,
}

async fn request(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<RequestIn>) -> AppResult<Json<Value>> {
    Ok(Json(create_request(&st, &ctx, req).await?))
}

/// Asks someone for a document by a deadline: an upload link, emailed when asked to, shown in a member's bell.
pub async fn create_request(st: &AppState, ctx: &CompanyCtx, req: RequestIn) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let title = req.title.trim().to_string();
    let message = req.message.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    let days = req.days.unwrap_or(90);
    let due = req.due_date.as_deref().filter(|d| !d.is_empty());
    let mut e = Errors::default();
    e.text("title", &title, 1, 200);
    e.opt_text("message", &message, 2000);
    let due = match due.map(v::parse_date) {
        Some(None) => {
            e.add("due_date", "invalid_date");
            None
        }
        Some(Some(d)) if d < crate::invoices::today() => {
            e.add("due_date", "in_past");
            None
        }
        d => d.flatten(),
    };
    if !(1..=365).contains(&days) {
        e.add("days", "invalid");
    }
    let whom =
        [req.member_id.is_some(), req.customer_id.is_some(), req.name.as_deref().is_some_and(|n| !n.trim().is_empty())];
    if whom.iter().filter(|x| **x).count() != 1 {
        e.add("recipient", "required");
    }
    e.finish()?;
    let tree = Tree::load(st, ctx, false).await?;
    if !tree.reaches(ctx, req.folder_id, true) {
        return Err(AppError::field("folder_id", "not_found"));
    }
    let mut asked = req.links.clone();
    let (name, email) = if let Some(m) = req.member_id {
        let r = sqlx::query(
            "SELECT u.name, u.email FROM users u JOIN memberships m ON m.user_id = u.id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) AND u.id = $2",
        )
        .bind(ctx.id)
        .bind(m)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::field("member_id", "not_found"))?;
        (r.get::<String, _>("name"), Some(r.get::<String, _>("email")))
    } else if let Some(c) = req.customer_id {
        if !super::sees(ctx, Area::Sales, false) {
            return Err(crate::access::restricted());
        }
        asked.push(LinkIn { kind: "customer".into(), id: Some(c) });
        let c = match crate::customers::load(&st.db, ctx, c).await {
            Err(AppError::Api { code: "not_found", .. }) => return Err(AppError::field("customer_id", "not_found")),
            r => r?,
        };
        let email = req.email.clone().filter(|e| !e.trim().is_empty()).or(c.data.email);
        (c.data.name, email)
    } else {
        (req.name.clone().unwrap_or_default().trim().to_string(), req.email.clone())
    };
    let email = email.map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty());
    let mut e = Errors::default();
    e.text("name", &name, 1, 200);
    e.opt("email", &email, v::is_email, "invalid_email");
    if req.send && email.is_none() {
        e.add("email", "required");
    }
    e.finish()?;
    let links = super::resolve(st, ctx, &asked, &[]).await?;
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let page = json!({ "v": 1, "kind": "request", "company": company, "title": title, "message": message,
                       "recipient": name, "due_date": due.map(|d| d.to_string()), "max_files": MAX_UPLOADS });
    let data = LinkData {
        name: Some(name),
        email: email.clone(),
        title: Some(title.clone()),
        message,
        links,
        requested_by: ctx.auth.name.clone(),
        notify: req.send,
        ..Default::default()
    };
    let n = NewLink {
        id: Uuid::new_v4(),
        kind: "request",
        file_id: None,
        folder_id: req.folder_id,
        recipient_id: req.member_id,
        due_date: due,
        days,
        password: None,
        data,
        page,
        items: Vec::new(),
    };
    let mut out = create(st, ctx, n).await?;
    if let (true, Some(to)) = (req.send, email) {
        let (subject, body) = mail_request(&company, &title, due, out["url"].as_str().unwrap_or_default(), false);
        out["emailed"] = json!(send(st, ctx, to, subject, body).await?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Members' view of the links
// ---------------------------------------------------------------------------

const LINKS_SQL: &str = "SELECT l.id, l.kind, l.status, l.file_id, l.folder_id, l.recipient_id, l.due_date, l.expires_at, \
     l.revoked_at, l.done_at, l.uses, l.last_used_at, l.key_enc, l.data, l.created_at, l.password IS NOT NULL AS has_password, \
     f.folder_id AS file_folder, f.data AS file_data FROM file_links l LEFT JOIN files f ON f.id = l.file_id \
     WHERE l.company_id = $1";

/// The folder a link's file is in, or the folder it shares or uploads to.
fn target(r: &sqlx::postgres::PgRow) -> Option<Uuid> {
    if r.get::<Option<Uuid>, _>("file_id").is_some() { r.get("file_folder") } else { r.get("folder_id") }
}

fn for_me(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> bool {
    r.get::<Option<Uuid>, _>("recipient_id") == Some(ctx.auth.user_id)
}

/// Whether this member sees a link: that of a file or a folder they see, or a request into a folder they see
/// (or addressed to them); one linked to an employee or an applicant only through People, like the file.
fn visible(ctx: &CompanyCtx, tree: &Tree, r: &sqlx::postgres::PgRow, d: &LinkData) -> bool {
    if d.sales && ctx.need(Area::Sales, false).is_err() {
        return false;
    }
    match r.get::<Option<Uuid>, _>("file_id") {
        Some(file) => {
            let shown = r
                .get::<Option<Vec<u8>>, _>("file_data")
                .and_then(|d| open_doc::<FileData>(&ctx.dek, "files", file, &d).ok())
                .is_some_and(|d| super::shown(ctx, &d.links));
            tree.reaches(ctx, target(r), false) && shown
        }
        None => (tree.reaches(ctx, target(r), false) && super::shown(ctx, &d.links)) || for_me(ctx, r),
    }
}

/// A link as a member sees it. `url` (the bearer key: whoever holds it downloads, signs or uploads) only for
/// those who may change its file or folder (`can_write`) and for the member a request is addressed to.
fn link_json(st: &AppState, ctx: &CompanyCtx, r: &sqlx::postgres::PgRow, manages: bool) -> AppResult<Value> {
    let id: Uuid = r.get("id");
    let url = (manages || for_me(ctx, r))
        .then(|| link_key(ctx, id, &r.get::<Vec<u8>, _>("key_enc")).map(|k| url(st, id, &k)))
        .transpose()?;
    let d: LinkData = open_doc(&ctx.dek, "file_links", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    let links: Vec<&RecordLink> = d.links.iter().filter(|l| super::sees_link(ctx, &l.kind)).collect();
    let file_name = match r.get::<Option<Vec<u8>>, _>("file_data") {
        Some(b) => Some(open_doc::<FileData>(&ctx.dek, "files", r.get("file_id"), &b)?.name),
        None => None,
    };
    let expires: Option<OffsetDateTime> = r.get("expires_at");
    let at = |c: &str| r.get::<Option<OffsetDateTime>, _>(c).map(rfc3339);
    Ok(json!({
        "id": id, "kind": r.get::<String, _>("kind"), "status": r.get::<String, _>("status"), "url": url, "can_write": manages,
        "file_id": r.get::<Option<Uuid>, _>("file_id"), "folder_id": r.get::<Option<Uuid>, _>("folder_id"), "file_name": file_name,
        "recipient": d.name, "email": d.email, "title": d.title, "message": d.message, "links": links,
        "due_date": r.get::<Option<time::Date>, _>("due_date").map(|d| d.to_string()), "expires_at": at("expires_at"),
        "revoked": r.get::<Option<OffsetDateTime>, _>("revoked_at").is_some(),
        "expired": expires.is_some_and(|e| e <= OffsetDateTime::now_utc()), "uses": r.get::<i32, _>("uses"),
        "last_used_at": at("last_used_at"), "done_at": at("done_at"), "created_at": at("created_at"),
        "has_password": r.get::<bool, _>("has_password"), "evidence": d.evidence, "requested_by": d.requested_by,
        "for_me": for_me(ctx, r),
    }))
}

/// Links of one file or folder (its detail view).
pub async fn of_target(
    st: &AppState,
    ctx: &CompanyCtx,
    tree: &Tree,
    file: Option<Uuid>,
    folder: Option<Uuid>,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{LINKS_SQL} AND (l.file_id = $2 OR l.folder_id = $3) AND l.kind <> 'request' ORDER BY l.created_at DESC"
    )))
    .bind(ctx.id)
    .bind(file)
    .bind(folder)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| link_json(st, ctx, r, super::can_write(ctx, tree, target(r)))).collect()
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    absorb(&st, &ctx).await?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("{LINKS_SQL} ORDER BY l.created_at DESC")))
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut out = Vec::new();
    for r in &rows {
        let d: LinkData = open_doc(&ctx.dek, "file_links", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        if visible(&ctx, &tree, r, &d) {
            out.push(link_json(&st, &ctx, r, super::can_write(&ctx, &tree, target(r)))?);
        }
    }
    Ok(Json(out))
}

async fn revoke(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let tree = Tree::load(&st, &ctx, false).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{LINKS_SQL} AND l.id = $2")))
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let d: LinkData = open_doc(&ctx.dek, "file_links", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    if !visible(&ctx, &tree, &row, &d) {
        return Err(AppError::not_found());
    }
    // Revoking changes the folder's sharing: a member it is addressed to, or who only reads it, cannot.
    if !super::can_write(&ctx, &tree, target(&row)) {
        return Err(crate::access::restricted());
    }
    sqlx::query("UPDATE file_links SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL")
        .bind(id)
        .execute(&st.db)
        .await?;
    ctx.audit(&st.db, "file_link.revoked", json!({ "link_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Ends the open signature requests of a file: the links ended.
pub(super) async fn end_signatures(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, file: Uuid) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "UPDATE file_links SET revoked_at = now() WHERE company_id = $1 AND file_id = $2 AND kind = 'signature' \
         AND status = 'open' AND revoked_at IS NULL RETURNING id",
    )
    .bind(ctx.id)
    .bind(file)
    .fetch_all(tx)
    .await?)
}

/// The name of a signed copy says whose signature it bears: several signers of one version make a copy each.
fn signed_name(document: &str, signer: Option<&str>, with: &str) -> String {
    let stem = document.rsplit_once('.').map_or(document, |(s, _)| s);
    format!("{stem} (signed by {}{with}).pdf", signer.unwrap_or_default().replace(['/', '\\'], "-"))
}

// ---------------------------------------------------------------------------
// What arrived: signed copies and uploads (runs whenever a member's request holds the company key)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct Answer {
    typed_name: String,
    accepted: bool,
    /// SHA-256 of the document the signer's page showed, as their browser computed it.
    sha256: String,
}

/// Turns accepted signatures into signed copies and uploads into files. Each arrival is claimed in the
/// transaction that stores it, so two members opening the company at once do not both store it.
pub async fn absorb(st: &AppState, ctx: &CompanyCtx) -> AppResult<u64> {
    let rows = sqlx::query(
        "SELECT id, kind, sign_method, file_id, folder_id, key_enc, data, answer, answer_ip, answer_agent, done_at, \
         created_at FROM file_links l WHERE company_id = $1 AND ((kind = 'signature' AND status = 'accepted') \
         OR (kind = 'request' AND EXISTS (SELECT 1 FROM file_link_items i WHERE i.link_id = l.id AND i.incoming)))",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        // One link that cannot be stored (a database error, a key rotated meanwhile) waits for the next visit
        // instead of failing the request that found it.
        let one = async {
            let key = link_key(ctx, id, &r.get::<Vec<u8>, _>("key_enc"))?;
            let data: LinkData = open_doc(&ctx.dek, "file_links", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            if r.get::<String, _>("kind") == "signature" && r.get::<String, _>("sign_method") == "uaepass" {
                uaepass_copy(st, ctx, &r, data).await
            } else if r.get::<String, _>("kind") == "signature" {
                signed_copy(st, ctx, &r, &key, data).await
            } else {
                receive(st, ctx, id, r.get("folder_id"), &key, &data).await
            }
        };
        match Box::pin(one).await {
            Ok(k) => n += k,
            Err(e) => tracing::warn!("file link {id} not stored yet: {e:?}"),
        }
    }
    Ok(n)
}

// Creating the signed PDF can take time. Check the original again just before
// claiming the signature, under the same lock as deletion and new versions.
async fn live_original(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, file: Uuid) -> AppResult<bool> {
    let tree = Tree::locked(tx, ctx, false).await?;
    let folder: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT folder_id FROM files WHERE company_id=$1 AND id=$2 AND deleted_at IS NULL")
            .bind(ctx.id)
            .bind(file)
            .fetch_optional(tx)
            .await?;
    Ok(folder.is_some_and(|id| tree.live(id)))
}

async fn signed_copy(
    st: &AppState,
    ctx: &CompanyCtx,
    r: &sqlx::postgres::PgRow,
    key: &[u8; 32],
    mut data: LinkData,
) -> AppResult<u64> {
    let id: Uuid = r.get("id");
    let raw: Vec<u8> = r.get::<Option<Vec<u8>>, _>("answer").unwrap_or_default();
    let answer = (raw.len() > 12)
        .then(|| open(key, &raw[..12], &format!("files-link-answer:{id}"), &raw[12..]))
        .flatten()
        .and_then(|p| serde_json::from_slice::<Answer>(&p).ok())
        .filter(|a| {
            // The signer's page hashed what it showed: another document's acceptance is not this one's. A typed
            // name is one line, so it cannot add lines to the audit trail.
            a.accepted
                && !a.typed_name.trim().is_empty()
                && a.typed_name.chars().count() <= 200
                && !a.typed_name.chars().any(char::is_control)
                && data.hash.as_deref() == Some(a.sha256.as_str())
        });
    let Some(answer) = answer else {
        // Not what the signing page sends: the link opens for signing again.
        sqlx::query(
            "UPDATE file_links SET status = 'open', answer = NULL, answer_ip = NULL, answer_agent = NULL, done_at = NULL \
             WHERE id = $1 AND status = 'accepted'",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        ctx.audit(&st.db, "file.signature_invalid", json!({ "link_id": id })).await;
        return Ok(0);
    };
    let file: Uuid =
        r.get::<Option<Uuid>, _>("file_id").ok_or_else(|| AppError::internal("signature without a file"))?;
    let (of, mime, ver, bytes) = super::version_bytes(st, ctx, file, data.version_id).await?;
    let accepted: OffsetDateTime =
        r.get::<Option<OffsetDateTime>, _>("done_at").unwrap_or_else(OffsetDateTime::now_utc);
    let evidence = json!({
        "signer": data.name, "email": data.email, "typed_name": answer.typed_name.trim(), "accepted_at": rfc3339(accepted),
        "ip": r.get::<Option<String>, _>("answer_ip"), "user_agent": r.get::<Option<String>, _>("answer_agent"),
        "document": ver.filename, "version_id": of, "sha256": data.hash, "shown_sha256": answer.sha256,
        "requested_by": data.requested_by, "requested_at": rfc3339(r.get("created_at")), "link_id": id,
        "kind": "simple electronic signature (Federal Decree-Law No. 46 of 2021)",
    });
    let (en, ar) = audit_trail(&evidence);
    let cover = crate::pdf::Cover {
        title: format!("Signed copy · نسخة موقعة: {}", ver.filename),
        letter_en: en,
        letter_ar: ar,
        enclosures: vec![ver.filename.clone()],
    };
    let attachment = if mime == "application/pdf" {
        crate::pdf::Attachment::Pdf { name: ver.filename.clone(), bytes }
    } else {
        crate::pdf::Attachment::Image { name: ver.filename.clone(), mime, bytes }
    };
    let attachments = [attachment];
    let slot = crate::pdf::ProbeSlot::for_bundle(&attachments).await?;
    let pdf = tokio::task::spawn_blocking(move || crate::pdf::bundle(&cover, &attachments, slot.as_ref()))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)?;
    data.evidence = Some(evidence.clone());
    let mut tx = ctx.begin(&st.db).await?;
    if !live_original(&mut tx, ctx, file).await? {
        return Ok(0);
    }
    let claimed = sqlx::query(
        "UPDATE file_links SET status = 'signed', answer = NULL, answer_ip = NULL, answer_agent = NULL, data = $2 \
         WHERE id = $1 AND status = 'accepted'",
    )
    .bind(id)
    .bind(seal_doc(&ctx.dek, "file_links", id, &data))
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() == 0 {
        return Ok(0); // another member's visit stored it
    }
    let version = VersionData {
        filename: signed_name(&ver.filename, data.name.as_deref(), ""),
        uploaded_by: data.name.clone().unwrap_or_default(),
        signature: Some(evidence),
    };
    let vid = super::add_signed_in(&mut tx, ctx, file, of, &pdf, &version).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "file.signed", json!({ "file_id": file, "link_id": id, "version_id": vid })).await;
    Ok(1)
}

/// A UAE PASS signature the signer finished (`public_uaepass`): the signed PDF fetched from UAE PASS with the company's
/// client joins the file's versions (`add_signed_in`) once it is the document sent plus UAE PASS's signature
/// (`uaepass::signs`), and only then is the process deleted at UAE PASS. UAE PASS no longer holding it, or a
/// different document, opens the link for signing again.
async fn uaepass_copy(
    st: &AppState,
    ctx: &CompanyCtx,
    r: &sqlx::postgres::PgRow,
    mut data: LinkData,
) -> AppResult<u64> {
    let id: Uuid = r.get("id");
    let file: Uuid =
        r.get::<Option<Uuid>, _>("file_id").ok_or_else(|| AppError::internal("signature without a file"))?;
    let (of, _, ver, original) = super::version_bytes(st, ctx, file, data.version_id).await?;
    let process = data.uaepass.clone().unwrap_or_default();
    let fetched = crate::uaepass::fetch_signed(st, ctx, &process).await?;
    let (signed, found) = match fetched.and_then(|pdf| crate::uaepass::signs(&original, &pdf).map(|s| (pdf, s))) {
        Some(ok) => ok,
        None => {
            let reopened = sqlx::query(
                "UPDATE file_links SET status = 'open', done_at = NULL WHERE id = $1 AND status = 'accepted'",
            )
            .bind(id)
            .execute(&st.db)
            .await?;
            // Not reopened: another member's visit stored it meanwhile and deleted the process; nothing was invalid.
            if reopened.rows_affected() > 0 {
                ctx.audit(&st.db, "file.signature_invalid", json!({ "link_id": id, "method": "uaepass" })).await;
            }
            return Ok(0);
        }
    };
    let base = crate::uaepass::base_url(st, ctx).await?.unwrap_or_default();
    let mut evidence = crate::uaepass::evidence(&base, &process, &original, &signed, &found);
    let accepted: OffsetDateTime =
        r.get::<Option<OffsetDateTime>, _>("done_at").unwrap_or_else(OffsetDateTime::now_utc);
    evidence["signer"] = json!(data.name);
    evidence["signed_at"] = json!(rfc3339(accepted));
    evidence["document"] = json!(ver.filename);
    evidence["version_id"] = json!(of);
    evidence["requested_by"] = json!(data.requested_by);
    evidence["link_id"] = json!(id);
    data.evidence = Some(evidence.clone());
    let mut tx = ctx.begin(&st.db).await?;
    if !live_original(&mut tx, ctx, file).await? {
        return Ok(0);
    }
    let claimed =
        sqlx::query("UPDATE file_links SET status = 'signed', data = $2 WHERE id = $1 AND status = 'accepted'")
            .bind(id)
            .bind(seal_doc(&ctx.dek, "file_links", id, &data))
            .execute(&mut *tx)
            .await?;
    if claimed.rows_affected() == 0 {
        return Ok(0); // another member's visit stored it
    }
    let version = VersionData {
        filename: signed_name(&ver.filename, data.name.as_deref(), " with UAE PASS"),
        uploaded_by: data.name.clone().unwrap_or_default(),
        signature: Some(evidence),
    };
    let vid = super::add_signed_in(&mut tx, ctx, file, of, &signed, &version).await?;
    tx.commit().await?;
    crate::uaepass::delete_process(st, ctx, &process).await;
    ctx.audit(&st.db, "file.signed", json!({ "file_id": file, "link_id": id, "version_id": vid, "method": "uaepass" }))
        .await;
    Ok(1)
}

/// The audit trail page of a signed copy, in English and Arabic.
pub fn audit_trail(e: &Value) -> (String, String) {
    let s = |k: &str| e[k].as_str().unwrap_or("—").to_string();
    let en = format!(
        "Audit trail\n\
         Document: {}\nSHA-256 of the document sent for signature: {}\nSHA-256 the signer's browser computed: {}\n\
         Requested by {} on {}\nSigner (as named by the requester): {} {}\nName typed by the signer: {}\n\
         Accepted on {} (server time, UTC) from IP address {}\nBrowser: {}\nLink: {}\n\n\
         The signer opened a private link, read the document, typed their name and confirmed \"I have read and accept \
         this document\". This is a simple electronic signature under UAE Federal Decree-Law No. 46 of 2021 on \
         Electronic Transactions and Trust Services; it is not a reliable (advanced) or qualified electronic signature \
         and no trust service provider certified it. The pages after this one are the document exactly as it was sent.",
        s("document"),
        s("sha256"),
        s("shown_sha256"),
        s("requested_by"),
        s("requested_at"),
        s("signer"),
        e["email"].as_str().map(|m| format!("<{m}>")).unwrap_or_default(),
        s("typed_name"),
        s("accepted_at"),
        s("ip"),
        s("user_agent"),
        s("link_id"),
    );
    let ar = format!(
        "سجل التدقيق\n\
         المستند: {}\nبصمة SHA-256 للمستند المرسل للتوقيع: {}\nبصمة SHA-256 التي حسبها متصفح الموقِّع: {}\n\
         طلبه {} بتاريخ {}\nالموقِّع (كما سمّاه مقدم الطلب): {}\nالاسم الذي كتبه الموقِّع: {}\n\
         تم القبول بتاريخ {} (توقيت الخادم UTC) من عنوان IP {}\n\n\
         فتح الموقِّع رابطًا خاصًا وقرأ المستند وكتب اسمه وأكد «لقد قرأت هذا المستند وأوافق عليه». هذا توقيع إلكتروني بسيط \
         وفق المرسوم بقانون اتحادي رقم 46 لسنة 2021 بشأن المعاملات الإلكترونية وخدمات الثقة، وليس توقيعًا إلكترونيًا موثوقًا \
         أو معتمدًا، ولم يصادق عليه أي مزود لخدمات الثقة. الصفحات التالية هي المستند كما أُرسل تمامًا.",
        s("document"),
        s("sha256"),
        s("shown_sha256"),
        s("requested_by"),
        s("requested_at"),
        s("signer"),
        s("typed_name"),
        s("accepted_at"),
        s("ip"),
    );
    (en, ar)
}

/// Uploads to a request become files in its folder, linked to the request's records. When the folder went to
/// the trash they go to the top level, unless access or retention would change. In that case the
/// incoming upload stays on the link until the folder is restored.
async fn receive(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    folder: Option<Uuid>,
    key: &[u8; 32],
    data: &LinkData,
) -> AppResult<u64> {
    let items: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM file_link_items WHERE link_id = $1 AND incoming ORDER BY created_at, id")
            .bind(id)
            .fetch_all(&st.db)
            .await?;
    let mut n = 0;
    for item in items {
        // Read and scanned before anything is locked (the scanner may take half a minute): an upload never changes.
        let Some(r) = sqlx::query("SELECT nonce, blob FROM file_link_items WHERE id = $1")
            .bind(item)
            .fetch_optional(&st.db)
            .await?
        else {
            continue; // another member's visit took it
        };
        let plain =
            open(key, &r.get::<Vec<u8>, _>("nonce"), &format!("files-link-upload:{id}"), &r.get::<Vec<u8>, _>("blob"));
        let parsed = plain.and_then(|p| {
            let cut = p.iter().position(|b| *b == b'\n')?;
            let head: Value = serde_json::from_slice(&p[..cut]).ok()?;
            let name = super::base_name(head["name"].as_str()?);
            super::check_file(p[cut + 1..].to_vec(), &name).ok().map(|(bytes, mime)| (name, bytes, mime))
        });
        // An outsider's PDF with scripts or attachments, or a file the malware scanner flags, is refused like on the
        // careers and supplier portals (the file was encrypted in the sender's browser: it is checked only now).
        let parsed = parsed.filter(|(name, bytes, mime)| {
            !name.is_empty() && !(*mime == "application/pdf" && crate::recruit::pdf_active(bytes))
        });
        let clean = match &parsed {
            Some((_, bytes, _)) => super::scan::malware(st, bytes).await?.is_none(),
            None => false,
        };
        let mut tx = ctx.begin(&st.db).await?;
        // The hierarchy lock before the link's row, as trash takes them (it revokes the folder's links), so the
        // destination checked below is the tree the file goes into.
        let tree = Tree::locked(&mut tx, ctx, true).await?;
        // Serialize acceptance with other uploads and visits. A receipt means we retained a file.
        let Some(enc) =
            sqlx::query_scalar::<_, Vec<u8>>("SELECT data FROM file_links WHERE id=$1 AND company_id=$2 FOR UPDATE")
                .bind(id)
                .bind(ctx.id)
                .fetch_optional(&mut *tx)
                .await?
        else {
            break;
        };
        let mut current: LinkData = open_doc(&ctx.dek, "file_links", id, &enc)?;
        let gone = sqlx::query("DELETE FROM file_link_items WHERE id = $1").bind(item).execute(&mut *tx).await?;
        if gone.rows_affected() == 0 {
            continue; // another member's visit took it
        }
        let Some((name, bytes, mime)) = parsed.filter(|_| clean) else {
            if !current.fulfilled {
                // A failed batch must not exhaust the link. This also reopens older requests
                // provisionally marked received while the uploads awaited a member's visit.
                sqlx::query(
                    "UPDATE file_links SET status='open',done_at=NULL,uses=0 WHERE id=$1 AND \
                   NOT EXISTS(SELECT 1 FROM file_link_items WHERE link_id=$1 AND incoming)",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            ctx.audit(&st.db, "file.request_upload_refused", json!({ "link_id": id })).await;
            continue;
        };
        let by = format!("{} (upload link)", data.name.as_deref().unwrap_or_default());
        let file = FileData {
            name: name.clone(),
            tags: Vec::new(),
            description: data.title.clone(),
            date: None,
            links: data.links.clone(),
            archived: false,
            uploaded_by: by.clone(),
            custom_fields: Default::default(),
        };
        let version = VersionData { filename: name, uploaded_by: by, signature: None };
        // Rolling back leaves the incoming item on the link until the protected folder is restored.
        let folder = if tree.live(folder) {
            folder
        } else if tree.retention(folder).is_some()
            || tree.chain(folder).is_none_or(|c| c.iter().any(|f| f.data.area.is_some() || !f.data.members.is_empty()))
        {
            break;
        } else {
            None
        };
        let fid = super::insert_in(&mut tx, ctx, folder, &file, &bytes, mime, &version).await?;
        let first = !current.fulfilled;
        if first {
            current.fulfilled = true;
            sqlx::query("UPDATE file_links SET status='received', done_at=now(), data=$2 WHERE id=$1")
                .bind(id)
                .bind(seal_doc(&ctx.dek, "file_links", id, &current))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if first {
            crate::rules::emit(st, ctx.id, "file", fid, "request_fulfilled", &[], &[]).await;
        }
        ctx.audit(&st.db, "file.received", json!({ "link_id": id, "file_id": fid, "mime": mime })).await;
        n += 1;
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// Email, reminders and the bell
// ---------------------------------------------------------------------------

/// Through the company's mail server (or the instance's); `false` when there is none.
async fn send(st: &AppState, ctx: &CompanyCtx, to: String, subject: String, body: String) -> AppResult<bool> {
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    let mailer = crate::smtp::mailer(st, ctx).await?;
    let body = format!("{body}{}", crate::mail::FOOTER);
    let letter = crate::mail::Outgoing::from_company(ctx, &ctx.profile(&st.db).await?, to, subject, body);
    Ok(crate::mail::send_later_full(mailer, letter))
}

fn mail_sign(company: &str, doc: &str, url: &str) -> (String, String) {
    (
        format!("{company} asks you to sign {doc} / {company} يطلب توقيعكم على {doc}"),
        format!(
            "{company} asks you to read and accept \"{doc}\". Open the document, type your name and accept: {url}\n\n\
             يطلب منكم {company} قراءة «{doc}» والموافقة عليه. افتحوا المستند واكتبوا اسمكم ووافقوا: {url}\n\n\
             Keep this link to yourself. / يرجى عدم مشاركة هذا الرابط."
        ),
    )
}

fn mail_request(company: &str, title: &str, due: Option<time::Date>, url: &str, reminder: bool) -> (String, String) {
    let (tag_en, tag_ar) = if reminder { ("Reminder: ", "تذكير: ") } else { ("", "") };
    let by_en = due.map(|d| format!(" by {d}")).unwrap_or_default();
    let by_ar = due.map(|d| format!(" قبل {d}")).unwrap_or_default();
    (
        format!("{tag_en}{company} asks you for {title} / {tag_ar}{company} يطلب منكم {title}"),
        format!(
            "{tag_en}{company} asks you to upload: {title}{by_en}.\nUpload it here (PDF, photo, Word, Excel, PowerPoint, CSV or text, \
             up to 5 MB each): {url}\n\n\
             {tag_ar}يطلب منكم {company} رفع: {title}{by_ar}.\nارفعوه هنا (PDF أو صورة أو Word أو Excel أو PowerPoint أو CSV أو نص، حتى 5 ميغابايت لكل ملف): {url}\n\n\
             Keep this link to yourself. / يرجى عدم مشاركة هذا الرابط."
        ),
    )
}

/// Emails a reminder for requests due within two days (or overdue) that nobody answered, at most every three
/// days, to people who were emailed the link.
pub async fn remind(st: &AppState, ctx: &CompanyCtx) -> AppResult<u64> {
    let today = crate::invoices::today();
    let rows = sqlx::query(
        "SELECT l.id, l.key_enc, l.data, l.due_date, l.recipient_id FROM file_links l \
         WHERE l.company_id = $1 AND l.kind = 'request' AND l.status = 'open' \
         AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at > now()) AND l.due_date <= $2 \
         AND (l.reminded_at IS NULL OR l.reminded_at < now() - interval '3 days')",
    )
    .bind(ctx.id)
    .bind(today + Duration::days(2))
    .fetch_all(&st.db)
    .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let mut n = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        let d: LinkData = open_doc(&ctx.dek, "file_links", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        if !d.notify {
            continue;
        }
        // A member asked is written to while they are one, whatever address the link keeps.
        let to = match r.get::<Option<Uuid>, _>("recipient_id") {
            Some(member) => crate::mail::member_email(&st.db, ctx.id, member).await?,
            None => d.email.clone(),
        };
        let Some(to) = to else { continue };
        let key = link_key(ctx, id, &r.get::<Vec<u8>, _>("key_enc"))?;
        let title = d.title.unwrap_or_default();
        let (subject, body) = mail_request(&company, &title, r.get("due_date"), &url(st, id, &key), true);
        if !send(st, ctx, to, subject, body).await? {
            return Ok(n); // no mail server: nothing to send, nothing to mark
        }
        sqlx::query("UPDATE file_links SET reminded_at = now() WHERE id = $1").bind(id).execute(&st.db).await?;
        ctx.audit(&st.db, "file_link.reminded", json!({ "link_id": id })).await;
        n += 1;
    }
    Ok(n)
}

/// The bell (crm.rs `notifications`): each open request addressed to this member, with its upload link; and,
/// for the member who sent them, overdue requests and the links answered in the last 7 days.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let today = crate::invoices::today();
    let mut out = Vec::new();
    let mine = sqlx::query(
        "SELECT id, key_enc, data, due_date, created_at FROM file_links WHERE company_id = $1 AND kind = 'request' \
         AND recipient_id = $2 AND status = 'open' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()) \
         ORDER BY due_date NULLS LAST, created_at",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_all(&st.db)
    .await?;
    for r in mine {
        let id: Uuid = r.get("id");
        let d: LinkData = open_doc(&ctx.dek, "file_links", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let due: Option<time::Date> = r.get("due_date");
        let date = due.unwrap_or_else(|| r.get::<OffsetDateTime, _>("created_at").date());
        let key = link_key(ctx, id, &r.get::<Vec<u8>, _>("key_enc"))?;
        out.push(json!({
            "code": if due.is_some() { "file_request_due" } else { "file_request" }, "date": date.to_string(),
            "title": d.title, "href": url(st, id, &key), "key": format!("file_request:{id}"),
            "tone": if due.is_some_and(|d| d < today) { "danger" } else { "warn" },
        }));
    }
    if !super::sees(ctx, Area::Files, false) {
        return Ok(out);
    }
    let href = format!("/c/{}/files?tab=requests", ctx.id);
    let (n, oldest): (i64, Option<time::Date>) = sqlx::query_as(
        "SELECT count(*), min(due_date) FROM file_links WHERE company_id = $1 AND created_by = $2 AND kind = 'request' \
         AND status = 'open' AND revoked_at IS NULL AND due_date < $3",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(today)
    .fetch_one(&st.db)
    .await?;
    if let Some(d) = oldest.filter(|_| n > 0) {
        out.push(
            json!({ "code": "file_requests_overdue", "date": d.to_string(), "n": n, "href": href, "tone": "danger",
                         "key": format!("file_requests_overdue:{d}:{n}") }),
        );
    }
    let (n, last): (i64, Option<OffsetDateTime>) = sqlx::query_as(
        "SELECT count(*), max(done_at) FROM file_links WHERE company_id = $1 AND created_by = $2 \
         AND kind IN ('request', 'signature') AND status <> 'open' AND done_at > now() - interval '7 days'",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    if let Some(at) = last.filter(|_| n > 0) {
        out.push(
            json!({ "code": "file_links_answered", "date": at.date().to_string(), "n": n, "href": href, "tone": "info",
                         "key": format!("file_links_answered:{}:{n}", rfc3339(at)) }),
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Public endpoints (the visitor's browser)
// ---------------------------------------------------------------------------

fn private(body: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store"), (header::HeaderName::from_static("x-robots-tag"), "noindex")], Json(body))
        .into_response()
}

/// The link behind a public request, once the page proved it holds the key (and gave the password, if any).
/// Unknown ids and wrong proofs answer alike (404); revoked or expired links answer 410.
async fn authorize(st: &AppState, meta: &ReqMeta, headers: &HeaderMap, id: Uuid) -> AppResult<sqlx::postgres::PgRow> {
    st.guard.hit(&format!("file-link:{}", meta.network()), 300, 3600).await?;
    let proof = headers
        .get("x-link-proof")
        .and_then(|h| h.to_str().ok())
        .and_then(crypto::b64u_decode)
        .ok_or_else(AppError::not_found)?;
    let r = sqlx::query(
        "SELECT id, company_id, kind, status, file_id, proof_hash, password, nonce, blob, due_date, expires_at, revoked_at, \
         done_at, uses FROM file_links WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    if !crypto::ct_eq(&crypto::sha256(&proof), &r.get::<Vec<u8>, _>("proof_hash")) {
        return Err(AppError::not_found());
    }
    let expired = r.get::<Option<OffsetDateTime>, _>("expires_at").is_some_and(|e| e <= OffsetDateTime::now_utc());
    if expired || r.get::<Option<OffsetDateTime>, _>("revoked_at").is_some() {
        return Err(AppError::new(StatusCode::GONE, "link_gone", "This link has expired or was revoked"));
    }
    if let Some(stored) = r.get::<Option<Vec<u8>>, _>("password") {
        let given = headers.get("x-link-password").and_then(|h| h.to_str().ok()).unwrap_or_default();
        if given.is_empty() {
            return Err(AppError::unauthorized("password_required"));
        }
        // Per network and link: guessing is slow, and a stranger on one network cannot lock the recipient out. The page sends
        // the password with every file it fetches, so a right one clears the count.
        let tries = format!("file-link-pw:{}:{id}", meta.network());
        st.guard.hit(&tries, 10, 3600).await?;
        // Many networks together: slow as well.
        let all = format!("file-link-pw:{id}");
        st.guard.hit(&all, 200, 86_400).await?;
        if given.chars().count() > 200 || !password_ok(st, &stored, given).await? {
            return Err(AppError::unauthorized("wrong_password"));
        }
        st.guard.reset(&tries).await;
        st.guard.reset(&all).await;
    }
    Ok(r)
}

async fn public_view(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    Ok(private(json!({
        "kind": r.get::<String, _>("kind"), "status": r.get::<String, _>("status"),
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")), "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
        "expires_at": r.get::<Option<OffsetDateTime>, _>("expires_at").map(rfc3339),
        "done_at": r.get::<Option<OffsetDateTime>, _>("done_at").map(rfc3339), "uploads": r.get::<i32, _>("uses"),
    })))
}

/// A file sent with the link (counted as a download).
async fn public_item(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path((id, item)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    authorize(&st, &meta, &headers, id).await?;
    let r = sqlx::query("SELECT nonce, blob FROM file_link_items WHERE id = $1 AND link_id = $2 AND NOT incoming")
        .bind(item)
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    sqlx::query("UPDATE file_links SET uses = uses + 1, last_used_at = now() WHERE id = $1 AND kind <> 'request'")
        .bind(id)
        .execute(&st.db)
        .await?;
    Ok(private(json!({
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")), "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
    })))
}

/// What a visitor's browser sends: AES-256-GCM with the link key.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Sealed {
    nonce: String,
    data: String,
}

impl Sealed {
    fn bytes(&self, max: usize) -> AppResult<(Vec<u8>, Vec<u8>)> {
        let nonce = crypto::b64u_decode(&self.nonce).filter(|n| n.len() == 12);
        let data = crypto::b64u_decode(&self.data).filter(|d| d.len() > 16 && d.len() <= max);
        match (nonce, data) {
            (Some(n), Some(d)) => Ok((n, d)),
            (None, _) => Err(AppError::field("nonce", "invalid")),
            _ => Err(AppError::field("data", "invalid")),
        }
    }
}

/// The signer accepts. The server records when, from which address and browser; their typed name arrives
/// encrypted. Once only.
async fn public_accept(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Input(req): Input<Sealed>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    if r.get::<String, _>("kind") != "signature" {
        return Err(AppError::not_found());
    }
    let (nonce, data) = req.bytes(4096)?;
    let agent: String = meta.user_agent.chars().take(300).collect();
    let done = sqlx::query(
        "UPDATE file_links SET status = 'accepted', done_at = now(), answer = $2, answer_ip = $3, answer_agent = $4 \
         WHERE id = $1 AND status = 'open' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()) \
         RETURNING done_at",
    )
    .bind(id)
    .bind([nonce, data].concat())
    .bind(&meta.ip)
    .bind(agent)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::conflict("already_signed", "This document was already accepted"))?;
    let company: Uuid = r.get("company_id");
    let file: Option<Uuid> = r.get("file_id");
    crate::audit(
        &st.db,
        Some(company),
        None,
        "file.signature_accepted",
        json!({ "link_id": id, "file_id": file }),
        &meta.ip,
    )
    .await;
    Ok(private(json!({ "status": "accepted", "done_at": rfc3339(done.get("done_at")) })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UaepassBack {
    status: String,
    signer_process_id: String,
}

/// The signer is back from UAE PASS (`finish_callback_url` is the link's page, with `status` and `signer_process_id`):
/// for this link's own process, `finished` marks it signed, to be fetched at a member's next visit (the signed PDF is
/// UAE PASS's to hand over, with the company's client). Any other status changes nothing: the page shows it.
async fn public_uaepass(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Input(req): Input<UaepassBack>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    let hash: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT uaepass_process FROM file_links WHERE id = $1 AND sign_method = 'uaepass'")
            .bind(id)
            .fetch_optional(&st.db)
            .await?
            .flatten();
    let ours = hash.is_some_and(|h| {
        req.signer_process_id.len() <= 100 && crypto::ct_eq(&h, &crate::uaepass::process_hash(&req.signer_process_id))
    });
    if r.get::<String, _>("kind") != "signature" || !ours {
        return Err(AppError::not_found());
    }
    if !["finished", "failed", "failed_documents", "canceled"].contains(&req.status.as_str()) {
        return Err(AppError::field("status", "invalid"));
    }
    if req.status != "finished" {
        return Ok(private(json!({ "status": req.status })));
    }
    let agent: String = meta.user_agent.chars().take(300).collect();
    let done = sqlx::query(
        "UPDATE file_links SET status = 'accepted', done_at = now(), answer_ip = $2, answer_agent = $3 \
         WHERE id = $1 AND status = 'open' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()) \
         RETURNING done_at",
    )
    .bind(id)
    .bind(&meta.ip)
    .bind(agent)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::conflict("already_signed", "This document was already signed"))?;
    crate::audit(
        &st.db,
        Some(r.get("company_id")),
        None,
        "file.signature_accepted",
        json!({ "link_id": id, "file_id": r.get::<Option<Uuid>, _>("file_id"), "method": "uaepass" }),
        &meta.ip,
    )
    .await;
    Ok(private(json!({ "status": "accepted", "done_at": rfc3339(done.get("done_at")) })))
}

/// One file for a request, encrypted by the uploader's browser (`{"name": …}\n` then the bytes). Up to 10.
async fn public_upload(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Input(req): Input<Sealed>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    if r.get::<String, _>("kind") != "request" {
        return Err(AppError::not_found());
    }
    st.guard.hit(&format!("file-link-upload:{}", meta.network()), 60, 3600).await?;
    let (nonce, data) = req.bytes(super::FILE_MAX + 1024)?;
    let mut tx = crate::db::begin(&st.db).await?;
    let uses: i32 = sqlx::query_scalar(
        "UPDATE file_links SET uses = uses + 1, last_used_at = now() \
         WHERE id = $1 AND uses < $2 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()) RETURNING uses",
    )
    .bind(id)
    .bind(MAX_UPLOADS)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("too_many_uploads", "This link takes no more files"))?;
    sqlx::query("INSERT INTO file_link_items (id, link_id, incoming, nonce, blob) VALUES ($1, $2, true, $3, $4)")
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(nonce)
        .bind(data)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::audit(&st.db, Some(r.get("company_id")), None, "file.request_uploaded", json!({ "link_id": id }), &meta.ip)
        .await;
    Ok(private(json!({ "uploads": uses })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_encryption_round_trips_and_binds_the_link() {
        let key = crypto::random_key();
        let (nonce, blob) = seal(&key, "files-link-upload:a", b"{\"name\":\"x.pdf\"}\n%PDF-");
        assert_eq!(open(&key, &nonce, "files-link-upload:a", &blob).unwrap(), b"{\"name\":\"x.pdf\"}\n%PDF-");
        assert!(open(&key, &nonce, "files-link-upload:b", &blob).is_none(), "another link's upload does not open");
        assert_ne!(proof(&key), crypto::sha256(key.as_ref()), "the proof is not the key's plain hash");
    }

    #[test]
    fn the_audit_trail_names_the_law_and_does_not_claim_more() {
        let e = json!({ "document": "nda.pdf", "typed_name": "Omar Haddad", "ip": "203.0.113.7", "sha256": "ab" });
        let (en, ar) = audit_trail(&e);
        assert!(en.contains("Omar Haddad") && en.contains("203.0.113.7") && en.contains("No. 46 of 2021"));
        assert!(en.contains("not a reliable (advanced) or qualified electronic signature"));
        assert!(ar.contains("Omar Haddad") && ar.contains("46 لسنة 2021"));
    }
}
