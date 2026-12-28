//! Contracts with customers and suppliers (an encrypted file plus terms), and the answer to a bank
//! asking what a payment was for: the invoice, the contract, the customer's details and a cover
//! letter in English and Arabic, as one PDF or a ZIP of the originals. Rules: docs/CRM.md.

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::ai::{self, Part, nullable};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::crypto;
use crate::error::{AppError, AppResult};
use crate::pdf::{Attachment, Cover};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input, Patch};
use crate::{AppState, bank, customers, expenses, invoices, rfc3339, sales};

pub const STATUSES: [&str; 3] = ["active", "expired", "terminated"];
pub const RENEWALS: [&str; 3] = ["none", "auto", "manual"];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ContractData {
    pub title: String,
    pub filename: String,
    /// "customer" or "supplier".
    pub party: String,
    pub customer_id: Option<Uuid>,
    pub supplier_name: Option<String>,
    /// The parties as written in the contract.
    pub parties: Option<String>,
    pub subject: Option<String>,
    pub value: Option<Decimal>,
    pub currency: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    /// "none", "auto" or "manual".
    pub renewal: Option<String>,
    pub notice_days: Option<u32>,
    pub status: String,
    pub invoice_ids: Vec<Uuid>,
    pub expense_ids: Vec<Uuid>,
    /// What the AI read from the file, until a person confirms it.
    pub suggestion: Option<Value>,
    pub uploaded_by: String,
}

struct Contract {
    id: Uuid,
    mime: String,
    size: i32,
    data: ContractData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "contracts.data",
        aad: "contracts",
        select: "SELECT id, data FROM contracts WHERE company_id = $1",
        update: "UPDATE contracts SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "contracts.file_enc",
        aad: "contracts-file",
        select: "SELECT id, file_enc AS data FROM contracts WHERE company_id = $1",
        update: "UPDATE contracts SET file_enc = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/contracts", get(list).post(upload))
        .route("/api/companies/{cid}/contracts/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/contracts/{id}/file", get(file))
        .route("/api/companies/{cid}/contracts/{id}/read", post(read_with_ai))
        .route("/api/companies/{cid}/justification", post(justify))
        .route("/api/companies/{cid}/justification/draft", post(draft))
        .route("/api/companies/{cid}/justification/pdf", post(bundle_pdf))
        .route("/api/companies/{cid}/justification/zip", post(bundle_zip))
}

// ---------------------------------------------------------------------------
// Contracts
// ---------------------------------------------------------------------------

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Contract>> {
    let rows = sqlx::query(
        "SELECT id, mime, size, data, created_at, updated_at FROM contracts WHERE company_id = $1 AND deleted_at IS NULL \
         ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Contract {
                id,
                mime: r.get("mime"),
                size: r.get("size"),
                data: open_doc(&ctx.dek, "contracts", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

impl ContractData {
    /// Whether an invoice of `customer` can be linked to it: both are the same customer's.
    fn customers(&self, customer: Option<Uuid>) -> bool {
        self.party == "customer" && customer.is_some() && self.customer_id == customer
    }
}

/// The contract an invoice bills under, for its e-invoice (B106, IBT-012 and BTAE-05): the contract of the same customer
/// in the CRM that links the invoice, its title as the reference and its value when it is in the invoice's currency.
pub(crate) async fn for_invoice(
    st: &AppState,
    ctx: &CompanyCtx,
    invoice: Uuid,
    customer: Option<Uuid>,
    currency: &str,
) -> AppResult<Option<invoices::ContractRef>> {
    let linked = load_all(st, ctx)
        .await?
        .into_iter()
        .find(|c| c.data.customers(customer) && c.data.invoice_ids.contains(&invoice));
    Ok(linked.map(|c| invoices::ContractRef {
        reference: c.data.title.chars().take(100).collect(),
        value: c.data.value.filter(|_| c.data.currency.as_deref().unwrap_or("AED") == currency),
    }))
}

/// Drops the links of invoice `id`, now of `customer`, to the contracts of others, in the transaction that saves it.
pub(crate) async fn unlink_others(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    customer: Option<Uuid>,
) -> AppResult<()> {
    let rows: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id, data FROM contracts WHERE company_id = $1 ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .fetch_all(&mut *tx)
            .await?;
    for (contract, data) in rows {
        let mut d: ContractData = open_doc(&ctx.dek, "contracts", contract, &data)?;
        if d.customers(customer) || !d.invoice_ids.contains(&id) {
            continue;
        }
        d.invoice_ids.retain(|i| *i != id);
        sqlx::query("UPDATE contracts SET data = $2, updated_at = now() WHERE id = $1")
            .bind(contract)
            .bind(seal_doc(&ctx.dek, "contracts", contract, &d))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Contract> {
    load_all(st, ctx).await?.into_iter().find(|c| c.id == id).ok_or_else(AppError::not_found)
}

async fn load_file(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Vec<u8>> {
    let enc: Vec<u8> =
        sqlx::query_scalar("SELECT file_enc FROM contracts WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    Ok(crypto::decrypt(&ctx.dek, format!("contracts-file:{id}").as_bytes(), &enc)?.to_vec())
}

/// An active contract that goes on by itself until someone ends it.
fn renews(d: &ContractData) -> bool {
    d.status == "active" && d.renewal.as_deref() == Some("auto")
}

/// "expired" once the end date has passed, whatever was stored; one that renews by itself stays active.
fn state(d: &ContractData, today: Date) -> &str {
    let ended = d.end_date.as_deref().and_then(v::parse_date).is_some_and(|e| e < today);
    if d.status == "active" && ended && !renews(d) { "expired" } else { &d.status }
}

/// The end of the term running on `today`: the end date, moved on by the contract's own length while it renews by itself
/// (in calendar months when it runs whole months, else in days). Without a start date the length is not known.
fn term_end(d: &ContractData, today: Date) -> Option<Date> {
    let date = |x: &Option<String>| x.as_deref().and_then(v::parse_date);
    let end = date(&d.end_date)?;
    let Some(start) = date(&d.start_date).filter(|s| *s <= end && end < today && renews(d)) else { return Some(end) };
    let next = end.next_day()?;
    let months =
        (next.year() - start.year()) * 12 + i32::from(u8::from(next.month())) - i32::from(u8::from(start.month()));
    let months = u32::try_from(months).ok().filter(|m| *m > 0);
    // From 1 January to 31 December, or to the 1 January after it.
    let last = |n: u32, inclusive: bool| {
        let day = crate::sales::add_months(start, n)?;
        if inclusive { day.previous_day() } else { Some(day) }
    };
    for (months, inclusive) in months.into_iter().flat_map(|m| [(m, true), (m, false)]) {
        if last(months, inclusive) == Some(end) {
            return (2u32..).map_while(|k| last(months.checked_mul(k)?, inclusive)).find(|e| *e >= today);
        }
    }
    let days = (next - start).whole_days();
    let terms = ((today - end).whole_days() + days - 1) / days;
    end.checked_add(Duration::days(terms * days))
}

fn out(c: &Contract, customers: &std::collections::HashMap<Uuid, String>, today: Date) -> Value {
    let mut o = serde_json::to_value(&c.data).expect("contract serialises");
    let m = o.as_object_mut().expect("object");
    m.insert("id".into(), json!(c.id));
    m.insert("mime".into(), json!(c.mime));
    m.insert("size".into(), json!(c.size));
    m.insert("state".into(), json!(state(&c.data, today)));
    let (end, notice) = dates(&c.data, today);
    m.insert("term_end".into(), json!(end.map(|d| d.to_string())));
    m.insert("notice_date".into(), json!(notice.map(|d| d.to_string())));
    m.insert("customer_name".into(), json!(c.data.customer_id.and_then(|id| customers.get(&id).cloned())));
    m.insert("created_at".into(), json!(rfc3339(c.created_at)));
    m.insert("updated_at".into(), json!(rfc3339(c.updated_at)));
    o
}

async fn names(st: &AppState, ctx: &CompanyCtx) -> AppResult<std::collections::HashMap<Uuid, String>> {
    Ok(customers::load_all(&st.db, ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect())
}

/// The terms a person edits; the file is uploaded separately (or with the first save).
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct TermsIn {
    pub title: Option<String>,
    pub party: Option<String>,
    pub customer_id: Option<Uuid>,
    pub supplier_name: Option<String>,
    pub parties: Option<String>,
    pub subject: Option<String>,
    pub value: Option<Decimal>,
    pub currency: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub renewal: Option<String>,
    pub notice_days: Option<u32>,
    pub status: Option<String>,
    pub invoice_ids: Option<Vec<Uuid>>,
    pub expense_ids: Option<Vec<Uuid>>,
    /// Upload only.
    pub file: Option<String>,
    pub filename: Option<String>,
    /// The version the form read ([`v::version`]).
    pub updated_at: Option<String>,
}

/// Empties the optional terms an edit sent as `null` or blank (absent ones are kept).
fn clear(d: &mut ContractData, keys: &[String]) {
    for k in keys {
        match k.as_str() {
            "supplier_name" => d.supplier_name = None,
            "parties" => d.parties = None,
            "subject" => d.subject = None,
            "value" => d.value = None,
            "currency" => d.currency = None,
            "start_date" => d.start_date = None,
            "end_date" => d.end_date = None,
            "renewal" => d.renewal = None,
            "notice_days" => d.notice_days = None,
            _ => {}
        }
    }
}

fn blank(o: Option<String>) -> Option<String> {
    o.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

/// Applies the terms on top of `d` and validates the whole.
async fn apply(st: &AppState, ctx: &CompanyCtx, d: &mut ContractData, t: TermsIn) -> AppResult<()> {
    let (linked, booked, buyer) = (d.invoice_ids.clone(), d.expense_ids.clone(), d.customer_id);
    if let Some(x) = t.title {
        d.title = x.trim().to_string();
    }
    if let Some(x) = t.party {
        d.party = x;
    }
    if t.customer_id.is_some() || d.party != "customer" {
        d.customer_id = t.customer_id.filter(|_| d.party == "customer");
    }
    if t.supplier_name.is_some() {
        d.supplier_name = blank(t.supplier_name);
    }
    if t.parties.is_some() {
        d.parties = blank(t.parties);
    }
    if t.subject.is_some() {
        d.subject = blank(t.subject);
    }
    if t.value.is_some() {
        d.value = t.value;
    }
    if t.currency.is_some() {
        d.currency = blank(t.currency).map(|c| c.to_ascii_uppercase());
    }
    if t.start_date.is_some() {
        d.start_date = blank(t.start_date);
    }
    if t.end_date.is_some() {
        d.end_date = blank(t.end_date);
    }
    if t.renewal.is_some() {
        d.renewal = blank(t.renewal);
    }
    if t.notice_days.is_some() {
        d.notice_days = t.notice_days;
    }
    if let Some(s) = t.status {
        d.status = s;
    }
    if let Some(ids) = t.invoice_ids {
        d.invoice_ids = ids;
    }
    if let Some(ids) = t.expense_ids {
        d.expense_ids = ids;
    }
    if d.status.is_empty() {
        d.status = "active".into();
    }
    let mut e = Errors::default();
    e.text("title", &d.title, 1, 200);
    if !["customer", "supplier"].contains(&d.party.as_str()) {
        e.add("party", "invalid");
    }
    match (d.party.as_str(), d.customer_id) {
        ("customer", Some(c)) if buyer != Some(c) && customers::load(&st.db, ctx, c).await.is_err() => {
            e.add("customer_id", "invalid")
        }
        ("customer", None) => e.add("customer_id", "required"),
        ("supplier", _) if d.supplier_name.is_none() => e.add("supplier_name", "required"),
        _ => {}
    }
    e.opt_text("supplier_name", &d.supplier_name, 200);
    e.opt_text("parties", &d.parties, 1000);
    e.opt_text("subject", &d.subject, 2000);
    if let Some(x) = d.value {
        e.decimal("value", x, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
    }
    e.opt("currency", &d.currency, v::is_currency, "invalid");
    e.opt("start_date", &d.start_date, |x| v::parse_date(x).is_some(), "invalid_date");
    e.opt("end_date", &d.end_date, |x| v::parse_date(x).is_some(), "invalid_date");
    if let (Some(a), Some(b)) =
        (d.start_date.as_deref().and_then(v::parse_date), d.end_date.as_deref().and_then(v::parse_date))
        && b < a
    {
        e.add("end_date", "before_start");
    }
    e.opt("renewal", &d.renewal, |x| RENEWALS.contains(&x), "invalid");
    if d.notice_days.is_some_and(|n| n > 3650) {
        e.add("notice_days", "invalid");
    }
    if !STATUSES.contains(&d.status.as_str()) {
        e.add("status", "invalid");
    }
    if d.invoice_ids.len() > 200 || d.expense_ids.len() > 200 {
        e.add("invoice_ids", "too_many");
    }
    // A contract and its invoices are one customer's: a link made now is refused otherwise, one from before the contract
    // became another customer's goes. So does one to a document deleted for good; one in the trash is back with its link,
    // unless the contract became another customer's meanwhile.
    let gone: Vec<Uuid> = sqlx::query_scalar(
        "SELECT x FROM unnest($2::uuid[]) x WHERE NOT EXISTS (SELECT 1 FROM invoices WHERE id = x AND company_id = $1) \
         AND NOT EXISTS (SELECT 1 FROM expenses WHERE id = x AND company_id = $1)",
    )
    .bind(ctx.id)
    .bind([&linked[..], &booked[..]].concat())
    .fetch_all(&st.db)
    .await?;
    let mut kept = Vec::new();
    for id in d.invoice_ids.iter().take(200) {
        match invoices::load(st, ctx, *id).await {
            Ok(s) if d.customers(s.doc.input.customer_id) => kept.push(*id),
            Ok(_) if linked.contains(id) => {}
            Err(AppError::Api { code: "not_found", .. }) if linked.contains(id) => {
                kept.extend((!gone.contains(id) && buyer == d.customer_id).then_some(*id))
            }
            Ok(_) => {
                e.add("invoice_ids", "other_customer");
                break;
            }
            Err(_) => {
                e.add("invoice_ids", "invalid");
                break;
            }
        }
    }
    let added = v::new_refs(d.expense_ids.iter().copied(), booked);
    let all_expenses: Vec<Uuid> = if added.is_empty() {
        vec![]
    } else {
        expenses::load_range_all(st, ctx, None, None).await?.into_iter().map(|x| x.id).collect()
    };
    d.expense_ids.retain(|id| !gone.contains(id));
    if added.iter().any(|id| !all_expenses.contains(id)) {
        e.add("expense_ids", "invalid");
    }
    e.finish()?;
    d.invoice_ids = kept;
    Ok(())
}

/// Plaintext dates the reminders read without a key: the end of the term running on `today`, and the notice day that comes
/// next. A short term's notice falls in the term before it, so while the contract renews by itself the notice is of the
/// first term whose notice day has not passed.
fn dates(d: &ContractData, today: Date) -> (Option<Date>, Option<Date>) {
    let notice = d.notice_days.and_then(|n| {
        let days = Duration::days(n.into());
        Some(term_end(d, today.checked_add(days)?)? - days)
    });
    (term_end(d, today), notice)
}

/// Moves the stored end and notice date of contracts that renew by themselves on to those that come next, so their
/// reminders go out too (the reminders have no key to read the terms with).
#[allow(clippy::type_complexity)]
pub(crate) async fn renew(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    let today = invoices::today();
    let rows: Vec<(Uuid, Option<Date>, Option<Date>, Vec<u8>)> = sqlx::query_as(
        "SELECT id, end_date, notice_date, data FROM contracts WHERE company_id = $1 AND deleted_at IS NULL \
         AND (end_date < $2 OR notice_date < $2)",
    )
    .bind(ctx.id)
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    for (id, stored_end, stored_notice, data) in rows {
        let (end, notice) = dates(&open_doc::<ContractData>(&ctx.dek, "contracts", id, &data)?, today);
        if (end, notice) == (stored_end, stored_notice) {
            continue;
        }
        // A contract saved meanwhile has its dates already. A new end or a notice due within the week is reminded of
        // whatever was sent before; a later one waits for its own week.
        sqlx::query(
            "UPDATE contracts SET end_date = $3, notice_date = $4, \
             reminded_on = CASE WHEN end_date IS DISTINCT FROM $3 OR $4 <= $6 THEN NULL ELSE reminded_on END \
             WHERE id = $1 AND company_id = $2 AND data = $5",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(end)
        .bind(notice)
        .bind(data)
        .bind(today + Duration::days(7))
        .execute(&st.db)
        .await?;
    }
    Ok(())
}

async fn upload(State(st): State<AppState>, ctx: CompanyCtx, Input(mut req): Input<TermsIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("contract-upload:{}", ctx.auth.user_id), 100, 3600).await?;
    // shortcut: files are capped at 5 MB like receipts (one request body); raise with the body limit if needed.
    let (bytes, mime) =
        expenses::parse_file(req.file.take().as_deref().ok_or_else(|| AppError::field("file", "required"))?)?;
    let filename = crate::files::base_name(&req.filename.take().unwrap_or_default());
    let mut d = ContractData { filename: filename.clone(), uploaded_by: ctx.auth.name.clone(), ..Default::default() };
    if req.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        req.title = Some(if filename.is_empty() { "Contract".into() } else { filename });
    }
    if req.party.is_none() {
        req.party = Some(if req.supplier_name.is_some() { "supplier".into() } else { "customer".into() });
    }
    apply(&st, &ctx, &mut d, req).await?;
    let id = Uuid::now_v7();
    let (end, notice) = dates(&d, invoices::today());
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO contracts (id, company_id, mime, size, file_enc, data, end_date, notice_date) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(mime)
    .bind(bytes.len() as i32)
    .bind(crypto::encrypt(&ctx.dek, format!("contracts-file:{id}").as_bytes(), &bytes))
    .bind(seal_doc(&ctx.dek, "contracts", id, &d))
    .bind(end)
    .bind(notice)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "contract.uploaded", json!({ "contract_id": id, "mime": mime })).await;
    let c = load(&st, &ctx, id).await?;
    Ok((StatusCode::CREATED, Json(out(&c, &names(&st, &ctx).await?, invoices::today()))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListQuery {
    customer_id: Option<Uuid>,
    invoice_id: Option<Uuid>,
}

pub async fn list_json(st: &AppState, ctx: &CompanyCtx, customer: Option<Uuid>) -> AppResult<Vec<Value>> {
    let (n, today) = (names(st, ctx).await?, invoices::today());
    Ok(load_all(st, ctx)
        .await?
        .iter()
        .filter(|c| customer.is_none_or(|id| c.data.customer_id == Some(id)))
        .map(|c| out(c, &n, today))
        .collect())
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    let all = list_json(&st, &ctx, q.customer_id).await?;
    Ok(Json(
        all.into_iter()
            .filter(|c| q.invoice_id.is_none_or(|i| c["invoice_ids"].as_array().is_some_and(|a| a.contains(&json!(i)))))
            .collect(),
    ))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(out(&load(&st, &ctx, id).await?, &names(&st, &ctx).await?, invoices::today())))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Patch(req, cleared): Patch<TermsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut c = load(&st, &ctx, id).await?;
    let seen = v::version(&req.updated_at)?;
    clear(&mut c.data, &cleared);
    apply(&st, &ctx, &mut c.data, req).await?;
    // Confirmed terms replace what the AI suggested.
    c.data.suggestion = None;
    save(&st, &ctx, &c, seen).await?;
    ctx.audit(&st.db, "contract.updated", json!({ "contract_id": id })).await;
    let c = load(&st, &ctx, id).await?;
    Ok(Json(out(&c, &names(&st, &ctx).await?, invoices::today())))
}

async fn save(st: &AppState, ctx: &CompanyCtx, c: &Contract, seen: Option<OffsetDateTime>) -> AppResult<()> {
    let (end, notice) = dates(&c.data, invoices::today());
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "contracts", ctx.id, c.id, seen).await?;
    // New dates get a fresh reminder.
    sqlx::query(
        "UPDATE contracts SET data = $3, updated_at = now(), end_date = $4, notice_date = $5, \
         reminded_on = CASE WHEN end_date IS DISTINCT FROM $4 OR notice_date IS DISTINCT FROM $5 THEN NULL ELSE reminded_on END \
         WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL",
    )
    .bind(c.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "contracts", c.id, &c.data))
    .bind(end)
    .bind(notice)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn file(State(st): State<AppState>, ctx: CompanyCtx, Path((_, id)): Path<(Uuid, Uuid)>) -> AppResult<Response> {
    let c = load(&st, &ctx, id).await?;
    let bytes = load_file(&st, &ctx, id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, c.mime),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    crate::trash::move_to_trash(&st, &ctx, "contract", id).await?;
    Ok(StatusCode::NO_CONTENT)
}

const READ_SYSTEM: &str = "You read business contracts for a UAE company so a person can file their key terms. \
Return only what the document states; use null for anything not written in it. Dates as YYYY-MM-DD. \
Amounts as plain decimals. Never guess.";

fn read_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "parties", "subject", "value", "currency", "start_date", "end_date", "renewal", "notice_days", "confidence", "notes"],
        "properties": {
            "title": nullable("Short title, e.g. 'Supply agreement with Oasis Retail'"),
            "parties": nullable("The contracting parties as written"),
            "subject": nullable("What the contract is for, in one or two sentences"),
            "value": nullable("Total contract value as a plain decimal, if stated"),
            "currency": nullable("ISO 4217 code of the value"),
            "start_date": nullable("Start or effective date, YYYY-MM-DD"),
            "end_date": nullable("End or expiry date, YYYY-MM-DD"),
            "renewal": { "anyOf": [{ "type": "string", "enum": RENEWALS }, { "type": "null" }] },
            "notice_days": nullable("Notice period for termination or non-renewal, in days, as digits"),
            "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
            "notes": nullable("Anything a person should check (unclear terms, missing signature, etc.)"),
        }
    })
}

/// Reads the file with the company's AI provider. The result is stored as a suggestion only.
async fn read_with_ai(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut c = load(&st, &ctx, id).await?;
    let bytes = load_file(&st, &ctx, id).await?;
    let settings = ai::load(&st, &ctx).await?;
    let part =
        if c.mime == "application/pdf" { Part::Pdf(bytes) } else { Part::Image { mime: c.mime.clone(), data: bytes } };
    let prompt = Part::Text("Extract the contract's key terms.".into());
    let raw =
        ai::json_call(&st, &ctx, &settings, "contract_read", READ_SYSTEM, vec![part, prompt], read_schema()).await?;
    // The provider may take minutes. Lock only now and merge into the latest terms, leaving
    // the expiry, notice and reminder columns entirely under the control of the editor.
    let mut tx = ctx.begin(&st.db).await?;
    let data: Vec<u8> = sqlx::query_scalar(
        "SELECT data FROM contracts WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    c.data = open_doc(&ctx.dek, "contracts", id, &data)?;
    c.data.suggestion = Some(sanitize(&raw));
    c.updated_at = sqlx::query_scalar(
        "UPDATE contracts SET data = $3, updated_at = clock_timestamp() WHERE id = $1 AND company_id = $2 \
         RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "contracts", id, &c.data))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "contract.read_by_ai", json!({ "contract_id": id })).await;
    Ok(Json(out(&c, &names(&st, &ctx).await?, invoices::today())))
}

/// AI output is untrusted: keep only well-formed values.
fn sanitize(raw: &Value) -> Value {
    let text = |k: &str, max: usize| {
        raw[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(|x| x.chars().take(max).collect::<String>())
    };
    let date = |k: &str| text(k, 10).filter(|x| v::parse_date(x).is_some());
    let value =
        text("value", 30).and_then(|x| x.replace(',', "").parse::<Decimal>().ok()).filter(|x| *x >= Decimal::ZERO);
    let notice = text("notice_days", 5).and_then(|x| x.parse::<u32>().ok()).filter(|n| *n <= 3650);
    json!({
        "title": text("title", 200), "parties": text("parties", 1000), "subject": text("subject", 2000),
        "value": value, "currency": text("currency", 3).map(|c| c.to_ascii_uppercase()).filter(|c| v::is_currency(c)),
        "start_date": date("start_date"), "end_date": date("end_date"),
        "renewal": text("renewal", 10).filter(|r| RENEWALS.contains(&r.as_str())), "notice_days": notice,
        "confidence": text("confidence", 10).filter(|c| ["high", "medium", "low"].contains(&c.as_str())),
        "notes": text("notes", 1000),
    })
}

/// A customer's contracts as CRM timeline events.
pub async fn timeline_events(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Vec<Value>> {
    Ok(load_all(st, ctx)
        .await?
        .iter()
        .filter(|c| c.data.customer_id == Some(customer))
        .map(|c| {
            json!({ "type": "contract", "at": rfc3339(c.created_at), "title": c.data.title, "id": c.id,
                    "amount": c.data.value, "currency": c.data.currency, "link": format!("/c/{}/customers/{customer}?tab=contracts", ctx.id) })
        })
        .collect())
}

/// Emails owners and admins once a week while a contract's notice date or end date is within 7 days.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = invoices::today();
    let soon = today + Duration::days(7);
    let rows = sqlx::query(
        "SELECT company_id, count(*) AS n FROM contracts WHERE deleted_at IS NULL \
         AND ((notice_date BETWEEN $1 AND $2) OR (end_date BETWEEN $1 AND $2)) \
         AND (reminded_on IS NULL OR reminded_on <= $1 - 7) GROUP BY company_id",
    )
    .bind(today)
    .bind(soon)
    .fetch_all(&st.db)
    .await?;
    let mut sent = 0;
    for r in rows {
        let (company, n): (Uuid, i64) = (r.get("company_id"), r.get("n"));
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.role IN ('owner', 'admin')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let body = format!(
            "{n} contract(s) reach their notice date or end date within 7 days. Open Fiscenvo → Sales → CRM → Contracts to review them.\n\n\
             {n} عقد يصل إلى موعد الإشعار أو تاريخ الانتهاء خلال 7 أيام. افتح Fiscenvo ← المبيعات ← إدارة العملاء ← العقود لمراجعتها.{}",
            crate::mail::FOOTER
        );
        // Without a mail server (or anyone to tell) nothing is spent: it goes out once mail is set up.
        if to.is_empty() || !crate::mail::send_later(st, to, "Contracts to review / عقود للمراجعة".into(), body)
        {
            continue;
        }
        sent += 1;
        sqlx::query(
            "UPDATE contracts SET reminded_on = $2 WHERE company_id = $1 AND deleted_at IS NULL \
             AND ((notice_date BETWEEN $2 AND $3) OR (end_date BETWEEN $2 AND $3))",
        )
        .bind(company)
        .bind(today)
        .bind(soon)
        .execute(&st.db)
        .await?;
    }
    Ok(sent)
}

// ---------------------------------------------------------------------------
// Bank payment justification
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct JustifyIn {
    /// A bank line matched to invoices…
    pub bank_tx_id: Option<Uuid>,
    /// …or an invoice, optionally one of its payments.
    pub invoice_id: Option<Uuid>,
    pub payment_id: Option<Uuid>,
    /// More contracts to enclose than the ones linked to the invoices.
    pub contract_ids: Vec<Uuid>,
    /// The letter as edited by the user (PDF and ZIP).
    pub letter_en: Option<String>,
    pub letter_ar: Option<String>,
}

/// Everything known about a payment, with what is missing and a template letter.
pub struct Facts {
    pub json: Value,
    invoices: Vec<invoices::Stored>,
    contracts: Vec<Contract>,
}

fn money(amount: Decimal, currency: &str) -> String {
    format!("{currency} {}", amount.round_dp(2))
}

pub async fn facts(st: &AppState, ctx: &CompanyCtx, req: &JustifyIn) -> AppResult<Facts> {
    ctx.require(Role::Viewer)?;
    // The payment: a bank line, or an invoice payment.
    let (mut pay, links): (Value, Vec<(Uuid, Option<Uuid>)>) = match (req.bank_tx_id, req.invoice_id) {
        (Some(tx), _) => {
            let l = bank::line_facts(st, ctx, tx).await?;
            let pay = json!({ "date": l.date.to_string(), "amount": l.amount.abs(), "currency": l.currency,
                              "reference": l.reference, "payer": l.counterparty, "description": l.description,
                              "direction": if l.amount >= Decimal::ZERO { "in" } else { "out" }, "recorded": true });
            (pay, l.invoices)
        }
        (None, Some(inv)) => (json!({}), vec![(inv, req.payment_id)]),
        _ => return Err(AppError::field("bank_tx_id", "required")),
    };
    let mut invs = Vec::new();
    for (id, payment) in &links {
        let s = invoices::load(st, ctx, *id).await?;
        if pay.get("date").is_none() {
            // The latest entry may be clearing or a reversal, even if an earlier receipt exists.
            let p = s.doc.payments.iter().rfind(|p| payment.is_none_or(|x| p.id == x));
            if payment.is_some() && p.is_none() {
                return Err(AppError::field("payment_id", "invalid"));
            }
            // A credit note's payment is a refund: money out.
            let direction = if s.kind == "credit_note" { "out" } else { "in" };
            pay = match p {
                Some(p) => {
                    let (direction, date) = if p.applied_with.is_some() {
                        ("credit", &p.date)
                    } else if p.amount < Decimal::ZERO {
                        (if p.cheque.is_some() { "cheque_return" } else { "reversal" }, &p.date)
                    } else if p.cheque.is_some() {
                        p.deposit.as_ref().map_or(("cheque", &p.date), |d| (direction, &d.date))
                    } else {
                        (direction, &p.date)
                    };
                    json!({ "date": date, "amount": p.amount.abs(), "currency": s.doc.input.currency, "reference": p.reference,
                                   "payer": null, "description": null, "direction": direction, "recorded": true })
                }
                None => json!({ "date": null, "amount": s.doc.totals().due, "currency": s.doc.input.currency,
                                "reference": null, "payer": null, "description": null, "direction": direction,
                                "recorded": false }),
            };
        } else if pay["direction"] == "out"
            && s.doc.payments.iter().any(|p| Some(p.id) == *payment && p.amount < Decimal::ZERO)
        {
            // A chargeback matched on a statement reverses a receipt, without issuing a refund.
            pay["direction"] = json!("reversal");
        }
        invs.push(s);
    }
    let customer = match invs.first() {
        Some(s) => match (&s.doc.customer, s.doc.input.customer_id) {
            (Some(c), _) => Some(c.clone()),
            (None, Some(c)) => customers::load(&st.db, ctx, c).await.ok(),
            _ => None,
        },
        None => None,
    };
    let all = load_all(st, ctx).await?;
    let linked = |c: &Contract| {
        invs.iter().any(|s| c.data.customers(s.doc.input.customer_id) && c.data.invoice_ids.contains(&s.id))
    };
    let (mut chosen, rest): (Vec<Contract>, Vec<Contract>) =
        all.into_iter().partition(|c| linked(c) || req.contract_ids.contains(&c.id));
    chosen.sort_by_key(|c| c.created_at);
    let customer_id = customer.as_ref().map(|c| c.id);
    let candidates: Vec<Value> = rest
        .iter()
        .filter(|c| customer_id.is_some() && c.data.customer_id == customer_id)
        .map(|c| json!({ "id": c.id, "title": c.data.title, "start_date": c.data.start_date, "end_date": c.data.end_date }))
        .collect();
    let mut missing = Vec::new();
    if invs.is_empty() {
        missing.push("invoice");
    }
    if chosen.is_empty() {
        missing.push("contract");
    }
    let profile = ctx.profile(&st.db).await?;
    let company = json!({ "legal_name": profile.legal_name, "trn": profile.trn });
    let cust = customer.as_ref().map(|c| {
        json!({ "id": c.id, "name": c.data.name, "legal_name": c.data.legal_name(), "trn": c.data.trn,
                "licence": c.data.legal_id.as_ref().map(|id| format!("{} {}", c.data.legal_id_type.clone().unwrap_or_default(), id).trim().to_string()),
                "licence_authority": c.data.legal_id_authority, "address": crate::pdf::address(&c.data.address) })
    });
    let inv_json: Vec<Value> = invs
        .iter()
        .map(|s| {
            let totals = s.doc.totals();
            json!({ "id": s.id, "customer_id": s.doc.input.customer_id, "number": s.number, "kind": s.kind,
                         "issue_date": s.doc.input.issue_date,
                         "total": totals.tax_inclusive, "due": totals.due, "currency": s.doc.input.currency, "status": s.status })
        })
        .collect();
    let con_json: Vec<Value> = chosen
        .iter()
        .map(|c| json!({ "id": c.id, "title": c.data.title, "subject": c.data.subject, "start_date": c.data.start_date,
                         "end_date": c.data.end_date, "value": c.data.value, "currency": c.data.currency, "filename": c.data.filename }))
        .collect();
    let mut json = json!({ "payment": pay, "company": company, "customer": cust, "invoices": inv_json,
                           "contracts": con_json, "candidates": candidates, "missing": missing });
    let (en, ar) = letter(&json);
    json["letter_en"] = json!(en);
    json["letter_ar"] = json!(ar);
    Ok(Facts { json, invoices: invs, contracts: chosen })
}

/// The template letter, from the facts only. Gaps stay visible as [brackets] for the user to fill.
fn letter(f: &Value) -> (String, String) {
    let s = |v: &Value| v.as_str().map(str::to_string).filter(|x| !x.is_empty());
    let p = &f["payment"];
    let currency = p["currency"].as_str().unwrap_or("AED");
    let value = |v: &Value| v.as_str().and_then(|x| x.parse::<Decimal>().ok()).unwrap_or_default();
    let amount = money(value(&p["amount"]), currency);
    let date = s(&p["date"]).unwrap_or_else(|| "[date]".into());
    let reference = s(&p["reference"]).map(|r| format!(" (reference {r})")).unwrap_or_default();
    let reference_ar = s(&p["reference"]).map(|r| format!(" (المرجع {r})")).unwrap_or_default();
    let out = p["direction"] == "out";
    let recorded = p["recorded"] != false;
    let party = s(&f["customer"]["legal_name"])
        .or_else(|| s(&p["payer"]))
        .unwrap_or_else(|| if out { "[payee]" } else { "[payer]" }.into());
    // What happened, in the bank's words: received or paid on a date, or (nothing recorded yet) due.
    let (when_en, when_ar, with_en, with_ar) = match (out, recorded) {
        (false, true) => (
            format!(" received on {date}{reference}"),
            format!(" مستلمة بتاريخ {date}{reference_ar}"),
            format!(" from {party}"),
            format!(" من {party}"),
        ),
        (true, true) => (
            format!(" paid on {date}{reference}"),
            format!(" مدفوعة بتاريخ {date}{reference_ar}"),
            format!(" to {party}"),
            format!(" إلى {party}"),
        ),
        (false, false) => (String::new(), String::new(), format!(" due from {party}"), format!(" المستحقة من {party}")),
        (true, false) => (String::new(), String::new(), format!(" due to {party}"), format!(" المستحقة إلى {party}")),
    };
    let docs = f["invoices"].as_array().cloned().unwrap_or_default();
    let numbers = |credit: bool| -> Vec<String> {
        docs.iter().filter(|i| (i["kind"] == "credit_note") == credit).filter_map(|i| s(&i["number"])).collect()
    };
    let (invs, notes) = (numbers(false), numbers(true));
    let mut docs_en = Vec::new();
    let mut docs_ar = Vec::new();
    if !invs.is_empty() {
        docs_en.push(format!("our invoice(s) {}", invs.join(", ")));
        docs_ar.push(format!("فاتورتنا/فواتيرنا {}", invs.join("، ")));
    }
    if !notes.is_empty() {
        docs_en.push(format!("our credit note(s) {}", notes.join(", ")));
        docs_ar.push(format!("إشعارنا/إشعاراتنا الدائنة {}", notes.join("، ")));
    }
    let (invoices_en, invoices_ar) = if docs_en.is_empty() {
        ("[describe the goods or services]".to_string(), "[صف السلع أو الخدمات]".to_string())
    } else {
        (docs_en.join(" and "), docs_ar.join(" و"))
    };
    // Money back to a customer against our documents is a refund; anything else a payment.
    let refund = out && !docs_en.is_empty();
    let (purpose_en, purpose_ar) =
        if refund { ("the refund under", "رد مبلغ بموجب") } else { ("the payment for", "سداد") };
    let doc_en = match (invs.is_empty(), notes.is_empty()) {
        (false, false) => "invoice and the credit note",
        (true, false) => "credit note",
        _ => "invoice",
    };
    let doc_ar = match (invs.is_empty(), notes.is_empty()) {
        (false, false) => "الفاتورة والإشعار الدائن",
        (true, false) => "الإشعار الدائن",
        _ => "الفاتورة",
    };
    let contracts: Vec<String> = f["contracts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| match s(&c["start_date"]) {
            Some(d) => format!("\"{}\" dated {d}", c["title"].as_str().unwrap_or_default()),
            None => format!("\"{}\"", c["title"].as_str().unwrap_or_default()),
        })
        .collect();
    let under_en = if contracts.is_empty() {
        String::new()
    } else {
        format!(", issued under the contract {}", contracts.join(" and "))
    };
    let under_ar = if contracts.is_empty() {
        String::new()
    } else {
        format!("، الصادرة بموجب العقد {}", contracts.join(" و"))
    };
    let cust = &f["customer"];
    let ids_en = [s(&cust["trn"]).map(|t| format!("TRN {t}")), s(&cust["licence"]).map(|l| format!("licence {l}"))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let ids_ar = [
        s(&cust["trn"]).map(|t| format!("رقم التسجيل الضريبي {t}")),
        s(&cust["licence"]).map(|l| format!("الرخصة {l}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("، ");
    let company = s(&f["company"]["legal_name"]).unwrap_or_default();
    let company_trn = s(&f["company"]["trn"]).map(|t| format!(", TRN {t}")).unwrap_or_default();
    let enclosed_en = if contracts.is_empty() {
        format!("The {doc_en} is enclosed.")
    } else {
        format!("The {doc_en} and the contract are enclosed.")
    };
    let enclosed_ar = if contracts.is_empty() {
        format!("مرفق طيه {doc_ar}.")
    } else {
        format!("مرفق طيه {doc_ar} والعقد.")
    };
    // A payment out with no customer behind it goes to someone the user names.
    let (role_en, role_ar) = if out && f["customer"].is_null() {
        ("our [supplier]", "[مورد] لدينا")
    } else {
        ("our customer", "عميل لدينا")
    };
    let entry = match p["direction"].as_str() {
        Some("credit") => Some(("credit applied", "تطبيق رصيد دائن")),
        Some("cheque") => Some(("cheque recorded", "تسجيل شيك")),
        Some("cheque_return") => Some(("cheque reversal", "عكس قيد شيك")),
        Some("reversal") => Some(("payment reversal", "عكس قيد دفعة")),
        _ => None,
    };
    let (subject_en, subject_ar, body_en, body_ar) = if let Some((en, ar)) = entry {
        let balance = money(value(&f["invoices"][0]["due"]), currency);
        (
            format!("Settlement record for {amount}"),
            format!("قيد تسوية بقيمة {amount}"),
            format!(
                "Our records show a {en} for {amount} on {date}{reference} against {invoices_en}{under_en}. The current balance is {balance}."
            ),
            format!(
                "تُظهر سجلاتنا {ar} بقيمة {amount} بتاريخ {date}{reference_ar} مقابل {invoices_ar}{under_ar}. الرصيد الحالي {balance}."
            ),
        )
    } else if !recorded && value(&p["amount"]).is_zero() {
        (
            "No balance due".into(),
            "لا يوجد رصيد مستحق".into(),
            format!("There is no balance due on {invoices_en}{under_en}."),
            format!("لا يوجد رصيد مستحق على {invoices_ar}{under_ar}."),
        )
    } else {
        (
            format!("Payment of {amount}{when_en}"),
            format!("دفعة بقيمة {amount}{when_ar}"),
            format!(
                "We confirm that the payment of {amount}{when_en}{with_en} is {purpose_en} {invoices_en}{under_en}."
            ),
            format!("نؤكد أن الدفعة البالغة {amount}{when_ar}{with_ar} هي {purpose_ar} {invoices_ar}{under_ar}."),
        )
    };
    let en = format!(
        "To the Compliance Department\nDate: {today}\nSubject: {subject_en}\n\nDear Sir or Madam,\n\n\
         {body_en}\n\n\
         {party}{ids} is {role_en}.\n\n{enclosed_en}\n\nYours faithfully,\n{company}{company_trn}",
        today = invoices::today(),
        ids = if ids_en.is_empty() { String::new() } else { format!(" ({ids_en})") },
    );
    let ar = format!(
        "إلى إدارة الامتثال\nالتاريخ: {today}\nالموضوع: {subject_ar}\n\nالسادة المحترمون،\n\n\
         {body_ar}\n\n\
         {party}{ids} {role_ar}.\n\n{enclosed_ar}\n\nوتفضلوا بقبول فائق الاحترام،\n{company}{company_trn}",
        today = invoices::today(),
        ids = if ids_ar.is_empty() { String::new() } else { format!(" ({ids_ar})") },
    );
    (en, ar)
}

async fn justify(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<JustifyIn>) -> AppResult<Json<Value>> {
    Ok(Json(facts(&st, &ctx, &req).await?.json))
}

const DRAFT_SYSTEM: &str = "You write short, formal letters from a UAE company to its bank's compliance team explaining \
what a payment was for. Use ONLY the facts in the JSON you are given: never add amounts, dates, names, goods, services \
or documents that are not in it. Where a needed fact is missing, write it as [brackets] for the user to fill in. \
Write the same letter in English (letter_en) and in Modern Standard Arabic (letter_ar), signed by the company.";

/// An AI draft of the letter (when AI is on). It is returned for the user to edit; nothing is sent.
async fn draft(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<JustifyIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?; // reading the facts is a viewer's; an AI call spends the company's AI budget
    let f = facts(&st, &ctx, &req).await?;
    let settings = ai::load(&st, &ctx).await?;
    let mut given = f.json.clone();
    if let Some(o) = given.as_object_mut() {
        o.remove("letter_en");
        o.remove("letter_ar");
        o.remove("candidates");
    }
    let schema = json!({ "type": "object", "additionalProperties": false, "required": ["letter_en", "letter_ar"],
                         "properties": { "letter_en": { "type": "string" }, "letter_ar": { "type": "string" } } });
    let raw = ai::json_call(
        &st,
        &ctx,
        &settings,
        "justification_letter",
        DRAFT_SYSTEM,
        vec![Part::Text(given.to_string())],
        schema,
    )
    .await?;
    let take = |k: &str| raw[k].as_str().map(|x| x.chars().take(6000).collect::<String>()).unwrap_or_default();
    Ok(Json(json!({ "letter_en": take("letter_en"), "letter_ar": take("letter_ar") })))
}

/// The originals: invoice PDFs (rendered) and contract files, with their file names.
async fn originals(st: &AppState, ctx: &CompanyCtx, f: &Facts) -> AppResult<Vec<(String, String, Vec<u8>)>> {
    let mut out = Vec::new();
    for s in &f.invoices {
        let name = format!("{}.pdf", s.number.clone().unwrap_or_else(|| "invoice".into()));
        out.push((name, "application/pdf".into(), sales::invoice_pdf_bytes(st, ctx, s).await?));
    }
    for (i, c) in f.contracts.iter().enumerate() {
        let ext = match c.mime.as_str() {
            "application/pdf" => "pdf",
            "image/png" => "png",
            "image/webp" => "webp",
            _ => "jpg",
        };
        let base =
            if c.data.filename.is_empty() { format!("contract-{}.{ext}", i + 1) } else { c.data.filename.clone() };
        out.push((base, c.mime.clone(), load_file(st, ctx, c.id).await?));
    }
    Ok(out)
}

fn letters(f: &Facts, req: &JustifyIn) -> (String, String) {
    let pick = |edited: &Option<String>, k: &str| {
        edited
            .clone()
            .filter(|x| !x.trim().is_empty())
            .unwrap_or_else(|| f.json[k].as_str().unwrap_or_default().to_string())
    };
    let (en, ar) = (pick(&req.letter_en, "letter_en"), pick(&req.letter_ar, "letter_ar"));
    (en.chars().take(20_000).collect(), ar.chars().take(20_000).collect())
}

fn download(mime: &str, name: &str, bytes: Vec<u8>) -> Response {
    let disposition = crate::io::attachment(name);
    (
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        bytes,
    )
        .into_response()
}

fn bundle_name(f: &Facts) -> String {
    let date = f.json["payment"]["date"].as_str().unwrap_or("payment").to_string();
    format!("payment-{date}")
}

async fn bundle_pdf(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<JustifyIn>) -> AppResult<Response> {
    let f = facts(&st, &ctx, &req).await?;
    let (letter_en, letter_ar) = letters(&f, &req);
    let files = originals(&st, &ctx, &f).await?;
    let cover = Cover {
        title: "Settlement details / تفاصيل التسوية".into(),
        letter_en,
        letter_ar,
        enclosures: files.iter().map(|(n, ..)| n.clone()).collect(),
    };
    let attachments: Vec<Attachment> = files
        .into_iter()
        .enumerate()
        .map(|(i, (name, mime, bytes))| {
            // The invoices come first, rendered here.
            if i < f.invoices.len() {
                Attachment::Own { name, bytes }
            } else if mime == "application/pdf" {
                Attachment::Pdf { name, bytes }
            } else {
                Attachment::Image { name, mime, bytes }
            }
        })
        .collect();
    let slot = crate::pdf::ProbeSlot::for_bundle(&attachments).await?;
    let pdf = tokio::task::spawn_blocking(move || crate::pdf::bundle(&cover, &attachments, slot.as_ref()))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)?;
    ctx.audit(
        &st.db,
        "justification.prepared",
        json!({ "format": "pdf", "invoices": f.invoices.len(), "contracts": f.contracts.len() }),
    )
    .await;
    Ok(download("application/pdf", &format!("{}.pdf", bundle_name(&f)), pdf))
}

async fn bundle_zip(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<JustifyIn>) -> AppResult<Response> {
    let f = facts(&st, &ctx, &req).await?;
    let (letter_en, letter_ar) = letters(&f, &req);
    let mut files: Vec<(String, Vec<u8>)> =
        vec![("letter.txt".into(), format!("{letter_en}\n\n\n{letter_ar}\n").into_bytes())];
    files.extend(originals(&st, &ctx, &f).await?.into_iter().map(|(name, _, bytes)| (name, bytes)));
    ctx.audit(
        &st.db,
        "justification.prepared",
        json!({ "format": "zip", "invoices": f.invoices.len(), "contracts": f.contracts.len() }),
    )
    .await;
    Ok(download("application/zip", &format!("{}.zip", bundle_name(&f)), zip(&files)))
}

/// A ZIP archive of stored (uncompressed) files: PDFs and photos are already compressed.
pub(crate) fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    let (mut out, mut central, mut used) = (Vec::new(), Vec::new(), std::collections::HashSet::new());
    for (i, (name, data)) in files.iter().enumerate() {
        // Entry names come from invoice numbers and uploads: a path in one (`../x`, `/etc/x`, `C:\\x`) would be
        // unpacked outside the folder (zip slip).
        let mut name = match crate::files::base_name(&name.replace(['/', '\\'], "_")) {
            n if n.is_empty() => "file".to_string(),
            n => n,
        };
        // Two entries of one name as unpacked (where case often does not count) would overwrite each other.
        while !used.insert(name.to_lowercase()) {
            name = format!("{i}-{name}");
        }
        let (offset, crc, size, name_len) = (out.len() as u32, crc32(data), data.len() as u32, name.len() as u16);
        // Local header: version 2.0, UTF-8 names (flag 0x0800), stored, no time.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        for x in [20u16, 0x0800, 0, 0, 0x21] {
            out.extend_from_slice(&x.to_le_bytes());
        }
        for x in [crc, size, size] {
            out.extend_from_slice(&x.to_le_bytes());
        }
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        for x in [20u16, 20, 0x0800, 0, 0, 0x21] {
            central.extend_from_slice(&x.to_le_bytes());
        }
        for x in [crc, size, size] {
            central.extend_from_slice(&x.to_le_bytes());
        }
        for x in [name_len, 0, 0, 0, 0] {
            central.extend_from_slice(&x.to_le_bytes());
        }
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let (cd_offset, cd_size, count) = (out.len() as u32, central.len() as u32, files.len() as u16);
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    for x in [0u16, 0, count, count] {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_contracts",
        description: "Contracts with customers and suppliers: title, party, value, dates, notice period, state and linked invoices.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "customer_id": { "type": "string" } }), &[]),
    },
    Tool {
        name: "prepare_payment_justification",
        description: "Prepare the answer to a bank asking what a payment was for: the matched invoice(s), linked contracts, the customer's details and a draft cover letter. Give a bank line id, or an invoice (id or number) and optionally its payment id. Returns what is missing and a link where the user reviews the letter and downloads the PDF; nothing is sent.",
        access: Access::Read,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "bank_line_id": { "type": "string" }, "invoice": { "type": "string", "description": "invoice id or number" },
                        "payment_id": { "type": "string" } }),
                &[],
            )
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_contracts" => {
                let customer = s("customer_id").and_then(|c| c.parse().ok());
                let mut list = list_json(st, ctx, customer).await?;
                for c in &mut list {
                    if let Some(o) = c.as_object_mut() {
                        o.remove("suggestion");
                    }
                }
                list.truncate(100);
                Ok((json!({ "contracts": list }), None))
            }
            "prepare_payment_justification" => {
                let mut req =
                    JustifyIn { bank_tx_id: s("bank_line_id").and_then(|x| x.parse().ok()), ..Default::default() };
                if req.bank_tx_id.is_none() {
                    let key = s("invoice").ok_or_else(|| AppError::field("invoice", "required"))?;
                    let id = match key.parse::<Uuid>() {
                        Ok(id) => id,
                        Err(_) => invoices::load_all(st, ctx)
                            .await?
                            .into_iter()
                            .find(|i| i.number.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&key)))
                            .map(|i| i.id)
                            .ok_or_else(|| AppError::field("invoice", "not_found"))?,
                    };
                    req.invoice_id = Some(id);
                    req.payment_id = s("payment_id").and_then(|x| x.parse().ok());
                }
                let f = facts(st, ctx, &req).await?;
                let query = match (req.bank_tx_id, req.invoice_id, req.payment_id) {
                    (Some(tx), ..) => format!("tx={tx}"),
                    (None, Some(i), Some(p)) => format!("invoice={i}&payment={p}"),
                    (None, Some(i), None) => format!("invoice={i}"),
                    _ => String::new(),
                };
                let link = format!("/c/{}/justify?{query}", ctx.id);
                let mut out = f.json.clone();
                if let Some(o) = out.as_object_mut() {
                    o.remove("letter_ar");
                }
                out["review_link"] = json!(link);
                let card = Some(ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: "Bank response ready to review".into(),
                    link: Some(link),
                });
                Ok((out, card))
            }
            _ => unreachable!("checked above"),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_follow_the_direction_and_the_document() {
        let facts = |payment: Value, kind: &str| {
            json!({ "payment": payment, "company": { "legal_name": "Falcon Trading LLC" },
                    "customer": { "legal_name": "Oasis Retail LLC" },
                    "invoices": [{ "number": "CN-00001", "kind": kind }], "contracts": [] })
        };
        let refund = json!({ "date": "2026-12-09", "amount": "105.00", "currency": "AED", "direction": "out", "recorded": true });
        let (en, ar) = letter(&facts(refund, "credit_note"));
        assert!(
            en.contains("paid on 2026-12-09 to Oasis Retail LLC is the refund under our credit note(s) CN-00001"),
            "{en}"
        );
        assert!(en.contains("The credit note is enclosed.") && !en.contains("received"), "{en}");
        assert!(ar.contains("مدفوعة بتاريخ") && ar.contains("الدائنة CN-00001") && !ar.contains("مستلمة"), "{ar}");
        let open =
            json!({ "date": null, "amount": "1050.00", "currency": "AED", "direction": "in", "recorded": false });
        let (en, ar) = letter(&facts(open, "invoice"));
        assert!(
            en.contains("payment of AED 1050.00 due from Oasis Retail LLC is the payment for our invoice(s)"),
            "{en}"
        );
        assert!(!en.contains("received") && !ar.contains("مستلمة") && !en.contains("[date]"), "{en}\n{ar}");
    }

    #[test]
    fn zip_names_are_unique_as_unpacked() {
        let files: Vec<(String, Vec<u8>)> =
            ["letter.txt", "letter.txt.", "INV/00001.pdf", "INV_00001.pdf", "inv_00001.PDF"]
                .into_iter()
                .map(|n| (n.to_string(), n.as_bytes().to_vec()))
                .collect();
        let z = zip(&files);
        let mut a = ::zip::ZipArchive::new(std::io::Cursor::new(z)).unwrap();
        let names: Vec<String> = (0..a.len()).map(|i| a.by_index(i).unwrap().name().unwrap().to_lowercase()).collect();
        assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), files.len(), "{names:?}");
        assert_eq!(names[..3], ["letter.txt", "1-letter.txt", "inv_00001.pdf"]);
    }

    #[test]
    fn zip_is_well_formed() {
        let z = zip(&[("a.txt".into(), b"hello".to_vec()), ("b.pdf".into(), vec![1, 2, 3])]);
        assert_eq!(&z[..4], &0x0403_4b50u32.to_le_bytes());
        // CRC-32 of "hello" sits at offset 14 of the first local header.
        assert_eq!(&z[14..18], &0x3610_a686u32.to_le_bytes());
        let end = z.len() - 22;
        assert_eq!(&z[end..end + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([z[end + 10], z[end + 11]]), 2, "two entries");
    }

    #[test]
    fn notice_date_is_counted_back_from_the_end() {
        let d = ContractData { end_date: Some("2027-03-31".into()), notice_days: Some(30), ..Default::default() };
        let (end, notice) = dates(&d, day("2027-04-15"));
        assert_eq!(end.map(|x| x.to_string()).as_deref(), Some("2027-03-31"));
        assert_eq!(notice.map(|x| x.to_string()).as_deref(), Some("2027-03-01"));
        assert_eq!(state(&ContractData { status: "active".into(), ..d }, day("2027-04-15")), "expired");
    }

    fn day(s: &str) -> Date {
        v::parse_date(s).unwrap()
    }

    #[test]
    fn a_contract_that_renews_by_itself_runs_on_by_its_own_length() {
        let contract = |start: &str, end: &str| ContractData {
            start_date: Some(start.into()),
            end_date: Some(end.into()),
            renewal: Some("auto".into()),
            notice_days: Some(60),
            status: "active".into(),
            ..Default::default()
        };
        let year = contract("2026-01-01", "2026-12-31");
        for (on, end, notice) in [
            ("2026-11-01", "2026-12-31", "2026-11-01"),
            ("2026-11-02", "2026-12-31", "2027-11-01"),
            ("2026-12-31", "2026-12-31", "2027-11-01"),
            ("2027-01-02", "2027-12-31", "2027-11-01"),
            ("2028-01-01", "2028-12-31", "2028-11-01"),
        ] {
            assert_eq!(dates(&year, day(on)), (Some(day(end)), Some(day(notice))), "{on}");
            assert_eq!(state(&year, day(on)), "active");
        }
        // Month by month with 30 days' notice: February ends on the 28th, so its notice is due on 29 January.
        let month = ContractData { notice_days: Some(30), ..contract("2027-01-01", "2027-01-31") };
        for (on, end, notice) in [
            ("2027-01-01", "2027-01-31", "2027-01-01"),
            ("2027-01-02", "2027-01-31", "2027-01-29"),
            ("2027-01-22", "2027-01-31", "2027-01-29"),
            ("2027-01-29", "2027-01-31", "2027-01-29"),
            ("2027-01-30", "2027-01-31", "2027-03-01"),
            ("2027-02-01", "2027-02-28", "2027-03-01"),
        ] {
            assert_eq!(dates(&month, day(on)), (Some(day(end)), Some(day(notice))), "{on}");
        }
        // To the day itself, whole months that end short, and a length in days.
        for (start, end, on, runs_to) in [
            ("2026-01-01", "2027-01-01", "2027-01-02", "2028-01-01"),
            ("2026-09-01", "2027-02-28", "2027-03-01", "2027-08-31"),
            ("2026-01-01", "2026-01-10", "2026-01-21", "2026-01-30"),
            ("2026-01-01", "2026-01-10", "2026-01-20", "2026-01-20"),
        ] {
            assert_eq!(term_end(&contract(start, end), day(on)), Some(day(runs_to)), "{start} to {end} on {on}");
        }
        // Ended by hand, renewed by agreement, or of unknown length: the end stays.
        let on = day("2027-06-01");
        let ended = ContractData { status: "terminated".into(), ..year.clone() };
        assert_eq!((term_end(&ended, on), state(&ended, on)), (Some(day("2026-12-31")), "terminated"));
        let agreed = ContractData { renewal: Some("manual".into()), ..year.clone() };
        assert_eq!((term_end(&agreed, on), state(&agreed, on)), (Some(day("2026-12-31")), "expired"));
        let unknown = ContractData { start_date: None, ..year };
        assert_eq!((term_end(&unknown, on), state(&unknown, on)), (Some(day("2026-12-31")), "active"));
    }
}
