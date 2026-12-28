//! Amendment history. Every change to a recorded entry or to tax-relevant master data keeps who, when,
//! the previous and the new version, sealed with the company key (FTA Tax Accounting Software checklist:
//! amendments "capturing the person, date, previous entry and current entry"). The plaintext audit log
//! keeps identifiers only. Written in the transaction of the change itself, so neither exists without the
//! other. See docs/LEDGER.md "Amendments".

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::{Json, Router, routing::get};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::company::{CompanyCtx, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::{AppState, rfc3339};

/// Kinds `track` reads itself: the kind (the record's table, or a kind of record in it), the AAD prefix of its sealed rows and the SQL
/// that locks and reads the stored version for `$1` = record id, `$2` = company id. Company-wide settings
/// use the company id as record id.
const TRACKED: [(&str, &str, &str); 22] = [
    ("expenses", "expenses", "SELECT data FROM expenses WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    ("invoices", "invoices", "SELECT data FROM invoices WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    ("customers", "customers", "SELECT data FROM customers WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    ("items", "items", "SELECT data FROM items WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    (
        "bank_transactions",
        "bank_transactions",
        "SELECT data FROM bank_transactions WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    ("companies", "companies", "SELECT data FROM companies WHERE id = $1 AND id = $2 FOR NO KEY UPDATE"),
    (
        "ct_profiles",
        "ct-profiles",
        "SELECT data FROM ct_profiles WHERE company_id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "ledger_settings",
        "ledger_settings",
        "SELECT data FROM ledger_settings WHERE company_id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    // Supplier profiles (bank details included) and their checks (FTA Decision 13/2026), and the records whose changes
    // move money or decide who approves (B046): employees' pay and bank details, bank rules that book lines on their
    // own, approval thresholds, recurring invoices, purchase orders.
    ("suppliers", "suppliers", "SELECT data FROM suppliers WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    (
        "supplier_checks",
        "supplier_checks",
        "SELECT data FROM supplier_checks WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "supplier_check_settings",
        "supplier_check_settings",
        "SELECT data FROM supplier_check_settings WHERE company_id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    ("employees", "employees", "SELECT data FROM employees WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    ("bank_rules", "bank_rules", "SELECT data FROM bank_rules WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    // Bank facilities: their terms decide what accrues and what a line repays (B082-B084).
    (
        "bank_facilities",
        "bank_facilities",
        "SELECT data FROM bank_facilities WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "purchasing_settings",
        "purchasing_settings",
        "SELECT data FROM purchasing_settings WHERE company_id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "payment_batch_settings",
        "payment_batch_settings",
        "SELECT data FROM payment_batch_settings WHERE company_id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    ("recurring", "recurring", "SELECT data FROM recurring WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    // Recurring bills and journals: the same table, each kind under its own area (`access::kind_area`).
    ("recurring_bills", "recurring", "SELECT data FROM recurring WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE"),
    (
        "recurring_journals",
        "recurring",
        "SELECT data FROM recurring WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "purchase_orders",
        "purchase_orders",
        "SELECT data FROM purchase_orders WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    // Sales orders (what credit control holds) and draft payroll runs (what is about to be paid).
    (
        "sales_orders",
        "sales_orders",
        "SELECT data FROM sales_orders WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
    (
        "payroll_runs",
        "payroll_runs",
        "SELECT data FROM payroll_runs WHERE id = $1 AND company_id = $2 FOR NO KEY UPDATE",
    ),
];

/// Every kind with a history (the API answers only these): the tracked ones plus those whose callers
/// pass both versions to `record`.
pub const KINDS: [&str; 24] = [
    "expenses",
    "invoices",
    "customers",
    "items",
    "bank_transactions",
    "companies",
    "ct_profiles",
    "fixed_assets",
    "ledger_settings",
    "tax_settings",
    "suppliers",
    "supplier_checks",
    "supplier_check_settings",
    "employees",
    "bank_rules",
    "bank_facilities",
    "purchasing_settings",
    "payment_batch_settings",
    "recurring",
    "purchase_orders",
    "recurring_bills",
    "recurring_journals",
    "sales_orders",
    "payroll_runs",
];

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "revisions.data",
    aad: "revisions",
    select: "SELECT id, data FROM revisions WHERE company_id = $1",
    update: "UPDATE revisions SET data = $2 WHERE id = $1",
}];

/// Keeps `before` → `after` as a revision of `kind:id` when they differ. `before` is `None` when there was
/// no stored version yet (settings saved for the first time). Call inside the transaction of the write
/// (`ctx.begin`), so the revision is sealed with the key the record is.
pub async fn record<B: Serialize, A: Serialize>(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    kind: &'static str,
    id: Uuid,
    before: Option<&B>,
    after: &A,
) -> AppResult<()> {
    debug_assert!(KINDS.contains(&kind), "unknown revision kind {kind}");
    let (before, after) = (json!(before), json!(after));
    if before == after {
        return Ok(());
    }
    let rid = Uuid::now_v7();
    let via = ctx.auth.token.as_ref().map(|t| t.name.clone());
    let doc = json!({ "before": before, "after": after, "via": via });
    sqlx::query(
        "INSERT INTO revisions (id, company_id, kind, record_id, user_id, data) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(rid)
    .bind(ctx.id)
    .bind(kind)
    .bind(id)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, "revisions", rid, &doc))
    .execute(&mut *db)
    .await?;
    if before.is_null() {
        return Ok(());
    }
    crate::review::changed(db, ctx, kind, id, &before, &after).await
}

/// Locks the stored version of `kind:id` and records it with `after` as a revision when they differ. Call
/// inside the transaction of the write, before the write.
pub async fn track<A: Serialize>(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    kind: &'static str,
    id: Uuid,
    after: &A,
) -> AppResult<()> {
    let &(_, aad, sql) = TRACKED.iter().find(|(k, ..)| *k == kind).expect("tracked kind");
    let stored: Option<Vec<u8>> = sqlx::query_scalar(sql).bind(id).bind(ctx.id).fetch_optional(&mut *db).await?;
    let before = stored.map(|d| open_doc::<Value>(&ctx.dek, aad, id, &d)).transpose()?;
    record(db, ctx, kind, id, before.as_ref(), after).await
}

/// The versions of `kind:id` its changes replaced, oldest first, each with when it was replaced.
pub(crate) async fn versions<T: serde::de::DeserializeOwned>(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    id: Uuid,
) -> AppResult<Vec<(time::OffsetDateTime, T)>> {
    let rows = sqlx::query(
        "SELECT id, created_at, data FROM revisions WHERE company_id = $1 AND kind = $2 AND record_id = $3 \
         ORDER BY created_at, id",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &rows {
        let rid: Uuid = r.get("id");
        let mut doc: Value = open_doc(&ctx.dek, "revisions", rid, r.get::<Vec<u8>, _>("data").as_slice())?;
        if !doc["before"].is_null() {
            let before = serde_json::from_value(doc["before"].take()).map_err(|e| AppError::internal(e.to_string()))?;
            out.push((r.get("created_at"), before));
        }
    }
    Ok(out)
}

/// Revisions go with their record when it is deleted for good (trash purge).
pub async fn forget(db: &sqlx::PgPool, ids: &[Uuid]) -> AppResult<()> {
    if !ids.is_empty() {
        sqlx::query("DELETE FROM revisions WHERE record_id = ANY($1)").bind(ids).execute(db).await?;
    }
    Ok(())
}

/// Changed fields between two versions as dotted paths (`lines.0.quantity`), with the old and the new
/// value (`null` where a field is absent).
pub fn diff(before: &Value, after: &Value) -> Vec<Value> {
    let (mut old, mut new) = (BTreeMap::new(), BTreeMap::new());
    flatten(String::new(), before, &mut old);
    flatten(String::new(), after, &mut new);
    let mut fields: Vec<&String> = old.keys().chain(new.keys()).collect();
    fields.sort();
    fields.dedup();
    fields
        .into_iter()
        .filter_map(|f| {
            let (o, n) = (old.get(f).unwrap_or(&Value::Null), new.get(f).unwrap_or(&Value::Null));
            (o != n).then(|| json!({ "field": f, "old": o, "new": n }))
        })
        .collect()
}

fn flatten(path: String, v: &Value, out: &mut BTreeMap<String, Value>) {
    let join = |k: &str| if path.is_empty() { k.to_string() } else { format!("{path}.{k}") };
    match v {
        Value::Object(m) => m.iter().for_each(|(k, v)| flatten(join(k), v, out)),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| flatten(join(&i.to_string()), v, out)),
        _ if path.is_empty() => {} // no stored version
        _ => {
            out.insert(path, v.clone());
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/history/{kind}/{id}", get(history))
}

/// The amendments of a period across records (`GET /audit/amendments`): kind, record, who, when and the changed fields,
/// newest first, `limit` of them before `before` (a revision id), or the whole period as a sealed CSV or JSON file
/// (`format`). Owners, admins and auditors, and only the kinds of record their access reaches (FTA RD 3.2.3:
/// "reconstruct the events").
pub(crate) async fn amendments(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<crate::team::AuditQuery>,
) -> AppResult<axum::response::Response> {
    use axum::response::IntoResponse;
    ctx.require_audit_reader()?;
    let f = q.filter()?;
    let kind = q.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if kind.is_some_and(|k| !KINDS.contains(&k)) {
        return Err(AppError::field("kind", "invalid"));
    }
    let before = q.before.as_deref().map(|b| b.parse::<Uuid>().map_err(|_| AppError::field("before", "invalid")));
    let reached: Vec<&str> = KINDS
        .iter()
        .copied()
        .filter(|k| crate::access::kind_area(k).is_none_or(|a| ctx.reaches(a, false)))
        .filter(|k| kind.is_none_or(|x| x == *k))
        .collect();
    let export = q.format.is_some();
    let limit = if export { crate::team::EXPORT_MAX + 1 } else { f.limit };
    let rows = sqlx::query(
        "SELECT r.id, r.kind, r.record_id, r.created_at, r.user_id, r.data, u.name FROM revisions r \
         LEFT JOIN users u ON u.id = r.user_id WHERE r.company_id = $1 AND r.kind = ANY($2) \
         AND ($3::timestamptz IS NULL OR r.created_at >= $3) AND ($4::timestamptz IS NULL OR r.created_at < $4) \
         AND ($5::uuid IS NULL OR r.user_id = $5) AND ($6::uuid IS NULL OR r.record_id = $6) \
         AND ($7::uuid IS NULL OR r.id < $7) \
         AND ($9::boolean OR r.kind <> 'invoices' OR NOT EXISTS \
           (SELECT 1 FROM invoices i WHERE i.id = r.record_id AND i.company_id = r.company_id AND i.kind = 'self_billed')) \
         ORDER BY r.id DESC LIMIT $8",
    )
    .bind(ctx.id)
    .bind(&reached)
    .bind(f.from)
    .bind(f.to)
    .bind(f.user)
    .bind(f.record)
    .bind(before.transpose()?)
    .bind(limit)
    // A self-billed invoice is a purchase: its amendments need the purchases area too (as `history`).
    .bind(ctx.reaches(crate::access::Area::Purchases, false))
    .fetch_all(&st.db)
    .await?;
    if rows.len() as i64 > crate::team::EXPORT_MAX {
        return Err(AppError::conflict("too_many", "More than 100,000 amendments: export a shorter period"));
    }
    let list = rows
        .iter()
        .map(|r| {
            let rid: Uuid = r.get("id");
            let doc: Value = open_doc(&ctx.dek, "revisions", rid, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok(json!({
                "id": rid,
                "at": rfc3339(r.get("created_at")),
                "kind": r.get::<String, _>("kind"),
                "record_id": r.get::<Uuid, _>("record_id"),
                "user_id": r.get::<Option<Uuid>, _>("user_id"),
                "user": r.get::<Option<String>, _>("name"),
                "via": doc["via"],
                "changes": diff(&doc["before"], &doc["after"]),
            }))
        })
        .collect::<AppResult<Vec<Value>>>()?;
    let Some(format) = q.format.as_deref() else { return Ok(Json(list).into_response()) };
    // One row per changed field, oldest first: what a spreadsheet reads.
    let rows: Vec<Value> = list
        .iter()
        .rev()
        .flat_map(|a| {
            a["changes"].as_array().cloned().unwrap_or_default().into_iter().map(move |c| {
                json!({ "at": a["at"], "kind": a["kind"], "record_id": a["record_id"], "user": a["user"], "via": a["via"],
                        "field": c["field"], "old": c["old"], "new": c["new"] })
            })
        })
        .collect();
    let (name, dates) = crate::team::export_name("amendments", &f);
    let columns = ["at", "kind", "record_id", "user", "via", "field", "old", "new"];
    let dates = (dates.0.as_deref(), dates.1.as_deref());
    let file = crate::return_file::sealed_list(&st, &ctx, (format, &name, "amendments"), dates, &columns, rows).await?;
    ctx.audit(&st.db, "audit.amendments_exported", json!({ "format": format })).await;
    Ok(file)
}

/// The amendments of one record, newest first: who, when, through which API token or connector, and
/// the changed fields. Readable by a member who may see the record's area, like the record itself.
async fn history(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind, id)): Path<(Uuid, String, Uuid)>,
) -> AppResult<Json<Vec<Value>>> {
    if !KINDS.contains(&kind.as_str()) {
        return Err(AppError::not_found());
    }
    // As the record's own pages: an employee's pay history is for members who reach payroll, whatever else they reach.
    let area = crate::access::kind_area(&kind).map(|a| crate::access::Scope::In(a, &[]));
    if area.is_some_and(|s| !s.allows_member(ctx.role, &ctx.limits, false)) {
        return Err(crate::access::restricted());
    }
    if kind == "invoices" {
        crate::invoices::need_purchases_of(&st, &ctx, id, false).await?;
    }
    // shortcut: one record's whole history in one answer; page it if records get thousands of edits.
    let rows = sqlx::query(
        "SELECT r.id, r.created_at, r.user_id, r.data, u.name FROM revisions r LEFT JOIN users u ON u.id = r.user_id \
         WHERE r.company_id = $1 AND r.kind = $2 AND r.record_id = $3 ORDER BY r.created_at DESC, r.id DESC",
    )
    .bind(ctx.id)
    .bind(&kind)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let rid: Uuid = r.get("id");
            let doc: Value = open_doc(&ctx.dek, "revisions", rid, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok(json!({
                "id": rid,
                "at": rfc3339(r.get("created_at")),
                "user_id": r.get::<Option<Uuid>, _>("user_id"),
                "user": r.get::<Option<String>, _>("name"),
                "via": doc["via"],
                "changes": diff(&doc["before"], &doc["after"]),
            }))
        })
        .collect::<AppResult<Vec<_>>>()
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lists_changed_leaves_only() {
        let before = json!({ "name": "Falcon", "trn": "100", "lines": [{ "qty": "1" }, { "qty": "2" }], "note": null });
        let after = json!({ "name": "Falcon", "trn": "200", "lines": [{ "qty": "1" }], "tags": ["a"] });
        assert_eq!(
            diff(&before, &after),
            vec![
                json!({ "field": "lines.1.qty", "old": "2", "new": null }),
                json!({ "field": "tags.0", "old": null, "new": "a" }),
                json!({ "field": "trn", "old": "100", "new": "200" }),
            ]
        );
        // First save: every field is new.
        assert_eq!(
            diff(&Value::Null, &json!({ "basis": "cash" })),
            vec![json!({ "field": "basis", "old": null, "new": "cash" })]
        );
        assert!(diff(&before, &before).is_empty());
    }

    #[test]
    fn every_tracked_kind_is_listed() {
        // A kind is its record's table, or a kind of record in one (`recurring_bills` in `recurring`).
        let table = |k: &'static str| if k.starts_with("recurring_") { "recurring" } else { k };
        assert!(TRACKED.iter().all(|(k, _, sql)| KINDS.contains(k) && sql.contains(&format!("FROM {} ", table(k)))));
    }
}
