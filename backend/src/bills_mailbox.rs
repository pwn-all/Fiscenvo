//! Email-to-bill (docs/PURCHASING.md "Bills by email", B091): a company mailbox whose new messages land in the
//! purchases inbox. PDF and image attachments go to the document inbox, e-invoice XML (UBL, PINT AE) to the incoming
//! e-invoices as a copy received by email (`source` "email": under the mandate an e-invoice is delivered through the
//! accredited providers, not by email). Who sent it is kept with it.
//!
//! The mailbox is read over IMAP with TLS (the outreach client, `outreach::imap_fetch`) while a member's request holds
//! the company key: the automation run (`registry::automate`) or "Check now". Its sign-in is sealed with the company
//! key in `companies.bills_imap_enc` and set by owners and admins in a browser session only (Settings → Email server).
//! Each message is read once: a UID checkpoint per folder (`bills_mailbox_state`), and its Message-ID (hashed with
//! the company id, `bills_mailbox_seen`) claimed in the transaction that stores what it brought, so a copy of the same
//! message, two runs at once, or a mailbox whose UIDs were reset add nothing. An allow-list of senders (addresses or
//! `@domains`) ignores other senders; a PDF with active content (JavaScript, launch actions, embedded files:
//! `recruit::pdf_active`) is refused; files above their size limit and other types are skipped. Each refusal is in
//! the run's result and the audit trail (reason codes only).

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::outreach::{self, MailboxSettings};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto};

const AAD: &str = "companies-bills-imap";
/// Messages read per run: the automation request stays short; the rest come next time.
const PER_RUN: usize = 20;
/// A PDF or image, as an upload to the document inbox; an XML as any incoming e-invoice.
const FILE_MAX: usize = 5 * 1024 * 1024;
const XML_MAX: usize = 2 * 1024 * 1024;
const SENDERS_MAX: usize = 50;
/// Attachments taken from one message; the rest are counted as ignored (a message cannot flood the inbox).
const PARTS_MAX: usize = 10;

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "companies.bills_imap_enc",
    aad: AAD,
    select: "SELECT id, bills_imap_enc AS data FROM companies WHERE id = $1 AND bills_imap_enc IS NOT NULL",
    update: "UPDATE companies SET bills_imap_enc = $2 WHERE id = $1",
}];

/// The mailbox and whose mail it takes.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Settings {
    #[serde(flatten)]
    pub imap: MailboxSettings,
    /// Addresses (`billing@supplier.ae`) or domains (`@supplier.ae`) whose mail is read; empty: everyone's.
    pub senders: Vec<String>,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/smtp/bills-mailbox", get(read).put(save).delete(remove))
        .route("/api/companies/{cid}/smtp/bills-mailbox/test", post(test))
        .route("/api/companies/{cid}/inbound/mailbox/fetch", post(fetch_now))
}

fn session_only(ctx: &CompanyCtx) -> AppResult<()> {
    if ctx.auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Settings>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT bills_imap_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, AAD, ctx.id, &d)).transpose()
}

async fn state(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let r = sqlx::query("SELECT checked_at, last_result FROM bills_mailbox_state WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    Ok(r.map_or(Value::Null, |r| {
        json!({ "checked_at": r.get::<Option<time::OffsetDateTime>, _>("checked_at").map(crate::rfc3339),
                "last_result": r.get::<Option<Value>, _>("last_result") })
    }))
}

async fn out(st: &AppState, ctx: &CompanyCtx, s: Option<&Settings>) -> AppResult<Value> {
    Ok(match s {
        None => json!({ "configured": false }),
        Some(s) => json!({
            "configured": true, "host": s.imap.host, "port": s.imap.port, "username": s.imap.username,
            "folder": s.imap.folder, "has_password": s.imap.password.is_some(), "senders": s.senders,
            "state": state(st, ctx).await?,
        }),
    })
}

async fn read(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let s = load(&st, &ctx).await?;
    Ok(Json(out(&st, &ctx, s.as_ref()).await?))
}

/// An allow-list entry: an address, or a domain written `@domain`.
fn sender_ok(s: &str) -> bool {
    match s.strip_prefix('@') {
        Some(domain) => crate::smtp::is_host(domain),
        None => v::is_email(s),
    }
}

/// Whether `from` may send bills: anyone without an allow-list.
fn allowed(senders: &[String], from: &str) -> bool {
    let from = from.trim().to_ascii_lowercase();
    senders.is_empty()
        || senders.iter().any(|s| match s.strip_prefix('@') {
            Some(domain) => from.rsplit_once('@').is_some_and(|(_, d)| d == domain),
            None => *s == from,
        })
}

fn busy() -> AppError {
    AppError::conflict("mailbox_busy", "The bills mailbox is in use. Try again shortly.")
}

async fn save(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<Settings>) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let lease = crate::try_lock(&st.db, &format!("bills-mailbox:{}", ctx.id)).await?.ok_or_else(busy)?;
    let result = save_locked(st, ctx, req, &lease).await;
    lease.release().await;
    result
}

async fn save_locked(st: AppState, ctx: CompanyCtx, req: Settings, lease: &crate::Lease) -> AppResult<Json<Value>> {
    let current = load(&st, &ctx).await?;
    let m = req.imap;
    let host = m.host.trim().trim_end_matches('.').to_ascii_lowercase();
    let username = m.username.trim().to_string();
    let folder = if m.folder.trim().is_empty() { "INBOX".to_string() } else { m.folder.trim().to_string() };
    let port = if m.port == 0 { 993 } else { m.port };
    // Kept only for the same server and login: never sent to a server it was not entered for.
    let password = match m.password.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => Some(p.to_string()),
        None => current
            .as_ref()
            .filter(|c| c.imap.host == host && c.imap.username == username)
            .and_then(|c| c.imap.password.clone()),
    };
    let mut senders: Vec<String> =
        req.senders.iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
    senders.sort();
    senders.dedup();
    let mut e = Errors::default();
    if !crate::smtp::is_host(&host) {
        e.add("host", "invalid");
    }
    if !(port == 993 || (st.cfg.allow_insecure_smtp && port > 0)) {
        e.add("port", "invalid");
    }
    e.text("username", &username, 1, 256);
    if password.is_none() {
        e.add("password", "required");
    }
    e.opt_text("password", &m.password, 1024);
    e.text("folder", &folder, 1, 200);
    for (field, value) in [("username", &username), ("folder", &folder)] {
        if value.chars().any(|c| c.is_control()) {
            e.add(field, "invalid");
        }
    }
    if senders.len() > SENDERS_MAX {
        e.add("senders", "too_long");
    }
    for (i, s) in senders.iter().enumerate() {
        if !sender_ok(s) {
            e.add(format!("senders.{i}"), "invalid");
        }
    }
    e.finish()?;
    crate::smtp::check_smtp_host(&st.cfg, &host, port).await.map_err(|code| AppError::field("host", code))?;
    let imap = MailboxSettings { host, port, username, password, folder };
    let same = current.as_ref().is_some_and(|c| {
        (&c.imap.host, c.imap.port, &c.imap.username, &c.imap.folder)
            == (&imap.host, imap.port, &imap.username, &imap.folder)
    });
    let settings = Settings { imap, senders };
    let mut tx = checkpoint(&st, &ctx, lease).await?;
    sqlx::query("UPDATE companies SET bills_imap_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, AAD, ctx.id, &settings))
        .execute(&mut *tx)
        .await?;
    // Another account or folder: the remembered UID belongs to the old one (Message-IDs still keep copies out).
    if !same {
        sqlx::query("DELETE FROM bills_mailbox_state WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "bills_mailbox.updated", json!({ "senders": settings.senders.len() })).await;
    Ok(Json(out(&st, &ctx, Some(&settings)).await?))
}

async fn remove(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    let lease = crate::try_lock(&st.db, &format!("bills-mailbox:{}", ctx.id)).await?.ok_or_else(busy)?;
    let result = async {
        let mut tx = checkpoint(&st, &ctx, &lease).await?;
        sqlx::query("UPDATE companies SET bills_imap_enc = NULL WHERE id = $1").bind(ctx.id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM bills_mailbox_state WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
        tx.commit().await?;
        ctx.audit(&st.db, "bills_mailbox.removed", json!({})).await;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    lease.release().await;
    result
}

/// Signs in and opens the folder, nothing more.
async fn test(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    session_only(&ctx)?;
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("bills-imap-test:{}", ctx.id), 10, 600).await?;
    let s = load(&st, &ctx)
        .await?
        .ok_or_else(|| AppError::conflict("mailbox_missing", "Set up the mailbox for bills first"))?;
    let fetched = outreach::imap_fetch(&st.cfg, &s.imap, None, 0).await.map_err(outreach::imap_error)?;
    Ok(Json(json!({ "ok": true, "messages": fetched.exists })))
}

async fn fetch_now(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("bills-imap-fetch:{}", ctx.id), 30, 600).await?;
    Ok(Json(fetch(&st, &ctx, true).await?))
}

/// What one run did, also kept for the settings page (counts and reason codes only).
#[derive(Serialize, Default)]
struct Outcome {
    messages: u32,
    documents: u32,
    einvoices: u32,
    /// Messages of senders outside the allow-list, and attachments of other types.
    ignored: u32,
    /// Attachments refused, by reason: `active_content`, `too_large`.
    refused: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

/// The automation step: new messages of the bills mailbox into the purchases inbox. A mailbox that does not answer
/// leaves the run going: its mail comes next time.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    fetch(st, ctx, false).await
}

async fn fetch(st: &AppState, ctx: &CompanyCtx, manual: bool) -> AppResult<Value> {
    let Some(lease) = crate::try_lock(&st.db, &format!("bills-mailbox:{}", ctx.id)).await? else {
        return Ok(json!({ "busy": true }));
    };
    let done = fetch_locked(st, ctx, &lease, manual).await;
    lease.release().await;
    done
}

// A slow fetch can outlive its lease. Pin this acquisition through each checkpoint so that
// a subsequent mailbox change cannot inherit a message, UID or result from the old account.
async fn checkpoint(
    st: &AppState,
    ctx: &CompanyCtx,
    lease: &crate::Lease,
) -> AppResult<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("SELECT 1 FROM job_leases WHERE key=$1 AND owner=$2 AND until > clock_timestamp() FOR SHARE")
        .bind(&lease.key)
        .bind(lease.owner)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(busy)?;
    Ok(tx)
}

async fn fetch_locked(st: &AppState, ctx: &CompanyCtx, lease: &crate::Lease, manual: bool) -> AppResult<Value> {
    let Some(settings) = load(st, ctx).await? else {
        if manual {
            return Err(AppError::conflict(
                "mailbox_missing",
                "No mailbox for bills is set up (Settings → Email server)",
            ));
        }
        return Ok(json!({}));
    };
    let outcome = read_mailbox(st, ctx, &settings, lease).await?;
    let mut tx = checkpoint(st, ctx, lease).await?;
    sqlx::query(
        "INSERT INTO bills_mailbox_state (company_id, checked_at, last_result) VALUES ($1, now(), $2) \
         ON CONFLICT (company_id) DO UPDATE SET checked_at = now(), last_result = $2",
    )
    .bind(ctx.id)
    .bind(json!(outcome))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!(outcome))
}

async fn read_mailbox(st: &AppState, ctx: &CompanyCtx, s: &Settings, lease: &crate::Lease) -> AppResult<Outcome> {
    let last: Option<(i64, i64)> =
        sqlx::query_as("SELECT uid_validity, last_uid FROM bills_mailbox_state WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .and_then(|(v, u): (Option<i64>, i64)| v.map(|v| (v, u)));
    let mut outcome = Outcome::default();
    let fetched = match outreach::imap_fetch(&st.cfg, &s.imap, last.map(|(v, u)| (v as u64, u as u64)), PER_RUN).await {
        Ok(f) => f,
        Err(code) => {
            tracing::info!("bills mailbox of {} not read: {code}", ctx.id);
            outcome.error = Some(code);
            return Ok(outcome);
        }
    };
    let mut last_uid = last.filter(|(v, _)| *v as u64 == fetched.uid_validity).map_or(0, |(_, u)| u as u64);
    for (uid, raw) in &fetched.messages {
        let mut tx = checkpoint(st, ctx, lease).await?;
        take(st, ctx, &mut tx, s, raw, &mut outcome).await?;
        last_uid = last_uid.max(*uid);
        sqlx::query(
            "INSERT INTO bills_mailbox_state (company_id, uid_validity, last_uid) VALUES ($1, $2, $3) \
             ON CONFLICT (company_id) DO UPDATE SET uid_validity = $2, last_uid = $3",
        )
        .bind(ctx.id)
        .bind(fetched.uid_validity as i64)
        .bind(last_uid as i64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    if outcome.messages > 0 {
        let details =
            json!({ "messages": outcome.messages, "documents": outcome.documents, "einvoices": outcome.einvoices });
        ctx.audit(&st.db, "bills_mailbox.received", details).await;
    }
    for reason in &outcome.refused {
        ctx.audit(&st.db, "bills_mailbox.refused", json!({ "reason": reason })).await;
    }
    Ok(outcome)
}

/// What an attachment is, by its content (never by the name or type the sender gave it), else `None`.
fn kind(name: &str, mime: &str, bytes: &[u8]) -> Option<&'static str> {
    if let Some(t) = crate::expenses::file_type(bytes) {
        return Some(t);
    }
    let head =
        String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).trim_start_matches('\u{feff}').trim_start().to_string();
    let xml = head.starts_with("<?xml") || head.starts_with("<Invoice") || head.starts_with("<CreditNote");
    let named = name.to_ascii_lowercase().ends_with(".xml") || mime.contains("xml");
    (xml && (named || head.contains("urn:oasis:names:specification:ubl"))).then_some("application/xml")
}

/// A message as the mailbox for bills takes it: who sent it, the key it is known by, and its attachments with what each
/// is (`kind`; `None`: a type it does not take).
pub(crate) struct Mail {
    pub(crate) from: String,
    pub(crate) key: String,
    pub(crate) parts: Vec<(String, Option<&'static str>, Vec<u8>)>,
}

/// Reads a raw message (untrusted: fuzzed in `fuzz.rs`).
pub(crate) fn parse_mail(raw: &[u8]) -> Option<Mail> {
    use mail_parser::MimeHeaders;
    let m = mail_parser::MessageParser::default().parse(raw)?;
    let from =
        m.from().and_then(|a| a.first()).and_then(|a| a.address()).unwrap_or_default().trim().to_ascii_lowercase();
    let from: String = from.chars().take(320).collect(); // the longest address there is
    // A message without an ID is known by its content.
    let key = match m.message_id() {
        Some(id) => format!("id:{id}"),
        None => format!("raw:{}", crypto::hex(&crypto::sha256(raw))),
    };
    let parts = m
        .attachments()
        .map(|part| {
            let name = crate::files::base_name(part.attachment_name().unwrap_or("attachment"));
            let mime = part
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or_default()))
                .unwrap_or_default();
            let bytes = part.contents().to_vec();
            (name.chars().take(200).collect(), kind(&name, &mime, &bytes), bytes)
        })
        .collect();
    Some(Mail { from, key, parts })
}

/// One message: claimed by its Message-ID, then its attachments stored, all in one transaction.
async fn take(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    s: &Settings,
    raw: &[u8],
    out: &mut Outcome,
) -> AppResult<()> {
    out.messages += 1;
    // The first 2 MB of a message are read (`outreach::imap_fetch`): one that long may be cut off.
    if raw.len() >= outreach::FETCH_MAX {
        out.refused.push("too_large");
        return Ok(());
    }
    let Some(mail) = parse_mail(raw) else {
        out.ignored += 1;
        return Ok(());
    };
    if mail.from.is_empty() || !allowed(&s.senders, &mail.from) {
        out.ignored += 1;
        return Ok(());
    }
    let hash = crypto::sha256(format!("{}:{}", ctx.id, mail.key).as_bytes());
    let first =
        sqlx::query("INSERT INTO bills_mailbox_seen (company_id, message_hash) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(ctx.id)
            .bind(hash.as_slice())
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    if !first {
        return Ok(()); // read before: a copy, or another run's
    }
    let (mut documents, mut einvoices) = (0, 0);
    out.ignored += mail.parts.len().saturating_sub(PARTS_MAX) as u32;
    for (name, kind, bytes) in mail.parts.into_iter().take(PARTS_MAX) {
        match kind {
            Some("application/xml") if bytes.len() > XML_MAX => out.refused.push("too_large"),
            Some("application/xml") => {
                let xml = String::from_utf8_lossy(&bytes).into_owned();
                crate::inbound::insert_from_mailbox(tx, ctx, xml, Some(name), mail.from.clone()).await?;
                einvoices += 1;
            }
            Some(_) if bytes.len() > FILE_MAX => out.refused.push("too_large"),
            Some("application/pdf") if crate::recruit::pdf_active(&bytes) => out.refused.push("active_content"),
            Some(_) if crate::files::scan::malware(st, &bytes).await?.is_some() => out.refused.push("malware"),
            Some(t) => {
                let data = crate::documents::DocData {
                    filename: name,
                    uploaded_by: format!("Email: {}", mail.from),
                    ..Default::default()
                };
                crate::documents::insert_in(tx, ctx, &data, &bytes, t).await?;
                documents += 1;
            }
            None => out.ignored += 1,
        }
    }
    (out.documents, out.einvoices) = (out.documents + documents, out.einvoices + einvoices);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn senders_and_kinds() {
        let list = vec!["billing@gulfpaper.ae".to_string(), "@marina.ae".to_string()];
        assert!(allowed(&list, "Billing@GulfPaper.ae") && allowed(&list, "ap@marina.ae"));
        assert!(!allowed(&list, "billing@gulfpaper.ae.evil.com") && !allowed(&list, "x@notmarina.ae"));
        assert!(allowed(&[], "anyone@example.com"));
        assert!(sender_ok("@marina.ae") && sender_ok("a@b.ae") && !sender_ok("@") && !sender_ok("marina"));
        assert_eq!(kind("x.pdf", "application/octet-stream", b"%PDF-1.7 ..."), Some("application/pdf"));
        assert_eq!(kind("bill.pdf", "application/pdf", b"MZ\x90\x00 not a pdf"), None, "by content, not by name");
        let ubl = br#"<?xml version="1.0"?><Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"/>"#;
        assert_eq!(kind("inv.xml", "text/xml", ubl), Some("application/xml"));
        assert_eq!(kind("data.bin", "application/octet-stream", ubl), Some("application/xml"), "UBL by its namespace");
        assert_eq!(kind("note.txt", "text/plain", b"<?xml version='1.0'?><note/>"), None);
    }
}
