//! Approvals of sales invoices, credit notes, purchase orders and manual journals before they are issued, sent or
//! posted, of bills that their purchase order's matching held from payment (docs/PURCHASING.md "Approvals"), and of
//! direct-debit collections before they can be sent to the bank (`direct_debits.rs`).
//! Expenses keep their own (`purchasing.rs`).
//!
//! A request is a row of `approval_requests`: `pending` until an admin or the owner other than the maker decides. The
//! rule per kind is the expenses' (`purchasing::needs_approval`): accountants always, admins above the kind's
//! threshold, the owner never. An invoice waiting for approval is an unnumbered draft (its number comes when the
//! approval issues it); a pending journal does not post (`unposted`); an order waits before it is emailed or marked
//! sent; a held bill stays out of payment batches (`held`). AI tools never decide: there is no tool for it.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::access::{Area, Scope};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::purchasing::{self, ApprovalSettings, Variance, grouped};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, invoices, mail, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "approval_requests.data",
    aad: "approval_requests",
    select: "SELECT id, data FROM approval_requests WHERE company_id = $1",
    update: "UPDATE approval_requests SET data = $2 WHERE id = $1",
}];

/// What a request holds (sealed): what was submitted and the decision.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Submitted {
    /// What the queue shows: the customer, the supplier, the memo.
    pub label: String,
    pub amount_aed: Decimal,
    /// The record's `updated_at` on submission. A bill uses its matching details instead:
    /// settling part or approving the expense changes its timestamp without changing the order match.
    pub version: String,
    /// An invoice's reason to go past its customer's credit, given by an owner or admin when submitting it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_override_reason: Option<String>,
    /// A held bill: its purchase order, and where the bill differs from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<Uuid>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub variances: Vec<Variance>,
    pub decision: Option<Decision>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Decision {
    pub status: String,
    pub by: Uuid,
    pub by_name: String,
    pub at: String,
    pub comment: Option<String>,
}

pub struct Request {
    pub id: Uuid,
    pub kind: String,
    pub record_id: Uuid,
    pub status: String,
    pub submitted_by: Option<Uuid>,
    pub doc: Submitted,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Request {
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "record_id": self.record_id, "status": self.status,
            "label": self.doc.label, "amount_aed": self.doc.amount_aed, "parent_id": self.doc.parent,
            "variances": self.doc.variances, "decision": self.doc.decision,
            "credit_override_reason": self.doc.credit_override_reason,
            "created_at": rfc3339(self.created_at), "updated_at": rfc3339(self.updated_at),
        })
    }
}

/// The area whose members see and decide a kind's requests.
fn area(kind: &str) -> Area {
    match kind {
        "invoice" | "credit_note" | "dd_collection" => Area::Sales,
        "journal" => Area::Accounting,
        _ => Area::Purchases,
    }
}

fn sees(ctx: &CompanyCtx, kind: &str) -> bool {
    Scope::In(area(kind), &[]).allows_member(ctx.role, &ctx.limits, false)
}

const COLUMNS: &str = "r.id, r.kind, r.record_id, r.status, r.submitted_by, r.data, r.created_at, r.updated_at";

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Request> {
    let id: Uuid = r.get("id");
    Ok(Request {
        id,
        kind: r.get("kind"),
        record_id: r.get("record_id"),
        status: r.get("status"),
        submitted_by: r.get("submitted_by"),
        doc: open_doc(&ctx.dek, "approval_requests", id, &r.get::<Vec<u8>, _>("data"))?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

/// Whether this member's document of `kind` for `amount_aed` waits for approval.
pub async fn needed(st: &AppState, ctx: &CompanyCtx, kind: &str, amount_aed: Decimal) -> AppResult<bool> {
    let (_, role) = ctx.maker();
    if role == Role::Owner {
        return Ok(false);
    }
    let s = purchasing::settings(st, ctx).await?;
    Ok(s.rule(kind).is_some_and(|r| purchasing::needs_approval(r, role, amount_aed)))
}

fn changed_request() -> AppError {
    AppError::conflict("changed", "It was changed since it was submitted. Reload it")
}

/// Take the invoice lock before the request lock, as issuance does. A submission waiting behind
/// a successful approval cannot create a new pending request for an already issued document.
async fn check_draft(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, record: Uuid, doc: &Submitted) -> AppResult<()> {
    let version: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT updated_at FROM invoices WHERE id=$1 AND company_id=$2 AND status='draft' AND deleted_at IS NULL FOR UPDATE"
    ).bind(record).bind(ctx.id).fetch_optional(db).await?;
    if version.map(rfc3339).as_ref() != Some(&doc.version) {
        return Err(changed_request());
    }
    Ok(())
}

impl Request {
    /// Record the decision and audit entry in the same transaction as the action it authorises.
    pub(crate) async fn finish(
        &mut self,
        tx: &mut sqlx::PgConnection,
        ctx: &CompanyCtx,
        approve: bool,
    ) -> AppResult<()> {
        let status = if approve { "approved" } else { "rejected" };
        let updated: Option<OffsetDateTime> = sqlx::query_scalar(
            "UPDATE approval_requests SET status = $3, data = $4, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = $5 AND updated_at = $6 RETURNING updated_at",
        )
        .bind(self.id)
        .bind(ctx.id)
        .bind(status)
        .bind(seal_doc(&ctx.dek, "approval_requests", self.id, &self.doc))
        .bind(&self.status)
        .bind(self.updated_at)
        .fetch_optional(&mut *tx)
        .await?;
        self.updated_at = updated.ok_or_else(changed_request)?;
        if self.kind == "dd_collection" {
            crate::direct_debits::decided(tx, ctx, self.record_id, approve).await?;
        }
        let details = json!({ "request_id": self.id, "kind": self.kind, "record_id": self.record_id });
        ctx.audit_tx(tx, if approve { "approval.approved" } else { "approval.rejected" }, details).await?;
        self.status = status.into();
        Ok(())
    }
}

/// Submits `record` for approval in the caller's transaction; a request still pending takes the new version.
pub async fn submit(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
    doc: &Submitted,
) -> AppResult<Uuid> {
    submit_as(db, ctx, Some(ctx.maker().0), kind, record, doc).await
}

/// `submit` for the member `by`, whose document another member's approval brings here.
pub(crate) async fn submit_as(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    by: Option<Uuid>,
    kind: &str,
    record: Uuid,
    doc: &Submitted,
) -> AppResult<Uuid> {
    if matches!(kind, "invoice" | "credit_note") {
        check_draft(db, ctx, record, doc).await?;
    }
    let open: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM approval_requests WHERE company_id = $1 AND kind = $2 AND record_id = $3 AND status = 'pending' \
         FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .fetch_optional(&mut *db)
    .await?;
    let id = open.unwrap_or_else(Uuid::now_v7);
    let sealed = seal_doc(&ctx.dek, "approval_requests", id, doc);
    let done = if open.is_some() {
        sqlx::query(
            "UPDATE approval_requests SET data = $3, submitted_by = $4, \
             updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(sealed)
        .bind(by)
        .execute(&mut *db)
        .await
    } else {
        sqlx::query(
            "INSERT INTO approval_requests (id, company_id, kind, record_id, submitted_by, data) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(kind)
        .bind(record)
        .bind(by)
        .bind(sealed)
        .execute(&mut *db)
        .await
    };
    done.map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            AppError::conflict("conflict", "It was submitted for approval meanwhile; reload it")
        }
        e => e.into(),
    })?;
    ctx.audit_tx(db, "approval.submitted", json!({ "request_id": id, "kind": kind, "record_id": record })).await?;
    Ok(id)
}

/// The latest request of each record of these kinds.
pub async fn latest(st: &AppState, ctx: &CompanyCtx, kinds: &[&str]) -> AppResult<HashMap<Uuid, Request>> {
    let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT ON (r.record_id) {COLUMNS} FROM approval_requests r WHERE r.company_id = $1 AND r.kind = ANY($2) \
         ORDER BY r.record_id, r.created_at DESC, r.id DESC"
    )))
    .bind(ctx.id)
    .bind(&kinds)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r).map(|x| (x.record_id, x))).collect()
}

/// The latest request of one record, for its page (`null`: none).
pub async fn state_of(st: &AppState, ctx: &CompanyCtx, kind: &str, record: Uuid) -> AppResult<Value> {
    let kinds: &[&str] = if kind == "invoice" { &["invoice", "credit_note"] } else { &[kind] };
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM approval_requests r WHERE r.company_id = $1 AND r.record_id = $2 AND r.kind = ANY($3) \
         ORDER BY r.created_at DESC, r.id DESC LIMIT 1"
    )))
    .bind(ctx.id)
    .bind(record)
    .bind(kinds.iter().map(|k| k.to_string()).collect::<Vec<_>>())
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map(|r| decode(ctx, &r)).transpose()?.map(|r| r.summary()).unwrap_or(Value::Null))
}

/// Records of `kind` whose latest decision is not an approval: pending or rejected (`HAVING`: none approved).
async fn undecided(db: impl sqlx::PgExecutor<'_>, company: Uuid, kind: &str) -> AppResult<HashSet<Uuid>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT record_id FROM approval_requests WHERE company_id = $1 AND kind = $2 \
         GROUP BY record_id HAVING NOT bool_or(status = 'approved')",
    )
    .bind(company)
    .bind(kind)
    .fetch_all(db)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Only changes to the supplier, bill identity, goods or amounts invalidate matching.
pub(crate) fn bill_version(d: &crate::expenses::ExpenseData) -> String {
    let parts: Vec<_> = d
        .parts()
        .into_iter()
        .map(|l| (l.description, l.net_amount.normalize(), l.vat_amount.normalize(), l.treatment))
        .collect();
    let basis = (
        &d.date,
        &d.document_number,
        &d.supplier_name,
        &d.supplier_trn,
        &d.supplier_country,
        &d.currency,
        d.exchange_rate.map(|r| r.normalize()),
        d.credit_note,
        d.debit_note,
        d.due_date.is_some(),
        parts,
    );
    let bytes = serde_json::to_vec(&basis).expect("bill details serialize");
    format!("bill:{}", crate::crypto::hex(&crate::crypto::sha256(&bytes)))
}

pub(crate) fn matches_bill(r: &Request, e: &crate::expenses::StoredExpense) -> bool {
    r.doc.amount_aed == e.data.totals().total_aed
        && if r.doc.version.starts_with("bill:") {
            r.doc.version == bill_version(&e.data)
        } else {
            // Earlier approvals recorded the purchase timestamp. Keep decided history through settlement,
            // refuse an outdated pending decision until the bill has been saved and matched again.
            r.status == "approved" || r.doc.version == rfc3339(e.updated_at)
        }
}

pub(crate) fn held(r: Option<&Request>, e: &crate::expenses::StoredExpense) -> bool {
    r.is_some_and(|r| r.status != "approved" || !matches_bill(r, e))
}

/// Journals that do not post: waiting for approval, or rejected.
pub async fn unposted(db: &mut sqlx::PgConnection, company: Uuid) -> AppResult<HashSet<Uuid>> {
    undecided(db, company, "journal").await
}

// ---------------------------------------------------------------------------
// Gates: where a member's action becomes a request
// ---------------------------------------------------------------------------

/// Submit only the draft used to test the threshold. A later edit must be reviewed again.
pub async fn gate_invoice(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &invoices::Stored,
    reason: Option<&str>,
) -> AppResult<bool> {
    let id = s.id;
    if s.issued() || s.kind == "self_billed" {
        return Ok(false);
    }
    let kind = if s.doc.input.credit() { "credit_note" } else { "invoice" };
    let amount = s.doc.totals().tax_inclusive_aed;
    if !needed(st, ctx, kind, amount).await? {
        return Ok(false);
    }
    let customer = match s.doc.input.customer_id {
        Some(c) => crate::customers::load(&st.db, ctx, c).await.map(|c| c.data.name).unwrap_or_default(),
        None => String::new(),
    };
    let reason = reason.map(str::trim).filter(|r| !r.is_empty());
    if let Some(r) = reason {
        crate::statements::validate_override(ctx, r)?;
    }
    Box::pin(invoices::check_ready(st, ctx, id)).await?;
    let doc = Submitted {
        label: customer,
        credit_override_reason: reason.map(str::to_owned),
        amount_aed: amount,
        version: rfc3339(s.updated_at),
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "SELECT 1 FROM invoices WHERE id = $1 AND company_id = $2 AND updated_at = $3 \
                 AND status = 'draft' AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(s.updated_at)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(invoices::changed)?;
    submit(&mut tx, ctx, kind, id, &doc).await?;
    tx.commit().await?;
    notify_submitted(st, ctx, kind, &doc.label, amount).await;
    crate::rules::emit(st, ctx.id, "invoice", id, "submitted", &[], &[]).await;
    Ok(true)
}

/// Emailing a purchase order or marking it sent: `true` when it waits for approval instead. An order approved as it
/// is now goes out.
pub async fn gate_po(st: &AppState, ctx: &CompanyCtx, po: &purchasing::Po) -> AppResult<bool> {
    let amount = po.doc.totals().total_aed;
    if po.status != "draft" || !needed(st, ctx, "purchase_order", amount).await? {
        return Ok(false);
    }
    let version = rfc3339(po.updated_at);
    let latest = latest_of(&st.db, ctx, "purchase_order", po.id).await?;
    if latest.is_some_and(|r| r.status == "approved" && r.doc.version == version) {
        return Ok(false);
    }
    let label = format!("{} · {}", po.number, po.doc.input.supplier.name);
    let doc = Submitted { label, amount_aed: amount, version, ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    submit(&mut tx, ctx, "purchase_order", po.id, &doc).await?;
    tx.commit().await?;
    notify_submitted(st, ctx, "purchase_order", &doc.label, amount).await;
    crate::rules::emit(st, ctx.id, "purchase_order", po.id, "submitted", &[], &[]).await;
    Ok(true)
}

pub(crate) async fn latest_of(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
) -> AppResult<Option<Request>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM approval_requests r WHERE r.company_id = $1 AND r.kind = $2 AND r.record_id = $3 \
         ORDER BY r.created_at DESC, r.id DESC LIMIT 1"
    )))
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .fetch_optional(db)
    .await?;
    row.map(|r| decode(ctx, &r)).transpose()
}

/// A change that leaves what was submitted as it is: the latest request of `record`, given or waiting for version `from`,
/// is for version `to`.
pub(crate) async fn carry(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> AppResult<()> {
    let Some(mut r) = latest_of(&mut *db, ctx, kind, record).await?.filter(|r| r.doc.version == rfc3339(from)) else {
        return Ok(());
    };
    r.doc.version = rfc3339(to);
    sqlx::query("UPDATE approval_requests SET data = $3 WHERE id = $1 AND company_id = $2")
        .bind(r.id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "approval_requests", r.id, &r.doc))
        .execute(db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Deciding
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DecisionIn {
    pub comment: Option<String>,
    /// `updated_at` of the request as the approver reviewed it: one submitted again since is refused.
    pub updated_at: Option<String>,
    /// Approving an invoice past its customer's credit: the approver's reason (`statements::credit_check`), else the
    /// one kept with the request.
    pub credit_override_reason: Option<String>,
}

fn kind_text(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "invoice" => ("invoice", "فاتورة"),
        "credit_note" => ("credit note", "إشعار دائن"),
        "purchase_order" => ("purchase order", "أمر شراء"),
        "journal" => ("journal entry", "قيود دفتر اليومية"),
        "dd_collection" => ("direct debit collection", "تحصيل الدفعات عن طريق الخصم المباشر"),
        _ => ("bill that differs from its purchase order", "فاتورة تختلف عن أمر الشراء الخاص بها"),
    }
}

/// Approves or rejects the open request of `record` (one of `kinds`). One decision at a time per record (a lease):
/// approving an invoice issues it, which takes a while.
pub(crate) async fn decide(
    st: &AppState,
    ctx: &CompanyCtx,
    kinds: &[&str],
    record: Uuid,
    parent: Option<Uuid>,
    approve: bool,
    req: DecisionIn,
) -> AppResult<Value> {
    ctx.require(Role::Admin)?;
    let lease = crate::try_lock(&st.db, &format!("approval:{record}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "Someone is deciding on this right now"))?;
    let out = decide_locked(st, ctx, kinds, record, parent, approve, req).await;
    lease.release().await;
    out
}

async fn decide_locked(
    st: &AppState,
    ctx: &CompanyCtx,
    kinds: &[&str],
    record: Uuid,
    parent: Option<Uuid>,
    approve: bool,
    req: DecisionIn,
) -> AppResult<Value> {
    let not_pending = || AppError::conflict("not_pending", "This is not waiting for approval");
    let mut r = None;
    for k in kinds {
        r = r.or(latest_of(&st.db, ctx, k, record).await?);
    }
    let mut r = r.ok_or_else(not_pending)?;
    // A held bill that was rejected stays held (disputed) and can still be approved later.
    if !(r.status == "pending" || (approve && r.kind == "bill" && r.status == "rejected")) {
        return Err(not_pending());
    }
    if r.doc.parent != parent {
        return Err(AppError::not_found());
    }
    if ctx.role != Role::Owner && r.submitted_by == Some(ctx.auth.user_id) {
        return Err(AppError::conflict("own_document", "Another admin or the owner must decide on your own document"));
    }
    let comment = req.comment.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let mut e = Errors::default();
    if approve {
        e.opt_text("comment", &comment, 500);
    } else {
        e.text("comment", comment.as_deref().unwrap_or(""), 1, 500);
    }
    e.finish()?;
    if r.kind == "bill" && req.updated_at.is_none() {
        return Err(AppError::field("updated_at", "required"));
    }
    let reviewed = v::version(&req.updated_at)?.unwrap_or(r.updated_at);
    if reviewed != r.updated_at {
        return Err(changed_request());
    }
    let mut issue = None;
    match r.kind.as_str() {
        "invoice" | "credit_note" => {
            let s = invoices::load_any(st, ctx, record, true).await?;
            if s.issued() {
                return Err(AppError::conflict("conflict", "Already issued"));
            }
            if rfc3339(s.updated_at) != r.doc.version {
                return Err(changed_request());
            }
            if approve {
                issue = Some(s);
            }
        }
        "purchase_order" => {
            let po = purchasing::load(st, ctx, record).await?;
            if po.status != "draft" || rfc3339(po.updated_at) != r.doc.version {
                return Err(changed_request());
            }
        }
        "journal" if approve => {
            let dates = crate::ledger::journal_dates(st, ctx, record).await?;
            crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates).await?;
        }
        "dd_collection" => crate::direct_debits::check_decision(st, ctx, record, &r.doc.version).await?,
        _ => {}
    }
    let status = if approve { "approved" } else { "rejected" };
    r.doc.decision = Some(Decision {
        status: status.into(),
        by: ctx.auth.user_id,
        by_name: ctx.auth.name.clone(),
        at: rfc3339(OffsetDateTime::now_utc()),
        comment: comment.clone(),
    });
    if let Some(invoice) = issue {
        let given = req.credit_override_reason.as_deref().map(str::trim).filter(|x| !x.is_empty());
        let reason = given.map(str::to_owned).or_else(|| r.doc.credit_override_reason.clone());
        Box::pin(invoices::issue_loaded(st, ctx, invoice, None, reason.as_deref(), Some(&mut r), None, None)).await?;
    } else {
        // An approved journal posts. Check that the books were not closed meanwhile.
        let mut tx = ctx.begin(&st.db).await?;
        if matches!(r.kind.as_str(), "invoice" | "credit_note") {
            check_draft(&mut tx, ctx, record, &r.doc).await?;
        } else if r.kind == "bill" {
            let bill = crate::expenses::load_locked(&mut tx, ctx, record, false).await?;
            // A rejected request can be released later, but never after a new revision superseded it.
            let latest = latest_of(&mut *tx, ctx, "bill", record).await?;
            if !matches_bill(&r, &bill) || latest.is_none_or(|current| current.id != r.id) {
                return Err(changed_request());
            }
        }
        r.finish(&mut tx, ctx, approve).await?;
        tx.commit().await?;
    }
    if approve && matches!(r.kind.as_str(), "purchase_order") {
        crate::rules::emit(st, ctx.id, "purchase_order", record, "approved", &[], &[]).await;
    }
    notify_decided(st, ctx, &r, approve, comment.as_deref()).await;
    Ok(r.summary())
}

// ---------------------------------------------------------------------------
// Notices
// ---------------------------------------------------------------------------

fn link(st: &AppState, ctx: &CompanyCtx) -> String {
    format!("{}/c/{}/approvals", st.cfg.public_url, ctx.id)
}

/// Emails the owner and admins (not the submitter) about a new request, in the background.
pub async fn notify_submitted(st: &AppState, ctx: &CompanyCtx, kind: &str, label: &str, amount_aed: Decimal) {
    notify_submitted_by(st, ctx, ctx.maker().0, kind, label, amount_aed).await
}

/// The same for a document `by` entered, whoever's action submits it.
pub(crate) async fn notify_submitted_by(
    st: &AppState,
    ctx: &CompanyCtx,
    by: Uuid,
    kind: &str,
    label: &str,
    amount_aed: Decimal,
) {
    let rows: Result<Vec<(String, String)>, _> = sqlx::query_as(
        "SELECT u.email, s.name FROM memberships m JOIN users u ON u.id = m.user_id JOIN users s ON s.id = $2 \
         WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) \
         AND m.role IN ('owner', 'admin') AND m.user_id <> $2",
    )
    .bind(ctx.id)
    .bind(by)
    .fetch_all(&st.db)
    .await;
    let Ok(rows) = rows else { return };
    let (to, names): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    let Some(who) = names.first() else { return };
    let (en, ar) = kind_text(kind);
    let (total, link) = (grouped(amount_aed), link(st, ctx));
    let subject = format!("To approve: {en} · {label} · AED {total} / للموافقة");
    let body = format!(
        "{who} sent this for approval: {en} · {label} · AED {total}.\nReview it here:\n{link}\n\n\
         {who} أرسل هذا للموافقة: {ar} · {label} · {total} درهم إماراتي.\nاطلع عليها هنا:\n{link}{footer}",
        footer = mail::FOOTER,
    );
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), to, subject, body);
}

async fn notify_decided(st: &AppState, ctx: &CompanyCtx, r: &Request, approved: bool, comment: Option<&str>) {
    let Some(uid) = r.submitted_by.filter(|u| *u != ctx.auth.user_id) else { return };
    let Ok(Some(email)) = mail::member_email(&st.db, ctx.id, uid).await else { return };
    let (en, ar) = kind_text(&r.kind);
    let (who, label, total) = (&ctx.auth.name, &r.doc.label, grouped(r.doc.amount_aed));
    let why = comment.map(|c| format!("\n“{c}”\n")).unwrap_or_default();
    let (subject, en_text, ar_text) = if approved {
        (
            format!("Approved: {en} · {label} · AED {total} / معتمد"),
            format!("{who} approved your {en} · {label} · AED {total}."),
            format!("{who} وافق على {ar} · {label} · {total} درهم إماراتي."),
        )
    } else {
        (
            format!("Rejected: {en} · {label} · AED {total} / مرفوض"),
            format!("{who} rejected your {en} · {label} · AED {total}."),
            format!("{who} رفض طلبك {ar} · {label} · {total} درهم إماراتي."),
        )
    };
    let link = link(st, ctx);
    let body = format!("{en_text}{why}\n{link}\n\n{ar_text}\n{link}{}", mail::FOOTER);
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), vec![email], subject, body);
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// Pending requests of the kinds this member sees (and the rejected ones of the last 30 days), whose record is
/// still there to act on: a draft invoice or order, a journal, a bill.
pub async fn queue(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS}, u.name AS submitted_by_name FROM approval_requests r LEFT JOIN users u ON u.id = r.submitted_by \
         WHERE r.company_id = $1 AND (r.status = 'pending' OR (r.status = 'rejected' AND r.updated_at > now() - interval '30 days')) \
         AND CASE r.kind \
           WHEN 'purchase_order' THEN EXISTS (SELECT 1 FROM purchase_orders p WHERE p.id = r.record_id AND p.status = 'draft') \
           WHEN 'journal' THEN EXISTS (SELECT 1 FROM journals j WHERE j.id = r.record_id) \
           WHEN 'bill' THEN EXISTS (SELECT 1 FROM expenses e WHERE e.id = r.record_id AND e.deleted_at IS NULL) \
             AND NOT EXISTS (SELECT 1 FROM approval_requests newer WHERE newer.company_id = r.company_id \
               AND newer.kind = r.kind AND newer.record_id = r.record_id AND (newer.created_at, newer.id) > (r.created_at, r.id)) \
           WHEN 'dd_collection' THEN EXISTS (SELECT 1 FROM dd_collections c WHERE c.id = r.record_id \
             AND c.status = 'pending_approval') \
           ELSE EXISTS (SELECT 1 FROM invoices i WHERE i.id = r.record_id AND i.status = 'draft' AND i.deleted_at IS NULL) \
         END \
         ORDER BY r.status DESC, r.created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for row in &rows {
        let r = decode(ctx, row)?;
        if !sees(ctx, &r.kind) {
            continue;
        }
        let mut j = r.summary();
        j["submitted_by_name"] = json!(row.get::<Option<String>, _>("submitted_by_name"));
        j["can_decide"] =
            json!(ctx.role >= Role::Admin && (ctx.role == Role::Owner || r.submitted_by != Some(ctx.auth.user_id)));
        j["mine"] = json!(r.submitted_by == Some(ctx.auth.user_id));
        out.push(j);
    }
    Ok(out)
}

/// Pending requests this member can decide (the navigation badge).
pub async fn to_decide(st: &AppState, ctx: &CompanyCtx) -> AppResult<i64> {
    if ctx.role < Role::Admin {
        return Ok(0);
    }
    Ok(queue(st, ctx).await?.iter().filter(|r| r["status"] == "pending" && r["can_decide"] == true).count() as i64)
}

async fn get_queue(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    Ok(Json(json!({ "settings": purchasing::settings(&st, &ctx).await?, "requests": queue(&st, &ctx).await? })))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(s): Input<ApprovalSettings>,
) -> AppResult<Json<ApprovalSettings>> {
    Ok(Json(purchasing::save_settings(&st, &ctx, s).await?))
}

async fn invoice_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["invoice", "credit_note"], id, None, true, req).await?))
}

async fn invoice_reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["invoice", "credit_note"], id, None, false, req).await?))
}

async fn po_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["purchase_order"], id, None, true, req).await?))
}

async fn po_reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["purchase_order"], id, None, false, req).await?))
}

async fn journal_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["journal"], id, None, true, req).await?))
}

async fn journal_reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["journal"], id, None, false, req).await?))
}

async fn bill_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, po, bill)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["bill"], bill, Some(po), true, req).await?))
}

async fn bill_reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, po, bill)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, &["bill"], bill, Some(po), false, req).await?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/approvals", get(get_queue))
        .route("/api/companies/{cid}/approvals/settings", put(put_settings))
        .route("/api/companies/{cid}/invoices/{id}/approve", post(invoice_approve))
        .route("/api/companies/{cid}/invoices/{id}/reject", post(invoice_reject))
        .route("/api/companies/{cid}/purchase-orders/{id}/approve", post(po_approve))
        .route("/api/companies/{cid}/purchase-orders/{id}/reject", post(po_reject))
        .route("/api/companies/{cid}/purchase-orders/{id}/bills/{bill}/approve", post(bill_approve))
        .route("/api/companies/{cid}/purchase-orders/{id}/bills/{bill}/reject", post(bill_reject))
        .route("/api/companies/{cid}/ledger/journals/{id}/approve", post(journal_approve))
        .route("/api/companies/{cid}/ledger/journals/{id}/reject", post(journal_reject))
}
