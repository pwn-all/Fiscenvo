//! A review queue for records that did not come from an accountant at the keyboard: an API token, the
//! assistant, an import, an automation rule, or a member below accountant. The note is sealed. The audit
//! log stores the kind and the record id only.

use axum::extract::{Path, Query, State};
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::access::{self, Area};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Note {
    by: Uuid,
    at: String,
    text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Data {
    flagged_by: String,
    reason: Option<String>,
    notes: Vec<Note>,
    reviewed_by: Option<Uuid>,
    reviewed_at: Option<String>,
    /// How often what a review looks at changed since it was flagged (`changed`): a review is of one revision.
    #[serde(skip_serializing_if = "is_zero")]
    revision: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "review_items.data",
    aad: "review_items",
    select: "SELECT record_id AS id, data FROM review_items WHERE company_id = $1",
    update: "UPDATE review_items SET data = $2 WHERE record_id = $1",
}];

/// The area a review kind belongs to. Unknown kinds are not listed.
pub fn area_of(kind: &str) -> Option<Area> {
    Some(match kind {
        "invoice" => Area::Sales,
        "expense" => Area::Purchases,
        "journal" => Area::Accounting,
        "bank_transaction" => Area::Bank,
        "payroll_run" => Area::Payroll,
        _ => return None,
    })
}

/// Flags `record` when it was written by a token, by `via` (agent, import, rule), or by a member below
/// accountant. An accountant at the keyboard is not flagged. A second flag on the same record is a no-op.
pub async fn consider(st: &AppState, ctx: &CompanyCtx, kind: &str, record: Uuid, via: Option<&str>) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    consider_in(&mut tx, ctx, kind, record, via).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn consider_in(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
    via: Option<&str>,
) -> AppResult<()> {
    let why = if let Some(via) = via {
        via.to_string()
    } else if ctx.auth.token.is_some() {
        "token".into()
    } else if ctx.role < Role::Accountant {
        "role".into()
    } else {
        return Ok(());
    };
    if area_of(kind).is_none() {
        return Ok(());
    }
    let data = Data { flagged_by: why, ..Default::default() };
    let inserted = sqlx::query(
        "INSERT INTO review_items (company_id, kind, record_id, data) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id, kind, record_id) DO NOTHING",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .bind(seal_doc(&ctx.dek, "review_items", record, &data))
    .execute(&mut *db)
    .await?
    .rows_affected();
    if inserted == 1 {
        ctx.audit_tx(db, "review.flagged", json!({ "kind": kind, "record_id": record })).await?;
    }
    Ok(())
}

/// What a review looked at: a document's amounts, tax, party, accounts and dates, on the document or one of its lines.
const MATERIAL: &[&str] = &[
    // amounts
    "amount",
    "net_amount",
    "vat_amount",
    "import_value",
    "customs_value_aed",
    "quantity",
    "unit_price",
    "discount_percent",
    "percent",
    "charge",
    "keep_split_signs",
    "rate",
    "on_behalf",
    "retention",
    "advance_recovery",
    "margin_cost",
    "currency",
    "exchange_rate",
    // tax
    "vat",
    "customs_release",
    "employee_benefit",
    "treatment",
    "tax_category",
    "exemption_code",
    "rc_goods_type",
    "customs",
    "recoverable_percent",
    "private_percent",
    "attribution",
    "deductibility",
    "credit_note",
    "debit_note",
    "kind",
    "transaction_flags",
    "emirate",
    // whether it is paid in cash: above the limit its input tax is not recovered (`ExpenseData::cash_share`)
    "intended_payment_method",
    "paid_in_cash",
    // where it is booked, and what of it is deducted
    "category",
    "account",
    "capitalize",
    "class_id",
    "asset_class",
    "deposit",
    "lease_id",
    "connected_person",
    // party
    "supplier_name",
    "supplier_trn",
    "supplier_country",
    "customer_id",
    "principal_id",
    // dates
    "date",
    "issue_date",
    "due_date",
    "supply_date",
    "received_on",
    "vat_date",
    "service_start",
    "service_end",
    "period_start",
    "period_end",
    "customs_cleared_on",
    "rc_declared_on",
];

/// Whether two versions of a document differ in what a review looked at. Payments, matches, notes, files and tags are
/// recorded on it without changing it.
fn material(before: &Value, after: &Value) -> bool {
    let amount = |v: &Value| v.as_str().and_then(|s| s.parse::<rust_decimal::Decimal>().ok());
    crate::revisions::diff(before, after).iter().any(|c| {
        let path = c["field"].as_str().unwrap_or_default();
        let field = match path.strip_prefix("input.").unwrap_or(path).split('.').collect::<Vec<_>>()[..] {
            // A bank line's accounts (`splits`) and what a match booked beside its documents (`difference`).
            ["lines" | "adjustments" | "splits", _, field, ..] | ["difference", field, ..] => field,
            [field, ..] => field,
            [] => return false,
        };
        // The same amount written another way ("100", "100.00") is no change.
        let same = amount(&c["old"]).is_some_and(|a| amount(&c["new"]) == Some(a));
        // Recording a payment fills these in; another way or account it was paid from moves the money. A purchase that does
        // not say how it was paid was paid by the bank (`ledger::paid_from`).
        let elsewhere = c["new"].as_str().is_some_and(|m| ["cash", "employee", "marketplace"].contains(&m));
        let repaid = ["payment_method", "paid_account"].contains(&field)
            && !c["new"].is_null()
            && (!c["old"].is_null() || field == "payment_method" && elsewhere);
        (MATERIAL.contains(&field) || repaid) && !same
    })
}

/// A flagged document whose amounts, tax, party, accounts or dates change is another revision to review, and a reviewed
/// one needs review again, whoever or whatever changed it; its notes stay. `kind`: the kind of its history, in whose write
/// this is called (`revisions::record`).
pub(crate) async fn changed(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    record: Uuid,
    before: &Value,
    after: &Value,
) -> AppResult<()> {
    let kind = match kind {
        "expenses" => "expense",
        "invoices" => "invoice",
        "bank_transactions" => "bank_transaction",
        _ => return Ok(()),
    };
    if !material(before, after) {
        return Ok(());
    }
    let row: Option<(Vec<u8>, bool)> = sqlx::query_as(
        "SELECT data, open FROM review_items WHERE company_id = $1 AND kind = $2 AND record_id = $3 FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .fetch_optional(&mut *db)
    .await?;
    let Some((sealed, was_open)) = row else { return Ok(()) };
    let mut data: Data = open_doc(&ctx.dek, "review_items", record, &sealed)?;
    (data.reviewed_by, data.reviewed_at) = (None, None);
    data.revision = data.revision.saturating_add(1);
    sqlx::query(
        "UPDATE review_items SET data = $4, open = true WHERE company_id = $1 AND kind = $2 AND record_id = $3",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(record)
    .bind(seal_doc(&ctx.dek, "review_items", record, &data))
    .execute(&mut *db)
    .await?;
    if was_open {
        return Ok(());
    }
    ctx.audit_tx(db, "review.reopened", json!({ "kind": kind, "record_id": record })).await
}

/// Drops flags of records that have been purged. The trash holds no company key, so this matches the id only.
pub async fn forget(db: &sqlx::PgPool, ids: &[Uuid]) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM review_items WHERE record_id = ANY($1)").bind(ids).execute(db).await?;
    Ok(())
}

/// The member's role reaches the record's area and no restriction closes it (payroll is for owners and admins).
fn sees(ctx: &CompanyCtx, kind: &str, write: bool) -> bool {
    area_of(kind).is_some_and(|a| access::Scope::In(a, &[]).allows_member(ctx.role, &ctx.limits, write))
}

/// A record in the trash is not to be reviewed (its entry is back when it is restored), nor is a deleted one.
macro_rules! live {
    () => {
        " AND (r.kind <> 'expense' OR EXISTS (SELECT 1 FROM expenses x WHERE x.id = r.record_id AND x.deleted_at IS NULL)) \
          AND (r.kind <> 'invoice' OR EXISTS (SELECT 1 FROM invoices x WHERE x.id = r.record_id AND x.deleted_at IS NULL)) \
          AND (r.kind <> 'bank_transaction' OR EXISTS (SELECT 1 FROM bank_transactions x WHERE x.id = r.record_id AND x.voided_at IS NULL)) \
          AND (r.kind <> 'payroll_run' OR EXISTS (SELECT 1 FROM payroll_runs x WHERE x.id = r.record_id))"
    };
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListQuery {
    open: Option<bool>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    let open = q.open.unwrap_or(true);
    let rows = sqlx::query(concat!(
        "SELECT kind, record_id, open, created_at, data FROM review_items r \
         WHERE company_id = $1 AND ($2 = false OR open)",
        live!(),
        " ORDER BY created_at",
    ))
    .bind(ctx.id)
    .bind(open)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        let kind: String = r.get("kind");
        if !sees(&ctx, &kind, false) {
            continue;
        }
        let id: Uuid = r.get("record_id");
        let data: Data = open_doc(&ctx.dek, "review_items", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        out.push(json!({
            "kind": kind, "record_id": id, "open": r.get::<bool, _>("open"),
            "flagged_by": data.flagged_by, "reason": data.reason, "notes": data.notes,
            "reviewed_by": data.reviewed_by, "reviewed_at": data.reviewed_at, "revision": data.revision,
            "created_at": rfc3339(r.get("created_at")),
        }));
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateIn {
    reviewed: Option<bool>,
    note: Option<String>,
    mention: Option<Uuid>,
    /// With `reviewed`: the revision looked at.
    revision: Option<u32>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, id)): Path<(Uuid, String, Uuid)>,
    Input(req): Input<UpdateIn>,
) -> AppResult<Json<Value>> {
    area_of(&kind).ok_or_else(AppError::not_found)?;
    if !sees(&ctx, &kind, true) {
        return Err(access::restricted());
    }
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query(
        "SELECT data, open FROM review_items WHERE company_id = $1 AND kind = $2 AND record_id = $3 FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(&kind)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let mut data: Data = open_doc(&ctx.dek, "review_items", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    if req.reviewed == Some(true) && req.revision.is_some_and(|seen| seen != data.revision) {
        return Err(v::record_changed());
    }
    let mut e = Errors::default();
    if let Some(text) = req.note.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        if text.chars().count() > 2000 {
            e.add("note", "too_long");
        }
        e.finish()?;
        data.notes.push(Note { by: ctx.auth.user_id, at: rfc3339(OffsetDateTime::now_utc()), text: text.to_string() });
    } else {
        e.finish()?;
    }
    let open = if req.reviewed == Some(true) {
        data.reviewed_by = Some(ctx.auth.user_id);
        data.reviewed_at = Some(rfc3339(OffsetDateTime::now_utc()));
        false
    } else {
        row.get::<bool, _>("open")
    };
    sqlx::query("UPDATE review_items SET data = $4, open = $5 WHERE company_id = $1 AND kind = $2 AND record_id = $3")
        .bind(ctx.id)
        .bind(&kind)
        .bind(id)
        .bind(seal_doc(&ctx.dek, "review_items", id, &data))
        .bind(open)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if req.reviewed == Some(true) {
        ctx.audit(&st.db, "review.reviewed", json!({ "kind": kind, "record_id": id })).await;
    }
    if let Some(who) = req.mention {
        crate::crm::ensure_task(
            &st,
            &ctx,
            &format!("review:{kind}:{id}:{who}"),
            "Review note mentions you",
            crate::invoices::today(),
            Some(who),
        )
        .await?;
    }
    Ok(Json(json!({
        "kind": kind, "record_id": id, "open": open, "reviewed_by": data.reviewed_by,
        "reviewed_at": data.reviewed_at, "revision": data.revision, "notes": data.notes,
    })))
}

/// Open items this member can see: kinds only, nothing decrypted.
async fn open_count(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    if ctx.role < Role::Viewer {
        return Ok(0);
    }
    let kinds: Vec<String> =
        sqlx::query_scalar(concat!("SELECT kind FROM review_items r WHERE company_id = $1 AND open", live!()))
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    Ok(kinds.iter().filter(|k| sees(ctx, k, false)).count())
}

/// The nav badge (`GET /review/count`): read on every page change, so a count, not the records (an auditor's reads of
/// records are logged; a count is polling, `CompanyCtx` extractor).
async fn count(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "open": open_count(&st, &ctx).await? })))
}

/// Open items this member can see, as one bell line (a count, no record body).
pub async fn bell(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let n = open_count(st, ctx).await?;
    if n == 0 {
        return Ok(Vec::new());
    }
    Ok(vec![json!({
        "code": "review_open", "n": n, "tone": "warn",
        "href": format!("/c/{}/review", ctx.id),
    })])
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/review", get(list))
        .route("/api/companies/{cid}/review/count", get(count))
        .route("/api/companies/{cid}/review/{kind}/{id}", axum::routing::put(update))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_of_amounts_tax_party_or_dates_needs_review_again() {
        let doc = json!({ "date": "2026-12-01", "net_amount": "100", "supplier_name": "Gulf Paper", "notes": "a",
                          "category": "office", "payment_method": "cash", "paid_account": null, "capitalize": false,
                          "intended_payment_method": "bank_transfer", "paid_in_cash": false, "connected_person": false, "lease_id": null, "payments": [],
                          "lines": [{ "treatment": "standard", "net_amount": "100", "account": null, "project_id": null }] });
        let with = |path: &str, v: Value| {
            let mut d = doc.clone();
            *d.pointer_mut(path).unwrap() = v;
            d
        };
        for (path, v) in [
            ("/date", json!("2026-12-02")),
            ("/net_amount", json!("900")),
            ("/supplier_name", json!("Desert Ink")),
            ("/lines/0/treatment", json!("exempt")),
            ("/lines/0/net_amount", json!("100.01")),
            ("/category", json!("entertainment")),
            ("/lines/0/account", json!("6100")),
            ("/capitalize", json!(true)),
            ("/connected_person", json!(true)),
            ("/lease_id", json!("l")),
            ("/payment_method", json!("employee")),
            ("/intended_payment_method", json!("cash")),
            ("/paid_in_cash", json!(true)),
        ] {
            assert!(material(&doc, &with(path, v)), "{path}");
        }
        for (path, v) in [
            ("/net_amount", json!("100.00")),
            ("/notes", json!("b")),
            ("/payments", json!([{ "date": "2026-12-03", "amount": "100" }])),
            ("/lines/0/project_id", json!("p")),
            ("/paid_account", json!("1010")),
        ] {
            assert!(!material(&doc, &with(path, v)), "{path}");
        }
        // A bank line of AED 50: 30 on one account and 20 on another, or income with its VAT treatment.
        let line = |a: &str, b: &str, account: &str, vat: &str, note: &str| {
            json!({ "amount": "-50", "account": null, "splits": [{ "account": "6100", "amount": a, "note": note },
                    { "account": account, "amount": b, "vat": vat, "dims": { "x": "100" } }], "links": [{ "amount": "1" }] })
        };
        let was = line("30", "20", "6200", "exempt", "a");
        assert!(material(&was, &line("20", "30", "6200", "exempt", "a")), "AED 10 moved to the other account");
        assert!(material(&was, &line("30", "20", "6300", "exempt", "a")));
        assert!(material(&was, &line("30", "20", "6200", "zero", "a")));
        assert!(!material(&was, &line("30.00", "20", "6200", "exempt", "b")));
        let gap = |amount: &str| json!({ "difference": { "account": "7100", "amount": amount } });
        assert!(material(&gap("1"), &gap("2")));
        assert!(material(&json!({ "account": "4000", "vat": "exempt" }), &json!({ "account": "4000", "vat": "zero" })));
        // A sales document keeps its fields under `input`.
        let invoice =
            |price: &str, status: &str| json!({ "input": { "lines": [{ "unit_price": price }] }, "status": status });
        assert!(
            material(&invoice("10", "a"), &invoice("11", "a")) && !material(&invoice("10", "a"), &invoice("10", "b"))
        );
        let less = |charge: bool| json!({ "input": { "adjustments": [{ "amount": "100", "charge": charge }] } });
        assert!(material(&less(false), &less(true)), "an allowance that became a charge");
    }
}
