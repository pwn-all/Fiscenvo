//! Mandatory 30-day trash. Deleting a customer, a draft invoice, an expense, a document or a file only sets
//! `deleted_at`; the row stays encrypted (and is re-encrypted on key rotation) until it is purged
//! automatically 30 days later. There is deliberately no manual "delete forever".
//!
//! Records that were in the books are never purged: a deleted expense that was ever booked (even if a
//! later edit sent it back for approval; `expenses.ever_booked`) is voided, out of the books and returns,
//! and kept with its amendment history (UAE record
//! keeping: 5 years after the tax period for VAT, 7 for Corporate Tax, up to 15 for real estate; see
//! docs/API.md "Trash"). Issued invoices, journals, reconciled bank lines and approved payroll runs
//! cannot be deleted at all.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::contracts::ContractData;
use crate::crm;
use crate::customers::CustomerData;
use crate::documents::DocData;
use crate::error::{AppError, AppResult};
use crate::expenses::ExpenseData;
use crate::invoices::InvoiceDoc;
use crate::{AppState, rfc3339};

pub const RETENTION_DAYS: i64 = 30;

/// (type, SQL to trash, SQL to restore). Only draft invoices can be trashed.
const KINDS: [(&str, &str, &str); 10] = [
    (
        "customer",
        "UPDATE customers SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE customers SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "invoice",
        "UPDATE invoices SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL \
         AND status = 'draft'",
        "UPDATE invoices SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "expense",
        "UPDATE expenses SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE expenses SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "document",
        "UPDATE documents SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE documents SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "deal",
        "UPDATE crm_deals SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE crm_deals SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "note",
        "UPDATE crm_notes SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE crm_notes SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "task",
        "UPDATE crm_tasks SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE crm_tasks SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "contract",
        "UPDATE contracts SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE contracts SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    (
        "file",
        "UPDATE files SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
        "UPDATE files SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
    // Only an empty folder. The hierarchy check gives a clearer answer.
    (
        "folder",
        "UPDATE file_folders t SET deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM files f WHERE f.folder_id = t.id AND f.deleted_at IS NULL) \
         AND NOT EXISTS (SELECT 1 FROM file_folders c WHERE c.parent_id = t.id AND c.deleted_at IS NULL)",
        "UPDATE file_folders SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND company_id = $2 AND deleted_at IS NOT NULL",
    ),
];

fn sql(kind: &str) -> AppResult<(&'static str, &'static str)> {
    KINDS.iter().find(|(k, ..)| *k == kind).map(|(_, t, r)| (*t, *r)).ok_or_else(AppError::not_found)
}

/// Trashes a record in the company transaction: a deletion checked against the books' close date cannot land
/// after the books were closed over it (`CompanyCtx::begin`).
pub async fn move_to_trash(st: &AppState, ctx: &CompanyCtx, kind: &str, id: Uuid) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    move_in(&mut tx, ctx, kind, id).await?;
    tx.commit().await?;
    Ok(())
}

/// [`move_to_trash`] of a customer or a draft invoice; `shown`: the version a person confirmed, `409` if it is another one
/// by now.
pub(crate) async fn move_shown(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    id: Uuid,
    shown: Option<String>,
) -> AppResult<()> {
    let shown = crate::validate::version(&shown)?;
    let mut tx = ctx.begin(&st.db).await?;
    move_in(&mut tx, ctx, kind, id).await?;
    // Read with the row locked by the deletion, which leaves its version as it is.
    let version = match kind {
        "customer" => "SELECT updated_at FROM customers WHERE id = $1",
        _ => "SELECT updated_at FROM invoices WHERE id = $1",
    };
    let now: time::OffsetDateTime = sqlx::query_scalar(version).bind(id).fetch_one(&mut *tx).await?;
    if shown.is_some_and(|shown| shown != now) {
        return Err(crate::agent::changed());
    }
    tx.commit().await?;
    Ok(())
}

/// `move_to_trash` in the caller's transaction (its row lock held through the deletion).
pub(crate) async fn move_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, kind: &str, id: Uuid) -> AppResult<()> {
    let (trash, _) = sql(kind)?;
    // The hierarchy lock first, as every change to the folder tree takes it before any file or folder row.
    if matches!(kind, "file" | "folder") {
        crate::files::check_trash(&mut *tx, ctx, kind, id).await?;
    }
    if kind == "file" {
        crate::excise::index_declarations(&mut *tx, ctx).await?;
    }
    // A folder is locked before its emptiness is checked (the statement below, with a snapshot taken after the lock):
    // what is being put in it holds it (`files::hold_folder`), so it is either committed and seen, or refused.
    let folder = kind == "folder"
        && sqlx::query(
            "SELECT 1 FROM file_folders WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
    let done = sqlx::query(trash).bind(id).bind(ctx.id).bind(ctx.auth.user_id).execute(&mut *tx).await?;
    if done.rows_affected() == 0 && folder {
        return Err(AppError::conflict("folder_not_empty", "Move or delete what is in the folder first"));
    }
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    if kind == "deal" {
        crate::aml::forget(&mut *tx, ctx, id).await?;
    }
    if kind == "expense" {
        let e = crate::expenses::load_locked(&mut *tx, ctx, id, true).await?;
        crate::expenses::movements(&mut *tx, ctx, id, Some(&e.data), None).await?;
        crate::vat_records::ensure_margin_source_kept(&mut *tx, ctx, id).await?;
        crate::ledger::ensure_not_sold_id(&mut *tx, ctx, id).await?;
    }
    // After its row is locked by the update: a virtual account being opened for it either committed first and is
    // seen here, or waits and finds it deleted.
    if kind == "customer" {
        crate::virtual_accounts::ensure_none_live(&mut *tx, ctx, id).await?;
    }
    if kind == "file" {
        // The UPDATE above holds this row against a concurrent receipt (Declaration::retain).
        let retained: bool =
            sqlx::query_scalar("SELECT excise_evidence IS NOT FALSE FROM files WHERE id=$1 AND company_id=$2")
                .bind(id)
                .bind(ctx.id)
                .fetch_one(&mut *tx)
                .await?;
        if retained {
            return Err(AppError::conflict("file_in_use", "An excise receipt relies on this supplier declaration"));
        }
    }
    if kind == "file" || kind == "folder" {
        // Its public links stop with it (files.rs "Links"); restoring it does not bring them back.
        sqlx::query(
            "UPDATE file_links SET revoked_at = now() WHERE company_id = $1 AND (file_id = $2 OR folder_id = $2) \
             AND revoked_at IS NULL",
        )
        .bind(ctx.id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    ctx.audit_tx(tx, &format!("{kind}.trashed"), json!({ "id": id })).await
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/trash", get(list))
        .route("/api/companies/{cid}/trash/{kind}/{id}/restore", post(restore))
}

pub async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    const QUERIES: [(&str, &str); 10] = [
        (
            "customer",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM customers t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "invoice",
            "SELECT t.id, t.data, t.deleted_at, u.name, t.status = 'issued' AS kept FROM invoices t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "expense",
            "SELECT t.id, t.data, t.deleted_at, u.name, t.ever_booked AS kept FROM expenses t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "document",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM documents t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "deal",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM crm_deals t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "note",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM crm_notes t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "task",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM crm_tasks t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "contract",
            "SELECT t.id, t.data, t.deleted_at, u.name FROM contracts t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "file",
            "SELECT t.id, t.data, t.deleted_at, u.name, t.folder_id AS parent FROM files t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
        (
            "folder",
            "SELECT t.id, t.data, t.deleted_at, u.name, t.parent_id AS parent FROM file_folders t LEFT JOIN users u ON u.id = t.deleted_by WHERE t.company_id = $1 AND t.deleted_at IS NOT NULL",
        ),
    ];
    let mut out: Vec<(OffsetDateTime, Value)> = Vec::new();
    // Private notes stay private in the trash too.
    let crm_settings = crm::settings(&st, &ctx).await?;
    // Files and folders only where this member may see them (folder access, files.rs).
    let tree = crate::files::Tree::load(&st, &ctx, true).await?;
    for (kind, query) in QUERIES {
        // Only records of the areas this member reaches (`access.rs`).
        if !crate::access::kind_area(kind).is_some_and(|a| ctx.reaches(a, false)) {
            continue;
        }
        for r in sqlx::query(query).bind(ctx.id).fetch_all(&st.db).await? {
            let id: Uuid = r.get("id");
            let data: Vec<u8> = r.get("data");
            // Labels are decrypted for display only; the type is translated by the client.
            let label = match kind {
                "customer" => open_doc::<CustomerData>(&ctx.dek, "customers", id, &data)?.name,
                "invoice" => {
                    let d: InvoiceDoc = open_doc(&ctx.dek, "invoices", id, &data)?;
                    if crate::invoices::need_purchases(&ctx, &d.input.kind, false).is_err() {
                        continue;
                    }
                    format!("{} · {} {}", d.input.issue_date, d.input.currency, d.totals().tax_inclusive)
                }
                "expense" => {
                    let e: ExpenseData = open_doc(&ctx.dek, "expenses", id, &data)?;
                    format!("{} · {} · {} {}", e.supplier_name, e.date, e.currency, e.net_amount + e.vat_amount)
                }
                "deal" => open_doc::<crm::DealData>(&ctx.dek, "crm_deals", id, &data)?.title,
                "note" => {
                    let n: crm::NoteData = open_doc(&ctx.dek, "crm_notes", id, &data)?;
                    if !crm::can_see(&ctx, &crm_settings, &n) {
                        continue;
                    }
                    n.text.chars().take(80).collect()
                }
                "task" => {
                    let t: crm::TaskData = open_doc(&ctx.dek, "crm_tasks", id, &data)?;
                    if !crm::may_see_task(&st, &ctx, &t).await? {
                        continue;
                    }
                    t.title
                }
                "contract" => open_doc::<ContractData>(&ctx.dek, "contracts", id, &data)?.title,
                "file" | "folder" => match crate::files::trash_label(&ctx, &tree, kind, id, &data, r.get("parent")) {
                    Some(label) => label,
                    None => continue,
                },
                _ => open_doc::<DocData>(&ctx.dek, "documents", id, &data)?.filename,
            };
            let deleted_at: OffsetDateTime = r.get("deleted_at");
            // A voided booked record has no purge date (see the module comment).
            let kept = r.try_get::<bool, _>("kept").unwrap_or(false);
            let purge_at = (!kept).then(|| rfc3339(deleted_at + Duration::days(RETENTION_DAYS)));
            out.push((
                deleted_at,
                json!({
                    "type": kind, "id": id, "label": label, "deleted_at": rfc3339(deleted_at),
                    "deleted_by": r.get::<Option<String>, _>("name"), "purge_at": purge_at, "kept": kept,
                }),
            ));
        }
    }
    out.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    Ok(Json(out.into_iter().map(|(_, v)| v).collect()))
}

/// A document of the opening balances is not restored: the import brings the right one.
fn opening_stays() -> AppError {
    AppError::conflict("opening_deleted", "This document came with the opening balances: import it again instead")
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct RestoreIn {
    pub allow_duplicate: bool,
}

pub async fn restore(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, id)): Path<(Uuid, String, Uuid)>,
    crate::validate::InputOr(req): crate::validate::InputOr<RestoreIn>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let (_, restore) = sql(&kind)?;
    if !crate::access::kind_area(&kind).is_some_and(|a| ctx.reaches(a, true)) {
        return Err(crate::access::restricted());
    }
    if kind == "invoice" {
        crate::invoices::need_purchases_of(&st, &ctx, id, true).await?;
    }
    if kind == "note" {
        // Only someone who may read a private note may bring it back.
        let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM crm_notes WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
        let n: crm::NoteData = open_doc(&ctx.dek, "crm_notes", id, &data.ok_or_else(AppError::not_found)?)?;
        if !crm::can_see(&ctx, &crm::settings(&st, &ctx).await?, &n) {
            return Err(AppError::not_found());
        }
    }
    if kind == "task" {
        let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM crm_tasks WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
        let t: crm::TaskData = open_doc(&ctx.dek, "crm_tasks", id, &data.ok_or_else(AppError::not_found)?)?;
        if !crm::may_see_task(&st, &ctx, &t).await? {
            return Err(AppError::not_found());
        }
    }
    let mut tx = ctx.begin(&st.db).await?;
    if kind == "file" || kind == "folder" {
        crate::files::check_restore(&mut tx, &ctx, &kind, id).await?;
    }
    if kind == "expense" {
        // As on an edit, serialize document checks before taking the expense row lock.
        let all =
            if req.allow_duplicate { Vec::new() } else { crate::expenses::documents_locked(&mut tx, &ctx).await? };
        let e = crate::expenses::load_locked(&mut tx, &ctx, id, true).await?;
        if e.imported.is_some() {
            return Err(opening_stays());
        }
        // Owed to nobody any more: its claim books it again once it is approved (`claims::reopen`).
        let taken_back: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM audit_log WHERE company_id = $1 AND action = 'claim.reopened' \
             AND details->'expenses' @> to_jsonb($2::text))",
        )
        .bind(ctx.id)
        .bind(id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        if taken_back {
            return Err(AppError::conflict(
                "claim_expense",
                "The approval of the claim that booked this purchase was taken back: approve the claim again instead",
            ));
        }
        if crate::expenses::recorded_purchase(&all, &e.data, Some(id)).is_some() {
            return Err(AppError::conflict(
                "duplicate",
                "A purchase with this supplier and document number is already recorded",
            ));
        }
        crate::expenses::ensure_open(&st, &ctx, &e.data, e.imported).await?;
        crate::ledger::hold_lease(&mut tx, &ctx, &e.data).await?;
        crate::expenses::movements(&mut tx, &ctx, id, None, Some(&e.data)).await?;
        // In the order a conversion takes them: the purchase's own records, its document, then its order.
        crate::documents::give_back(&mut tx, &ctx, id).await?;
        crate::inbound::give_back(&mut tx, &ctx, id).await?;
        if e.approval.as_deref() != Some("rejected") {
            crate::purchasing::put_on(&st, &mut tx, &ctx, &e).await?;
        }
        let effects = crate::items::bill_effects(&mut tx, &ctx, &e).await?;
        crate::items::ensure_effects_open(&st, &ctx, &[], &effects).await?;
    }
    if kind == "invoice" {
        // One brought over and deleted gave up its number (`opening::remove`).
        let issued: Option<bool> =
            sqlx::query_scalar("SELECT status = 'issued' FROM invoices WHERE id = $1 AND company_id = $2")
                .bind(id)
                .bind(ctx.id)
                .fetch_optional(&mut *tx)
                .await?;
        if issued == Some(true) {
            return Err(opening_stays());
        }
        crate::projects::check_sources(&mut tx, &ctx, id).await?;
    }
    if kind == "customer" && !req.allow_duplicate {
        // Entered again while it was in the trash: two customers with one TRN split its balance.
        let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM customers WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
        let customer: CustomerData = open_doc(&ctx.dek, "customers", id, &data.ok_or_else(AppError::not_found)?)?;
        crate::customers::refuse_same_trn(&mut tx, &ctx, id, &customer).await?;
    }
    let done = sqlx::query(restore).bind(id).bind(ctx.id).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    if kind == "deal" {
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM crm_deals WHERE id = $1").bind(id).fetch_one(&mut *tx).await?;
        let mut deal: crm::DealData = open_doc(&ctx.dek, "crm_deals", id, &data)?;
        if crm::back_on_board(&ctx, &crm::settings(&st, &ctx).await?, &mut deal) {
            sqlx::query("UPDATE crm_deals SET data = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(seal_doc(&ctx.dek, "crm_deals", id, &deal))
                .execute(&mut *tx)
                .await?;
        }
        crm::deal_movements(&mut tx, &ctx, id, &deal).await?;
    }
    if kind == "customer" {
        // The sanctions list may have changed while it was in the trash.
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM customers WHERE id = $1").bind(id).fetch_one(&mut *tx).await?;
        let customer: CustomerData = open_doc(&ctx.dek, "customers", id, &data)?;
        crate::sanctions::screen_customers(&mut tx, &ctx, &[(id, &customer)]).await?;
    }
    ctx.audit_tx(&mut tx, &format!("{kind}.restored"), json!({ "id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Permanently deletes everything that has been in the trash for more than 30 days.
pub async fn purge(db: &PgPool) -> AppResult<u64> {
    let mut total = 0;
    for table in [
        // One with direct-debit mandates or virtual accounts (closed ones too) stays in the trash: they are what banks
        // were told, and its invoices printed the virtual IBAN; one still open would have nothing left to close it.
        // A document's sends (an invoice's reminders) stay with the document and no longer name the customer (its
        // timeline): a backup's rows may only refer to its own records.
        "WITH gone AS (DELETE FROM customers c WHERE c.deleted_at < now() - interval '30 days' \
         AND NOT EXISTS (SELECT 1 FROM dd_mandates m WHERE m.customer_id = c.id) \
         AND NOT EXISTS (SELECT 1 FROM virtual_accounts v WHERE v.customer_id = c.id) RETURNING id), \
         cleared AS (UPDATE sales_emails s SET customer_id = NULL FROM gone WHERE s.customer_id = gone.id) \
         SELECT id FROM gone",
        // What went to a purged customer (statements, reminder letters, its portal link on WhatsApp) goes with it: a
        // backup's rows may only refer to its own records (`backup::restore` refuses the file otherwise).
        "DELETE FROM sales_emails s WHERE s.doc_kind = 'customer' \
         AND NOT EXISTS (SELECT 1 FROM customers c WHERE c.id = s.doc_id) RETURNING id",
        "DELETE FROM invoices WHERE deleted_at < now() - interval '30 days' AND status = 'draft' RETURNING id",
        // Only expenses that never reached the books; ever-booked ones are kept.
        // shortcut: voided booked records are kept for good; purge them after the retention period only
        // once the company declares which periods apply to it (real estate: 15 years).
        // A purchase in the posting chain leaves it lawfully (B159): an entry without content says so.
        "WITH gone AS (DELETE FROM expenses WHERE deleted_at < now() - interval '30 days' AND NOT ever_booked \
         RETURNING id, company_id), marked AS (INSERT INTO posting_chain (company_id, kind, record) \
         SELECT g.company_id, 'expenses', g.id::text FROM gone g WHERE EXISTS (SELECT 1 FROM posting_chain p \
         WHERE p.company_id = g.company_id AND p.kind = 'expenses' AND p.record = g.id::text)) SELECT id FROM gone",
        // A document that became a purchase is its source: kept with the purchase's records, never purged.
        "DELETE FROM documents WHERE deleted_at < now() - interval '30 days' AND status <> 'converted' RETURNING id",
        "DELETE FROM crm_deals WHERE deleted_at < now() - interval '30 days' RETURNING id",
        "DELETE FROM crm_notes WHERE deleted_at < now() - interval '30 days' RETURNING id",
        "DELETE FROM crm_tasks WHERE deleted_at < now() - interval '30 days' RETURNING id",
        "DELETE FROM contracts WHERE deleted_at < now() - interval '30 days' RETURNING id",
        // Files before their folders. A direct-debit mandate's
        // signed form is the payer's authorisation: it stays, and so do the folders holding it; a mandate whose form is
        // not known yet (recorded before migration 0316) keeps the company's whole trash until a visit reads it.
        // Retain the evidence of paid excise in the same way, including unindexed declarations.
        // Pending signatures and received uploads become versions or files on a member's
        // visit. They must survive a cascade in the meantime, even if the link was revoked.
        "DELETE FROM files f WHERE f.excise_evidence IS FALSE AND f.deleted_at < now() - interval '30 days' \
         AND NOT EXISTS (SELECT 1 FROM file_links l WHERE l.file_id=f.id AND l.kind='signature' AND l.status='accepted') \
         AND NOT EXISTS (SELECT 1 FROM dd_mandates m \
         WHERE m.company_id = f.company_id AND (m.form_file_id = f.id OR NOT m.form_indexed)) RETURNING id",
        // A cascading delete must not take any remaining file (a live one left there by a version without
        // `files::hold_folder`, a mandate's form, excise evidence) or a live or younger folder, even in a legacy tree:
        // restoring the folder brings them back. UNION terminates on old cycles.
        "DELETE FROM file_folders f WHERE f.deleted_at < now() - interval '30 days' AND NOT EXISTS ( \
         WITH RECURSIVE tree(id) AS (SELECT f.id UNION SELECT c.id FROM file_folders c JOIN tree t ON c.parent_id = t.id) \
         SELECT 1 FROM tree t JOIN file_folders d ON d.id = t.id WHERE d.deleted_at IS NULL \
         OR d.deleted_at >= now() - interval '30 days' OR EXISTS (SELECT 1 FROM files x WHERE x.folder_id = t.id) \
         OR EXISTS (SELECT 1 FROM file_links l JOIN file_link_items i ON i.link_id=l.id WHERE l.folder_id=t.id AND i.incoming)) RETURNING id",
    ] {
        let ids: Vec<Uuid> = sqlx::query_scalar(table).fetch_all(db).await?;
        total += ids.len() as u64;
        crate::revisions::forget(db, &ids).await?; // their amendment history goes with them
        crate::review::forget(db, &ids).await?;
    }
    Ok(total)
}
