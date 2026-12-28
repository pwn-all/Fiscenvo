//! Direct debits (docs/DIRECT-DEBITS.md): a customer's mandate, registered with the payer's bank through the company's
//! bank connection (the bridge's `direct_debits` capability, docs/BANK-CONNECTORS.md "Direct debits"), and collections
//! of issued invoices under it, in one payment or in instalments.
//!
//! - Owners and admins switch it on and choose the bank account collections go into (Settings); its connection
//!   registers the mandates. A connection whose bank answers `not_supported` hides it (`bankfeeds::pay_route`).
//! - Registering a mandate (owners and admins) sends the payer's details to the bank; the payer's bank approves or
//!   refuses it later (Check status, and automation).
//! - A collection (accountants up) waits for the company's approval rule (`approvals.rs`, kind `dd_collection`); an
//!   owner or admin then sends what is due after a confirmation that names the connection a sandbox or live. Each
//!   instalment has its own idempotency key, stored before it is sent, so sending again never collects twice; an
//!   unanswered one goes again only once the bank has nothing under its key a while after. Automation and the
//!   assistant never send: automation only asks the bank for statuses.
//! - Paid: the payment is recorded on the invoice (payment means 49, into the collection account) and the bank line
//!   matches it as any recorded receipt. Returned unpaid or refused: the invoice stays open and its payment
//!   reminders, paused while the bank collected, go on.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::approvals::{self, DecisionIn, Submitted};
use crate::bankfeeds::{self, Fail, PayRoute};
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::DunningPause;
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, invoices, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "dd_settings.data",
        aad: "dd_settings",
        select: "SELECT company_id AS id, data FROM dd_settings WHERE company_id = $1",
        update: "UPDATE dd_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "dd_mandates.data",
        aad: "dd_mandates",
        select: "SELECT id, data FROM dd_mandates WHERE company_id = $1",
        update: "UPDATE dd_mandates SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "dd_collections.data",
        aad: "dd_collections",
        select: "SELECT id, data FROM dd_collections WHERE company_id = $1",
        update: "UPDATE dd_collections SET data = $2 WHERE id = $1",
    },
];

/// The bridge capability (docs/BANK-CONNECTORS.md "Direct debits").
const FEATURE: &str = "direct_debits";
/// An instruction the bank has nothing of this long after it was sent never arrived: it may go again, same key.
const NOT_SENT_AFTER: i64 = 15 * 60;
/// Automation asks the bank about open collections and pending mandates at most this often.
const CHECK_EVERY: i64 = 15 * 60;
/// Instalments of one collection at most: two years of monthly debits.
const MAX_INSTALMENTS: usize = 24;
/// The largest amount anything takes (as payments do).
const MAX_AMOUNT: i64 = 1_000_000_000_000;
/// The signed form's largest scan, as the bridge takes it.
const MAX_FORM: usize = 1 << 20;
/// The invoice's reminder pause while the bank collects it: lifted only while it still says so.
const PAUSE_REASON: &str = "Direct debit in progress · الخصم المباشر قيد التنفيذ";
const FREQUENCIES: [&str; 6] = ["daily", "weekly", "monthly", "quarterly", "half_yearly", "yearly"];
const ID_TYPES: [&str; 4] = ["emirates_id", "passport", "trade_licence", "other"];

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    /// The bank account collections go into; its bank connection registers the mandates.
    pub account_id: Option<Uuid>,
}

async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM dd_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map_or_else(|| Ok(Settings::default()), |d| open_doc(&ctx.dek, "dd_settings", ctx.id, &d))
}

/// The connection of the collection account, when its bank offers direct debits (and has not refused them).
async fn route(st: &AppState, ctx: &CompanyCtx, s: &Settings) -> AppResult<Option<PayRoute>> {
    match s.account_id {
        Some(a) => bankfeeds::pay_route(st, ctx, a, FEATURE).await,
        None => Ok(None),
    }
}

fn off() -> AppError {
    AppError::conflict("direct_debits_off", "Direct debits are switched off in Settings")
}

fn no_route() -> AppError {
    AppError::conflict("direct_debits_unavailable", "No bank connection of the collection account offers direct debits")
}

fn mode_changed() -> AppError {
    AppError::conflict("bank_mode_changed", "The connection's mode changed: review and confirm again")
}

fn not_here() -> AppError {
    AppError::conflict("mandate_not_active", "The customer's mandate is not active at this bank")
}

fn busy() -> AppError {
    AppError::conflict("sync_running", "Another collection under this mandate is being sent; try again in a moment")
}

fn changed() -> AppError {
    AppError::conflict("changed", "It was changed meanwhile; reload it")
}

/// A bank's reference as the bridge sends it: letters, digits and dashes.
fn reference(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(str::to_string)
}

/// A bank's code (never free text, which could carry names or account numbers).
fn code(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| {
            (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(str::to_string)
}

fn new_key() -> String {
    // Not a UUID: a backup restore remaps ids, and the bank knows the instruction by this.
    crypto::hex(&crypto::random_bytes::<16>())
}

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

fn older_than(at: &Option<String>, secs: i64) -> bool {
    at.as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
        .is_none_or(|t| (OffsetDateTime::now_utc() - t).whole_seconds() >= secs)
}

// ---------------------------------------------------------------------------
// Mandates
// ---------------------------------------------------------------------------

/// Who pays, as the signed mandate names them.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Payer {
    pub name: String,
    pub iban: String,
    /// `individual` or `business`.
    #[serde(rename = "type")]
    pub kind: String,
    /// `emirates_id`, `passport`, `trade_licence` or `other`.
    pub id_type: String,
    pub id_number: String,
    /// The payer's number in the company's books, as the bank shows it.
    pub reference: String,
    pub mobile: Option<String>,
    pub email: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct MandateData {
    /// The idempotency key the bank knows the registration by.
    key: String,
    provider: String,
    provider_name: String,
    sandbox: bool,
    payer: Payer,
    currency: String,
    start_date: String,
    expiry_date: Option<String>,
    /// `fixed` (`max_amount` every time) or `variable` (up to `max_amount`, from `min_amount`).
    amount_type: String,
    max_amount: Decimal,
    min_amount: Option<Decimal>,
    frequency: String,
    purpose: Option<String>,
    /// The signed mandate form in Files, sent with the registration.
    form_file_id: Option<Uuid>,
    /// The bank's reference of the registration, and the scheme's reference of the mandate once approved.
    reference: Option<String>,
    mandate_reference: Option<String>,
    /// The bank's code for a refusal.
    reason: Option<String>,
    sent_at: Option<String>,
    checked_at: Option<String>,
    by_name: String,
}

struct Mandate {
    id: Uuid,
    customer_id: Uuid,
    status: String,
    data: MandateData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

const MANDATE_COLUMNS: &str = "id, customer_id, status, data, created_at, updated_at";

fn decode_mandate(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Mandate> {
    let id: Uuid = r.get("id");
    Ok(Mandate {
        id,
        customer_id: r.get("customer_id"),
        status: r.get("status"),
        data: open_doc(&ctx.dek, "dd_mandates", id, &r.get::<Vec<u8>, _>("data"))?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

async fn load_mandate(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Mandate> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MANDATE_COLUMNS} FROM dd_mandates WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_mandate(ctx, &r)
}

/// Saves the mandate as it was loaded (`updated_at`): a write meanwhile wins and this one answers 409. In the company
/// transaction: a key rotated while the bank answered (it does not move `updated_at`) refuses it, never seals it with
/// the old key.
async fn save_mandate(st: &AppState, ctx: &CompanyCtx, m: &mut Mandate) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    let at: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE dd_mandates SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 RETURNING updated_at",
    )
    .bind(m.id)
    .bind(ctx.id)
    .bind(&m.status)
    .bind(seal_doc(&ctx.dek, "dd_mandates", m.id, &m.data))
    .bind(m.updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    m.updated_at = at.ok_or_else(changed)?;
    tx.commit().await?;
    Ok(())
}

fn mask(iban: &str) -> String {
    match iban.len() {
        n if n > 8 => format!("{}…{}", &iban[..4], &iban[n - 4..]),
        _ => "…".into(),
    }
}

fn mandate_json(m: &Mandate) -> Value {
    let d = &m.data;
    let today = invoices::today();
    let expired = d.expiry_date.as_deref().and_then(v::parse_date).is_some_and(|e| e < today);
    json!({
        "id": m.id, "customer_id": m.customer_id,
        "status": if expired && m.status == "active" { "expired" } else { m.status.as_str() },
        "provider_name": d.provider_name, "sandbox": d.sandbox,
        "payer": { "name": d.payer.name, "iban": mask(&d.payer.iban), "type": d.payer.kind, "id_type": d.payer.id_type,
                   "reference": d.payer.reference },
        "currency": d.currency, "start_date": d.start_date, "expiry_date": d.expiry_date, "amount_type": d.amount_type,
        "max_amount": d.max_amount, "min_amount": d.min_amount, "frequency": d.frequency, "purpose": d.purpose,
        "form_file_id": d.form_file_id, "reference": d.reference, "mandate_reference": d.mandate_reference,
        "reason": d.reason, "sent_at": d.sent_at, "checked_at": d.checked_at, "by_name": d.by_name,
        "created_at": rfc3339(m.created_at),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MandateIn {
    customer_id: Option<Uuid>,
    payer: Payer,
    currency: String,
    start_date: String,
    expiry_date: Option<String>,
    amount_type: String,
    max_amount: Option<Decimal>,
    min_amount: Option<Decimal>,
    frequency: String,
    purpose: Option<String>,
    form_file_id: Option<Uuid>,
}

/// What the bridge takes of a mandate (docs/BANK-CONNECTORS.md "Direct debits"), field by field; `currency` is the
/// collection account's.
fn check_mandate(m: &MandateIn, currency: &str, today: time::Date) -> Errors {
    let mut e = Errors::default();
    let one_line = |e: &mut Errors, f: &str, s: &str, max: usize| {
        e.text(f, s, 1, max);
        if s.chars().any(char::is_control) {
            e.add(f, "invalid");
        }
    };
    let p = &m.payer;
    one_line(&mut e, "payer.name", &p.name, 140);
    // The Central Bank's direct debit system debits accounts at UAE banks.
    if !v::is_iban(&p.iban) || (m.currency == "AED" && !p.iban.starts_with("AE")) {
        e.add("payer.iban", "invalid");
    }
    if !["individual", "business"].contains(&p.kind.as_str()) {
        e.add("payer.type", "invalid");
    }
    if !ID_TYPES.contains(&p.id_type.as_str()) {
        e.add("payer.id_type", "invalid");
    }
    e.text("payer.id_number", &p.id_number, 1, 40);
    if !p.id_number.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/')
        || (p.id_type == "emirates_id" && !v::is_emirates_id(&p.id_number))
    {
        e.add("payer.id_number", "invalid");
    }
    one_line(&mut e, "payer.reference", &p.reference, 35);
    e.opt("payer.mobile", &p.mobile, v::is_phone, "invalid");
    e.opt("payer.email", &p.email, v::is_email, "invalid");
    if m.currency != currency {
        e.add("currency", "other_currency");
    }
    let start = v::parse_date(&m.start_date);
    match start {
        None => e.add("start_date", "invalid_date"),
        Some(d) if d < today => e.add("start_date", "out_of_range"),
        Some(_) => {}
    }
    if let Some(x) = &m.expiry_date {
        match v::parse_date(x) {
            None => e.add("expiry_date", "invalid_date"),
            Some(x) if start.is_some_and(|s| x < s) => e.add("expiry_date", "out_of_range"),
            Some(_) => {}
        }
    }
    let max = Decimal::from(MAX_AMOUNT);
    match m.max_amount {
        None => e.add("max_amount", "required"),
        Some(a) => e.decimal("max_amount", a, Decimal::new(1, 2), max, 2),
    }
    match (m.amount_type.as_str(), m.min_amount) {
        ("fixed", None) => {}
        ("fixed", Some(_)) => e.add("min_amount", "invalid"),
        ("variable", Some(a)) => {
            e.decimal("min_amount", a, Decimal::new(1, 2), m.max_amount.unwrap_or(max), 2);
        }
        ("variable", None) => {}
        _ => e.add("amount_type", "invalid"),
    }
    if !FREQUENCIES.contains(&m.frequency.as_str()) {
        e.add("frequency", "invalid");
    }
    if let Some(p) = &m.purpose {
        one_line(&mut e, "purpose", p, 140);
    }
    e
}

/// The registration as the bridge takes it, with the signed form when there is one: `(file name, base64)`.
fn mandate_body(d: &MandateData, form: Option<(String, String)>) -> Value {
    let p = &d.payer;
    let mut b = json!({
        "idempotency_key": d.key,
        "payer": { "name": p.name, "iban": p.iban, "type": p.kind, "id_type": p.id_type, "id_number": p.id_number,
                   "reference": p.reference, "mobile": p.mobile, "email": p.email },
        "currency": d.currency, "start_date": d.start_date, "expiry_date": d.expiry_date, "amount_type": d.amount_type,
        "max_amount": format!("{:.2}", d.max_amount), "min_amount": d.min_amount.map(|a| format!("{a:.2}")),
        "frequency": d.frequency, "purpose": d.purpose,
    });
    if let Some((file_name, content)) = form {
        b["form"] = json!({ "file_name": file_name, "content": content });
    }
    b
}

/// The bank's answer on a mandate: its status, references and refusal code. `not_found` and anything unreadable
/// leave it as it was, and so does any answer once it is cancelled (one asked before the cancellation may come after).
fn take_mandate(status: &mut String, d: &mut MandateData, v: &Value) {
    let Some(s) = v["status"]
        .as_str()
        .filter(|s| *status != "cancelled" && ["pending", "active", "rejected", "cancelled", "expired"].contains(s))
    else {
        return;
    };
    *status = s.into();
    if let Some(r) = reference(&v["reference"]) {
        d.reference = Some(r);
    }
    // The scheme's reference never changes once given: collections sent under it are asked about under it.
    if d.mandate_reference.is_none() {
        d.mandate_reference = reference(&v["mandate_reference"]);
    }
    d.reason = code(&v["reason"]).filter(|_| s == "rejected");
}

/// Whether a mandate (of any status) names `file` as its signed form: the payer's authorisation is kept with it, so the
/// file is not deleted (`files::remove`), nor purged from the trash (`trash::purge`).
pub(crate) async fn form_in_use(st: &AppState, ctx: &CompanyCtx, file: Uuid) -> AppResult<bool> {
    index_forms(st, ctx).await?;
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM dd_mandates WHERE company_id = $1 AND form_file_id = $2)")
        .bind(ctx.id)
        .bind(file)
        .fetch_one(&st.db)
        .await?)
}

/// Copies the form's id out of the sealed record of mandates recorded before it was kept beside it (migration 0316).
pub(crate) async fn index_forms(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MANDATE_COLUMNS} FROM dd_mandates WHERE company_id = $1 AND NOT form_indexed"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    for r in &rows {
        let m = decode_mandate(ctx, r)?;
        sqlx::query("UPDATE dd_mandates SET form_file_id = $3, form_indexed = true WHERE id = $1 AND company_id = $2")
            .bind(m.id)
            .bind(ctx.id)
            .bind(m.data.form_file_id)
            .execute(&st.db)
            .await?;
    }
    Ok(())
}

/// The signed form for the bank: a PDF, JPEG or PNG in Files this member may open, at most 1 MiB.
async fn form(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<(String, String)> {
    let bad = || AppError::field("form_file_id", "invalid");
    if !crate::files::visible(st, ctx, id, false).await? {
        return Err(bad());
    }
    let (_, mime, _, bytes) = crate::files::version_bytes(st, ctx, id, None).await.map_err(|_| bad())?;
    let ext = match mime.as_str() {
        "application/pdf" => "pdf",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        _ => return Err(bad()),
    };
    if bytes.len() > MAX_FORM {
        return Err(AppError::field("form_file_id", "too_large"));
    }
    use base64::Engine;
    Ok((format!("mandate.{ext}"), base64::engine::general_purpose::STANDARD.encode(bytes)))
}

async fn list_mandates(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    let customer = q.get("customer_id").map(|c| c.parse::<Uuid>()).transpose().map_err(|_| AppError::not_found())?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MANDATE_COLUMNS} FROM dd_mandates WHERE company_id = $1 AND ($2::uuid IS NULL OR customer_id = $2) \
         ORDER BY created_at DESC LIMIT 500"
    )))
    .bind(ctx.id)
    .bind(customer)
    .fetch_all(&st.db)
    .await?;
    // Whether each collects through the collection account's connection now (`usable`), in that account's currency: the
    // invoice offers those only.
    let s = settings(&st, &ctx).await?;
    let r = route(&st, &ctx, &s).await?;
    let currency = match s.account_id {
        Some(a) => crate::bank::account_names(&st, &ctx).await?.into_iter().find(|x| x.0 == a).map(|x| x.2),
        None => None,
    };
    let today = invoices::today();
    let mut list = Vec::with_capacity(rows.len());
    for row in &rows {
        let m = decode_mandate(&ctx, row)?;
        let mut j = mandate_json(&m);
        let here = currency.as_deref() == Some(m.data.currency.as_str());
        j["collectable"] = json!(here && r.as_ref().is_some_and(|r| usable(&m, r, today).is_some()));
        list.push(j);
    }
    Ok(Json(json!(list)))
}

/// Registers a customer's signed mandate with the payer's bank through the collection account's connection. It is
/// stored before it is sent; an answer that never came leaves it `unknown`, to send again with the same key.
async fn register(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<MandateIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if req.payer.id_type == "emirates_id" {
        req.payer.id_number = v::compact_upper(&req.payer.id_number); // 784-1990-1234567-1 as the bank takes it
    }
    crate::integrations::require_full_scope(&ctx.auth)?;
    let s = settings(&st, &ctx).await?;
    if !s.enabled {
        return Err(off());
    }
    let customer = req.customer_id.ok_or_else(|| AppError::field("customer_id", "required"))?;
    crate::customers::of_document(&st.db, &ctx, customer).await?;
    let route = route(&st, &ctx, &s).await?.ok_or_else(no_route)?;
    let currency = crate::bank::account_names(&st, &ctx)
        .await?
        .into_iter()
        .find(|a| Some(a.0) == s.account_id)
        .map(|a| a.2)
        .ok_or_else(no_route)?;
    check_mandate(&req, &currency, invoices::today()).finish()?;
    let form = match req.form_file_id {
        Some(f) => Some(form(&st, &ctx, f).await?),
        None => None,
    };
    st.guard.hit(&format!("dd-mandate:{}", ctx.id), 30, 3600).await?;
    crate::sanctions::hold_customer(&st, &ctx, customer).await?;
    let lease = bankfeeds::lease(&st, route.feed).await?;
    let res = store_and_send(&st, &ctx, customer, &route, req, form).await;
    lease.release().await; // on errors too
    Ok(Json(mandate_json(&res?)))
}

async fn store_and_send(
    st: &AppState,
    ctx: &CompanyCtx,
    customer: Uuid,
    route: &PayRoute,
    req: MandateIn,
    form: Option<(String, String)>,
) -> AppResult<Mandate> {
    let id = Uuid::now_v7();
    let data = MandateData {
        key: new_key(),
        provider: route.provider.clone(),
        provider_name: route.provider_name.clone(),
        sandbox: route.sandbox,
        payer: req.payer,
        currency: req.currency,
        start_date: req.start_date,
        expiry_date: req.expiry_date,
        amount_type: req.amount_type,
        max_amount: req.max_amount.unwrap_or_default(),
        min_amount: req.min_amount,
        frequency: req.frequency,
        purpose: req.purpose,
        form_file_id: req.form_file_id,
        sent_at: Some(now()),
        by_name: ctx.auth.name.clone(),
        ..Default::default()
    };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO dd_mandates (id, company_id, customer_id, status, created_by, data, form_file_id) \
         VALUES ($1, $2, $3, 'unknown', $4, $5, $6)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(customer)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, "dd_mandates", id, &data))
    .bind(data.form_file_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "direct_debit.mandate_sent", json!({ "mandate_id": id, "customer_id": customer })).await;
    send_mandate(st, ctx, id, route, form, true).await
}

/// Sends a stored registration (`unknown`), the caller holding the connection's lease, and keeps the bank's answer.
/// Refused before the bank took it: a `fresh` record goes, as nothing was registered; no answer: it stays `unknown`.
async fn send_mandate(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    route: &PayRoute,
    form: Option<(String, String)>,
    fresh: bool,
) -> AppResult<Mandate> {
    let m = load_mandate(st, ctx, id).await?;
    let res =
        bankfeeds::call_locked(st, ctx, route.feed, FEATURE, "direct_debits/mandates", mandate_body(&m.data, form))
            .await;
    let mut m = load_mandate(st, ctx, id).await?;
    match res {
        Ok(v) => {
            take_mandate(&mut m.status, &mut m.data, &v);
            if m.status == "unknown" {
                // An answer without a status: as if none came.
                return Err(AppError::new(
                    axum::http::StatusCode::BAD_GATEWAY,
                    "bank_unavailable",
                    "The bank bridge sent an unreadable answer",
                ));
            }
            m.data.checked_at = Some(now());
            save_mandate(st, ctx, &mut m).await?;
            Ok(m)
        }
        Err(Fail::Bridge("provider_unavailable")) => Err(Fail::Bridge("provider_unavailable").into()),
        Err(e) => {
            if fresh {
                sqlx::query("DELETE FROM dd_mandates WHERE id = $1 AND company_id = $2 AND status = 'unknown'")
                    .bind(id)
                    .bind(ctx.id)
                    .execute(&st.db)
                    .await?;
            }
            Err(e.into())
        }
    }
}

/// Sends again a registration whose answer never came, with the same key.
async fn resend_mandate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    crate::integrations::require_full_scope(&ctx.auth)?;
    let m = load_mandate(&st, &ctx, id).await?;
    if m.status != "unknown" {
        return Err(AppError::conflict("mandate_status", "The bank answered this registration"));
    }
    let s = settings(&st, &ctx).await?;
    if !s.enabled {
        return Err(off());
    }
    let route = route(&st, &ctx, &s).await?.filter(|r| r.provider == m.data.provider).ok_or_else(no_route)?;
    if route.sandbox != m.data.sandbox {
        return Err(mode_changed());
    }
    let form = match m.data.form_file_id {
        Some(f) => Some(form(&st, &ctx, f).await?),
        None => None,
    };
    st.guard.hit(&format!("dd-mandate:{}", ctx.id), 30, 3600).await?;
    ctx.audit(&st.db, "direct_debit.mandate_sent", json!({ "mandate_id": id, "customer_id": m.customer_id })).await;
    let lease = bankfeeds::lease(&st, route.feed).await?;
    let res = send_mandate(&st, &ctx, id, &route, form, false).await;
    lease.release().await; // on errors too
    Ok(Json(mandate_json(&res?)))
}

/// What the bank says now of a registration (pending or active).
async fn check_mandate_status(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Mandate> {
    let m = load_mandate(st, ctx, id).await?;
    let Some(reference) = m.data.reference.clone().filter(|_| matches!(m.status.as_str(), "pending" | "active")) else {
        return Err(AppError::conflict("mandate_status", "There is nothing to ask the bank about this mandate"));
    };
    let s = settings(st, ctx).await?;
    // A live mandate is never asked of a sandbox.
    let route = route(st, ctx, &s)
        .await?
        .filter(|r| r.provider == m.data.provider && (m.data.sandbox || !r.sandbox))
        .ok_or_else(no_route)?;
    let lease = bankfeeds::lease(st, route.feed).await?;
    let res = bankfeeds::call_locked(
        st,
        ctx,
        route.feed,
        FEATURE,
        "direct_debits/mandates/status",
        json!({ "reference": reference }),
    )
    .await;
    lease.release().await;
    let v = res?;
    let mut m = load_mandate(st, ctx, id).await?;
    let before = m.status.clone();
    take_mandate(&mut m.status, &mut m.data, &v);
    m.data.checked_at = Some(now());
    save_mandate(st, ctx, &mut m).await?;
    if m.status != before {
        ctx.audit(&st.db, "direct_debit.mandate_status", json!({ "mandate_id": id, "status": m.status })).await;
    }
    Ok(m)
}

async fn mandate_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("dd-mandate-status:{id}"), 30, 3600).await?;
    Ok(Json(mandate_json(&check_mandate_status(&st, &ctx, id).await?)))
}

/// The customer cancelled the mandate (at their bank, or with the company), or a registration the bank never confirmed
/// is given up: no collection goes under it any more.
async fn cancel_mandate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    // Collection reservation and cancellation must see each other's committed state.
    let cancel = async {
        let mut m = load_mandate(&st, &ctx, id).await?;
        if !matches!(m.status.as_str(), "unknown" | "pending" | "active") {
            return Err(AppError::conflict("mandate_status", "Only a mandate that is not over is cancelled"));
        }
        m.status = "cancelled".into();
        save_mandate(&st, &ctx, &mut m).await?;
        ctx.audit(&st.db, "direct_debit.mandate_cancelled", json!({ "mandate_id": id })).await;
        Ok(Json(mandate_json(&m)))
    };
    crate::with_lease(&st.db, &format!("dd-mandate:{id}"), cancel).await?.ok_or_else(busy)?
}

// ---------------------------------------------------------------------------
// Collections
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
struct Instalment {
    date: String,
    amount: Decimal,
    /// The idempotency key the bank knows it by.
    key: String,
    /// `scheduled`; `unknown` (sent, no answer yet); `not_sent` (no answer, and the bank had nothing under its key a
    /// while after: it may go again); `pending` (at the bank); `paid`, `bounced` (returned unpaid), `rejected` (refused
    /// by the bank) and `cancelled` are final.
    status: String,
    reference: Option<String>,
    reason: Option<String>,
    sent_at: Option<String>,
    /// The day it was sent (`due_day`): the mandate's next debit counts from it.
    sent_on: Option<String>,
    processed_on: Option<String>,
    /// Its payment on the invoice, once paid.
    payment_id: Option<Uuid>,
    /// Why a paid instalment's payment is not on the invoice (an error code): it is recorded by hand.
    not_recorded: Option<String>,
}

impl Instalment {
    fn is_final(&self) -> bool {
        matches!(self.status.as_str(), "paid" | "bounced" | "rejected" | "cancelled")
    }

    /// Back unpaid or refused: the invoice's reminders go on (`settle`), and no later send pauses them.
    fn unpaid(&self) -> bool {
        matches!(self.status.as_str(), "bounced" | "rejected")
    }

    /// The bank has (or may have) it.
    fn at_bank(&self) -> bool {
        matches!(self.status.as_str(), "unknown" | "pending")
    }

    /// An owner or admin may send it now.
    fn due(&self, today: time::Date) -> bool {
        (self.status == "scheduled" && v::parse_date(&self.date).is_some_and(|d| d <= today))
            || self.status == "not_sent"
    }

    /// The day it went to the bank, when the bank has or had it.
    fn went_on(&self) -> Option<time::Date> {
        if !matches!(self.status.as_str(), "unknown" | "pending" | "paid" | "bounced" | "rejected") {
            return None;
        }
        // Sent before `sent_on` was kept: the Gulf day of its time.
        self.sent_on.as_deref().and_then(v::parse_date).or_else(|| {
            let at = OffsetDateTime::parse(self.sent_at.as_deref()?, &Rfc3339).ok()?;
            Some(at.to_offset(time::macros::offset!(+4)).date())
        })
    }
}

/// The instalment a send collects now: the earliest due one, once a full cycle of the mandate's `frequency` has passed
/// since its `last` debit (`last_debit`, any collection). The frequency binds the payer's account: their bank refuses a
/// second debit within a cycle, also when earlier sends were missed and several are due at once.
fn next_due(list: &[Instalment], last: Option<time::Date>, frequency: &str, today: time::Date) -> Option<usize> {
    if last.is_some_and(|l| today < next_debit(l, frequency)) {
        return None;
    }
    list.iter().position(|i| i.due(today))
}

/// The day the last debit under `mandate` went to the bank, of all its collections.
async fn last_debit(st: &AppState, ctx: &CompanyCtx, mandate: Uuid) -> AppResult<Option<time::Date>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLLECTION_COLUMNS} FROM dd_collections WHERE company_id = $1 AND mandate_id = $2"
    )))
    .bind(ctx.id)
    .bind(mandate)
    .fetch_all(&st.db)
    .await?;
    let mut last = None;
    for r in &rows {
        last = last.max(decode_collection(ctx, r)?.data.instalments.iter().filter_map(Instalment::went_on).max());
    }
    Ok(last)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct CollectionData {
    /// The invoice number and the customer, for the approvals queue.
    label: String,
    currency: String,
    /// The bank account it goes into.
    account_id: Option<Uuid>,
    /// The provider and mode it was first sent through: it goes again only the same way.
    provider: Option<String>,
    sandbox: Option<bool>,
    instalments: Vec<Instalment>,
    /// It paused the invoice's payment reminders (lifted once a debit came back unpaid, or at the end); kept before it
    /// pauses them, so a save lost later never leaves them paused for good (`resume` lifts only its own pause).
    paused: bool,
    sent_by_name: Option<String>,
    checked_at: Option<String>,
}

struct Collection {
    id: Uuid,
    invoice_id: Uuid,
    mandate_id: Uuid,
    status: String,
    data: CollectionData,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

const COLLECTION_COLUMNS: &str = "id, invoice_id, mandate_id, status, data, created_at, updated_at";

fn decode_collection(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Collection> {
    let id: Uuid = r.get("id");
    Ok(Collection {
        id,
        invoice_id: r.get("invoice_id"),
        mandate_id: r.get("mandate_id"),
        status: r.get("status"),
        data: open_doc(&ctx.dek, "dd_collections", id, &r.get::<Vec<u8>, _>("data"))?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

async fn load_collection(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Collection> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLLECTION_COLUMNS} FROM dd_collections WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_collection(ctx, &r)
}

/// Saves the collection as it was loaded (`updated_at`): a write meanwhile wins and this one answers 409; a key rotated
/// meanwhile too (`save_mandate`).
async fn save_collection(
    st: &AppState,
    ctx: &CompanyCtx,
    c: &mut Collection,
    reserving: Option<&Mandate>,
) -> AppResult<()> {
    if c.status == "approved" && c.data.instalments.iter().all(Instalment::is_final) {
        c.status = "done".into();
    }
    let mut tx = ctx.begin(&st.db).await?;
    // A bank status update can also end a mandate. Check and hold the exact active version
    // through reservation. Later answers must still be recorded after cancellation.
    if let Some(m) = reserving {
        sqlx::query("SELECT id FROM dd_mandates WHERE id = $1 AND company_id = $2 AND status = 'active' AND updated_at = $3 FOR SHARE")
            .bind(c.mandate_id).bind(ctx.id).bind(m.updated_at)
            .fetch_optional(&mut *tx).await?.ok_or_else(not_here)?;
    }
    let at: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE dd_collections SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 RETURNING updated_at",
    )
    .bind(c.id)
    .bind(ctx.id)
    .bind(&c.status)
    .bind(seal_doc(&ctx.dek, "dd_collections", c.id, &c.data))
    .bind(c.updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    c.updated_at = at.ok_or_else(changed)?;
    tx.commit().await?;
    Ok(())
}

/// The day instalments fall due on: today, or in tests the day `Config::dd_days_ahead` after it.
fn due_day(st: &AppState) -> time::Date {
    invoices::today() + time::Duration::days(st.cfg.dd_days_ahead)
}

async fn collection_json(st: &AppState, ctx: &CompanyCtx, c: &Collection) -> AppResult<Value> {
    let today = due_day(st);
    // Offered for sending only when it would go: an instalment due, and why not otherwise (`sendable`'s refusal).
    let (mut next, mut blocked) = (None, None);
    if c.data.instalments.iter().any(|i| i.due(today)) {
        let (m, last) = (load_mandate(st, ctx, c.mandate_id).await?, last_debit(st, ctx, c.mandate_id).await?);
        next = next_due(&c.data.instalments, last, &m.data.frequency, today);
        if c.status == "approved" && next.is_some() {
            let route = bankfeeds::pay_route(st, ctx, c.data.account_id.unwrap_or_default(), FEATURE).await?;
            blocked = match sendable(c, &m, route.as_ref(), settings(st, ctx).await?.enabled, today) {
                Err(AppError::Api { code, .. }) => Some(code),
                _ => None,
            };
        }
    }
    let list: Vec<Value> = c
        .data
        .instalments
        .iter()
        .enumerate()
        .map(|(n, i)| {
            json!({ "date": i.date, "amount": i.amount, "status": i.status, "reference": i.reference, "reason": i.reason,
                    "sent_at": i.sent_at, "processed_on": i.processed_on, "payment_id": i.payment_id,
                    "not_recorded": i.not_recorded, "due": next == Some(n) })
        })
        .collect();
    let total: Decimal = c.data.instalments.iter().map(|i| i.amount).sum();
    let can_send = c.status == "approved" && next.is_some() && blocked.is_none();
    Ok(json!({
        "id": c.id, "invoice_id": c.invoice_id, "mandate_id": c.mandate_id, "status": c.status, "label": c.data.label,
        "currency": c.data.currency, "account_id": c.data.account_id, "total": total, "sandbox": c.data.sandbox,
        "instalments": list, "sent_by_name": c.data.sent_by_name, "checked_at": c.data.checked_at,
        "can_send": can_send && ctx.role >= Role::Admin, "send_blocked": blocked,
        "can_cancel": matches!(c.status.as_str(), "pending_approval" | "approved")
            && !c.data.instalments.iter().any(Instalment::at_bank),
        "approval": approvals::state_of(st, ctx, "dd_collection", c.id).await?,
        "created_at": rfc3339(c.created_at),
    }))
}

async fn list_collections(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    let invoice = q.get("invoice_id").map(|c| c.parse::<Uuid>()).transpose().map_err(|_| AppError::not_found())?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLLECTION_COLUMNS} FROM dd_collections WHERE company_id = $1 AND ($2::uuid IS NULL OR invoice_id = $2) \
         ORDER BY created_at DESC LIMIT 500"
    )))
    .bind(ctx.id)
    .bind(invoice)
    .fetch_all(&st.db)
    .await?;
    let mut list = Vec::new();
    for r in &rows {
        list.push(collection_json(&st, &ctx, &decode_collection(&ctx, r)?).await?);
    }
    Ok(Json(json!(list)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct InstalmentIn {
    date: String,
    amount: Option<Decimal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CollectionIn {
    invoice_id: Option<Uuid>,
    mandate_id: Option<Uuid>,
    instalments: Vec<InstalmentIn>,
}

/// The earliest day after a debit on `last` that a mandate signed for `frequency` allows the next one: the payer agreed to
/// be debited at most that often (`FREQUENCIES`).
fn next_debit(last: time::Date, frequency: &str) -> time::Date {
    let months = |n| crate::expenses::add_months(last, n);
    match frequency {
        "daily" => last.next_day().unwrap_or(last),
        "weekly" => last + time::Duration::days(7),
        "quarterly" => months(3),
        "half_yearly" => months(6),
        "yearly" => months(12),
        _ => months(1),
    }
}

/// The instalments a mandate allows for what the invoice still owes: 1 to 24, from today, at most as often as its
/// frequency (`422 instalments.<n>.date: too_frequent`), within its dates and limits, adding up on each day to no more
/// than is `due` then (retention released on a later day is owed from that day).
fn check_instalments(
    list: &[InstalmentIn],
    m: &MandateData,
    due: impl Fn(time::Date) -> Decimal,
    today: time::Date,
) -> Errors {
    let mut e = Errors::default();
    if list.is_empty() || list.len() > MAX_INSTALMENTS {
        e.add("instalments", "out_of_range");
        return e;
    }
    let start = v::parse_date(&m.start_date).unwrap_or(today);
    let expiry = m.expiry_date.as_deref().and_then(v::parse_date);
    let mut total = Decimal::ZERO;
    let mut above = false;
    let mut last = None;
    for (n, i) in list.iter().enumerate() {
        let f = |k: &str| format!("instalments.{n}.{k}");
        match v::parse_date(&i.date) {
            None => e.add(f("date"), "invalid_date"),
            Some(d) if d < today || d < start || expiry.is_some_and(|x| d > x) || last.is_some_and(|l| d < l) => {
                e.add(f("date"), "out_of_range")
            }
            Some(d) if last.is_some_and(|l| d < next_debit(l, &m.frequency)) => e.add(f("date"), "too_frequent"),
            Some(d) => last = Some(d),
        }
        let Some(a) = i.amount else {
            e.add(f("amount"), "required");
            continue;
        };
        let (min, max) = match m.amount_type.as_str() {
            "fixed" => (m.max_amount, m.max_amount),
            _ => (m.min_amount.unwrap_or(Decimal::new(1, 2)), m.max_amount),
        };
        e.decimal(&f("amount"), a, min, max, 2);
        total = total.saturating_add(a); // an amount beyond the limit is refused above and must not overflow first
        above |= total > due(last.unwrap_or(today));
    }
    if above {
        e.add("instalments", "above_due");
    }
    e
}

/// Asks for an issued invoice to be collected under the customer's active mandate, in one payment or instalments. It
/// waits for the company's approval rule (kind `dd_collection`), then an owner or admin sends it.
async fn create_collection(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CollectionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let s = settings(&st, &ctx).await?;
    if !s.enabled {
        return Err(off());
    }
    let account = s.account_id.ok_or_else(no_route)?;
    let invoice_id = req.invoice_id.ok_or_else(|| AppError::field("invoice_id", "required"))?;
    let mandate_id = req.mandate_id.ok_or_else(|| AppError::field("mandate_id", "required"))?;
    let inv = match invoices::load(&st, &ctx, invoice_id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(AppError::field("invoice_id", "invalid")),
        other => other?,
    };
    if inv.kind != "invoice" || !inv.issued() {
        return Err(AppError::conflict("not_issued", "Only an issued invoice is collected"));
    }
    let m = match load_mandate(&st, &ctx, mandate_id).await {
        Err(AppError::Api { code: "not_found", .. }) => return Err(AppError::field("mandate_id", "invalid")),
        other => other?,
    };
    if inv.doc.input.customer_id != Some(m.customer_id) {
        return Err(AppError::field("mandate_id", "invalid"));
    }
    if m.status != "active" || m.data.mandate_reference.is_none() {
        return Err(AppError::conflict("mandate_not_active", "The customer's bank has not approved this mandate"));
    }
    if m.data.currency != inv.doc.input.currency {
        return Err(AppError::field("mandate_id", "other_currency"));
    }
    // Collected through the collection account's connection, as `send` does: a mandate of another bank or mode never is.
    let r = route(&st, &ctx, &s).await?.ok_or_else(no_route)?;
    if usable(&m, &r, invoices::today()).is_none() {
        return Err(not_here());
    }
    let account_currency =
        crate::bank::account_names(&st, &ctx).await?.into_iter().find(|a| a.0 == account).map(|a| a.2);
    if account_currency.as_deref() != Some(inv.doc.input.currency.as_str()) {
        return Err(AppError::conflict("other_currency", "The collection account is in another currency"));
    }
    check_instalments(&req.instalments, &m.data, |day| inv.doc.due_by(day), invoices::today()).finish()?;
    crate::sanctions::hold_customer(&st, &ctx, m.customer_id).await?;
    let instalments: Vec<Instalment> = req
        .instalments
        .iter()
        .map(|i| Instalment {
            date: i.date.clone(),
            amount: round2(i.amount.unwrap_or_default()),
            key: new_key(),
            status: "scheduled".into(),
            ..Default::default()
        })
        .collect();
    let total: Decimal = instalments.iter().map(|i| i.amount).sum();
    let amount_aed = round2(total * inv.doc.fx());
    let pending = approvals::needed(&st, &ctx, "dd_collection", amount_aed).await?;
    let customer = inv.doc.customer.as_ref().map(|c| c.data.name.clone()).unwrap_or_else(|| m.data.payer.name.clone());
    let label = format!("{} · {customer}", inv.number.clone().unwrap_or_default());
    let data = CollectionData {
        label: label.clone(),
        currency: inv.doc.input.currency.clone(),
        account_id: Some(account),
        instalments,
        ..Default::default()
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO dd_collections (id, company_id, invoice_id, mandate_id, status, created_by, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(invoice_id)
    .bind(mandate_id)
    .bind(if pending { "pending_approval" } else { "approved" })
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, "dd_collections", id, &data))
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            AppError::conflict("collection_open", "This invoice already has a collection in progress")
        }
        e => e.into(),
    })?;
    if pending {
        let doc = Submitted {
            label: label.clone(),
            amount_aed,
            version: rfc3339(at),
            parent: Some(invoice_id),
            ..Default::default()
        };
        approvals::submit(&mut tx, &ctx, "dd_collection", id, &doc).await?;
    }
    ctx.audit_tx(
        &mut tx,
        "direct_debit.requested",
        json!({ "collection_id": id, "invoice_id": invoice_id, "instalments": data.instalments.len() }),
    )
    .await?;
    tx.commit().await?;
    if pending {
        approvals::notify_submitted(&st, &ctx, "dd_collection", &label, amount_aed).await;
    }
    Ok(Json(collection_json(&st, &ctx, &load_collection(&st, &ctx, id).await?).await?))
}

/// The approvals queue's check before a decision: still waiting, and as it was submitted.
pub(crate) async fn check_decision(st: &AppState, ctx: &CompanyCtx, id: Uuid, version: &str) -> AppResult<()> {
    let c = load_collection(st, ctx, id).await?;
    if c.status != "pending_approval" || rfc3339(c.updated_at) != version {
        return Err(AppError::conflict("changed", "It was changed since it was submitted; reload it"));
    }
    Ok(())
}

/// The decision, in the approval's transaction.
pub(crate) async fn decided(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, approve: bool) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE dd_collections SET status = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = 'pending_approval'",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(if approve { "approved" } else { "rejected" })
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("changed", "It was changed since it was submitted; reload it"));
    }
    Ok(())
}

async fn decide(st: &AppState, ctx: &CompanyCtx, id: Uuid, approve: bool, req: DecisionIn) -> AppResult<Json<Value>> {
    let c = load_collection(st, ctx, id).await?;
    approvals::decide(st, ctx, &["dd_collection"], id, Some(c.invoice_id), approve, req).await?;
    Ok(Json(collection_json(st, ctx, &load_collection(st, ctx, id).await?).await?))
}

async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    decide(&st, &ctx, id, true, req).await
}

async fn reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    decide(&st, &ctx, id, false, req).await
}

/// The bridge's answer for one instalment: final statuses never change; `not_found` makes an unanswered one `not_sent`
/// only once `waited` (until then it may still be on its way); an answer about another key, or unreadable, changes
/// nothing.
fn take(i: &mut Instalment, v: &Value, waited: bool) {
    if i.is_final() || v["idempotency_key"].as_str() != Some(i.key.as_str()) {
        return;
    }
    let day = v["processed_on"].as_str().and_then(v::parse_date).map(|d| d.to_string());
    match v["status"].as_str() {
        Some("pending") => i.status = "pending".into(),
        Some("paid") => (i.status, i.processed_on) = ("paid".into(), day),
        Some(s @ ("bounced" | "rejected")) => {
            (i.status, i.reason, i.processed_on) = (s.into(), code(&v["reason"]), day)
        }
        Some("not_found") if i.status == "unknown" && waited => i.status = "not_sent".into(),
        _ => return,
    }
    if let Some(r) = reference(&v["reference"]) {
        i.reference = Some(r);
    }
}

/// Stops the invoice's payment reminders while the bank collects it, unless something else paused them already.
async fn pause(st: &AppState, ctx: &CompanyCtx, c: &Collection) -> AppResult<()> {
    let mut s = invoices::load(st, ctx, c.invoice_id).await?;
    if s.doc.dunning_pause.is_none() {
        s.doc.dunning_pause = Some(DunningPause { until: None, reason: Some(PAUSE_REASON.into()) });
        invoices::save(st, ctx, &mut s).await?;
    }
    Ok(())
}

/// Lets the invoice's payment reminders go on, unless a member changed the pause since (or it is not this one's).
/// Another write of the invoice meanwhile is read again: a collection that ends never leaves its reminders paused.
async fn resume(st: &AppState, ctx: &CompanyCtx, c: &mut Collection) -> AppResult<()> {
    if !c.data.paused {
        return Ok(());
    }
    for tries in 0.. {
        let mut s = invoices::load(st, ctx, c.invoice_id).await?;
        let ours = |p: &DunningPause| p.until.is_none() && p.reason.as_deref() == Some(PAUSE_REASON);
        if !s.doc.dunning_pause.as_ref().is_some_and(ours) {
            break;
        }
        s.doc.dunning_pause = None;
        match invoices::save(st, ctx, &mut s).await {
            Err(AppError::Api { code: "invoice_changed", .. }) if tries < 3 => continue,
            done => {
                done?;
                break;
            }
        }
    }
    c.data.paused = false;
    Ok(())
}

/// Records a paid instalment on the invoice, into the collection account, on the day the bank paid it (the first
/// open day after a filed VAT period, as online payments are); once only, also after a write that did not land.
/// The checks hold for the version the payment is written on: a payment recorded meanwhile (its bank line matched by
/// hand) fails the write, and they run again.
async fn record(st: &AppState, ctx: &CompanyCtx, c: &Collection, i: &Instalment) -> AppResult<Uuid> {
    let reference = own_reference(i);
    // The invoice's other instalments, of this collection as it stands and of its earlier ones: their payments are
    // theirs, whatever a member typed as a reference.
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLLECTION_COLUMNS} FROM dd_collections WHERE company_id = $1 AND invoice_id = $2 AND id <> $3"
    )))
    .bind(ctx.id)
    .bind(c.invoice_id)
    .bind(c.id)
    .fetch_all(&st.db)
    .await?;
    let mut others = c.data.instalments.clone();
    for r in &rows {
        others.extend(decode_collection(ctx, r)?.data.instalments);
    }
    others.retain(|o| o.key != i.key);
    for _ in 0..3 {
        let s = invoices::load(st, ctx, c.invoice_id).await?;
        if let Some(p) = s.doc.payments.iter().find(|p| p.reference.as_deref() == Some(reference.as_str())) {
            return Ok(p.id);
        }
        // Its bank line matched to the invoice by hand before the bank's answer came: recorded already, not twice.
        if already_recorded(&s.doc.payments, i, &others) {
            return Err(AppError::conflict(
                "already_recorded",
                "A payment of this amount was recorded since it was sent",
            ));
        }
        let account = crate::bank::ledger_code(st, ctx, c.data.account_id.ok_or_else(AppError::not_found)?).await?;
        let paid =
            i.processed_on.as_deref().and_then(v::parse_date).unwrap_or_else(invoices::today).min(invoices::today());
        let locked = crate::filings::closed_to_money(&st.db, ctx.id, !s.doc.write_offs.is_empty()).await?;
        let date = crate::filings::first_open_day(&locked, paid).to_string();
        let req = invoices::PaymentIn {
            date,
            amount: i.amount,
            method: "49".into(),
            reference: Some(reference.clone()),
            account: Some(account),
            arrived: true,
            ..Default::default()
        };
        match invoices::record_payment_on(st, ctx, s, req).await {
            Ok(s) => {
                return s
                    .doc
                    .payments
                    .iter()
                    .rev()
                    .find(|p| p.reference.as_deref() == Some(reference.as_str()))
                    .map(|p| p.id)
                    .ok_or_else(changed);
            }
            Err(AppError::Api { code: "invoice_changed", .. }) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(changed())
}

/// The reference of the payment `record` writes for an instalment.
fn own_reference(i: &Instalment) -> String {
    format!("DD {}", i.reference.as_deref().unwrap_or(&i.key[..16]))
}

/// A payment of the instalment's amount recorded on the invoice since it was sent, other than one the invoice's `others`
/// instalments recorded (by its id, or by their own reference before the id was kept): most likely its own bank line,
/// matched by hand (its reference is the bank's, which may well start with "DD "). Left to a member rather than recorded
/// twice.
fn already_recorded(payments: &[invoices::Payment], i: &Instalment, others: &[Instalment]) -> bool {
    let sent = i.went_on(); // the UAE day, as payments are dated (not the UTC day of its time)
    let theirs = |p: &invoices::Payment| {
        others.iter().any(|o| o.payment_id == Some(p.id) || p.reference.as_deref() == Some(own_reference(o).as_str()))
    };
    payments.iter().any(|p| {
        p.amount == i.amount
            && p.applied_with.is_none()
            && !theirs(p)
            && sent.is_some_and(|d| v::parse_date(&p.date).is_some_and(|on| on >= d))
    })
}

/// What new final statuses do (`before`: the statuses as loaded): a paid instalment is recorded on the invoice. A debit
/// back unpaid or refused, or the end of the collection, lets the invoice's reminders go on once nothing is at the bank:
/// decided from the statuses as they are, so a bounce answered while another debit was at the bank counts when that one
/// is answered.
async fn settle(st: &AppState, ctx: &CompanyCtx, c: &mut Collection, before: &[String]) {
    for n in 0..c.data.instalments.len() {
        let i = c.data.instalments[n].clone();
        if before.get(n) == Some(&i.status)
            && !(i.status == "paid" && i.payment_id.is_none() && i.not_recorded.is_none())
        {
            continue;
        }
        match i.status.as_str() {
            "paid" if i.payment_id.is_none() && i.not_recorded.is_none() => match record(st, ctx, c, &i).await {
                Ok(pid) => c.data.instalments[n].payment_id = Some(pid),
                Err(e) => {
                    let why = match &e {
                        AppError::Api { code, .. } => *code,
                        AppError::Validation(_) => "invalid",
                        _ => "error",
                    };
                    tracing::warn!("direct debit {}: payment not recorded: {e:?}", c.id);
                    c.data.instalments[n].not_recorded = Some(why.into());
                }
            },
            "bounced" | "rejected" => {}
            _ => continue,
        }
        let event = if i.status == "paid" { "direct_debit.paid" } else { "direct_debit.unpaid" };
        ctx.audit(&st.db, event, json!({ "collection_id": c.id, "instalment": n + 1, "status": i.status })).await;
    }
    let unpaid = c.data.instalments.iter().any(Instalment::unpaid);
    let ended = c.data.instalments.iter().all(Instalment::is_final);
    if (unpaid || ended)
        && !c.data.instalments.iter().any(Instalment::at_bank)
        && let Err(e) = resume(st, ctx, c).await
    {
        tracing::warn!("direct debit {}: reminders not resumed: {e:?}", c.id);
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SendIn {
    /// What the confirmation showed: `true` for a live connection, `false` for a sandbox. It must still be so.
    live: Option<bool>,
    /// One-based position in the immutable plan. Two instalments can have the same amount.
    instalment: Option<usize>,
    amount: Option<Decimal>,
}

/// Sends what is due of an approved collection: the earliest instalment scheduled for today or earlier, or one the bank
/// did not receive, one per cycle of the mandate (`next_due`). Owners and admins only, after the confirmation of sandbox
/// or live.
async fn send(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    crate::integrations::require_full_scope(&ctx.auth)?;
    let live = req.live.ok_or_else(|| AppError::field("live", "required"))?;
    let s = settings(&st, &ctx).await?;
    if !s.enabled {
        return Err(off());
    }
    let c = load_collection(&st, &ctx, id).await?;
    let route =
        bankfeeds::pay_route(&st, &ctx, c.data.account_id.unwrap_or_default(), FEATURE).await?.ok_or_else(no_route)?;
    if route.sandbox == live {
        return Err(mode_changed());
    }
    st.guard.hit(&format!("dd-send:{}", ctx.id), 30, 3600).await?;
    let lease = bankfeeds::lease(&st, route.feed).await?;
    // One send per mandate at a time, also through another connection: its debits are read and the next reserved
    // under it.
    let res =
        crate::with_lease(&st.db, &format!("dd-mandate:{}", c.mandate_id), send_locked(&st, &ctx, id, &route, req))
            .await
            .and_then(|r| r.unwrap_or_else(|| Err(busy())));
    lease.release().await; // on errors too
    let c = res?;
    Ok(Json(collection_json(&st, &ctx, &c).await?))
}

/// The mandate's scheme reference when it may collect through `route` on `today`: active, at the route's provider and in
/// its mode (a mandate registered in a sandbox never collects live, nor the other way round), not expired.
fn usable(m: &Mandate, route: &PayRoute, today: time::Date) -> Option<String> {
    let ok = m.status == "active"
        && m.data.provider == route.provider
        && m.data.sandbox == route.sandbox
        && m.data.expiry_date.as_deref().and_then(v::parse_date).is_none_or(|x| x >= today);
    m.data.mandate_reference.clone().filter(|_| ok)
}

/// What an approved collection with an instalment due needs to go (`send_locked`), and so what the screen offers
/// (`collection_json`): direct debits on, a connection offering them for its account (`route`), the way it went first
/// (the same provider, sandbox or live), and its mandate usable there today. The mandate's scheme reference, or why not.
fn sendable(
    c: &Collection,
    m: &Mandate,
    route: Option<&PayRoute>,
    enabled: bool,
    today: time::Date,
) -> AppResult<String> {
    if !enabled {
        return Err(off());
    }
    let route = route.ok_or_else(no_route)?;
    if c.data.provider.as_ref().is_some_and(|p| *p != route.provider) {
        return Err(no_route());
    }
    if c.data.sandbox.is_some_and(|s| s != route.sandbox) {
        return Err(mode_changed());
    }
    usable(m, route, today).ok_or_else(not_here)
}

async fn send_locked(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    route: &PayRoute,
    req: SendIn,
) -> AppResult<Collection> {
    let started = std::time::Instant::now(); // the lease was taken just before
    let mut c = load_collection(st, ctx, id).await?;
    if c.status != "approved" {
        return Err(AppError::conflict("collection_status", "This collection is not approved to be sent"));
    }
    let m = load_mandate(st, ctx, c.mandate_id).await?;
    let today = due_day(st);
    let mandate = sendable(&c, &m, Some(route), settings(st, ctx).await?.enabled, today)?;
    let last = last_debit(st, ctx, c.mandate_id).await?;
    let n = next_due(&c.data.instalments, last, &m.data.frequency, today)
        .ok_or_else(|| AppError::conflict("no_instalment_due", "No instalment of this collection is due"))?;
    let confirmed = req.instalment.ok_or_else(|| AppError::field("instalment", "required"))?;
    let amount = req.amount.ok_or_else(|| AppError::field("amount", "required"))?;
    if confirmed != n + 1 || amount != c.data.instalments[n].amount {
        return Err(AppError::conflict("instalment_changed", "Check the instalment now due and confirm it again"));
    }
    // The invoice still owes what goes now and what the bank may still collect.
    let inv = invoices::load(st, ctx, c.invoice_id).await?;
    let going: Decimal = c
        .data
        .instalments
        .iter()
        .enumerate()
        .filter(|(index, i)| *index == n || i.at_bank())
        .map(|(_, i)| i.amount)
        .sum();
    if !inv.issued() || inv.doc.totals().due < going {
        return Err(AppError::conflict("invoice_owes_less", "The invoice no longer owes this: cancel the collection"));
    }
    crate::sanctions::hold_customer(st, ctx, m.customer_id).await?;
    if started.elapsed() > st.cfg.bank_budget {
        return Ok(c);
    }
    let statuses: Vec<String> = c.data.instalments.iter().map(|i| i.status.clone()).collect();
    let paused = c.data.paused;
    (c.data.provider, c.data.sandbox) = (Some(route.provider.clone()), Some(route.sandbox));
    c.data.sent_by_name = Some(ctx.auth.name.clone());
    // Reserve only the confirmed instalment. If the answer is lost, it stays unknown until
    // the bank confirms the outcome under its own idempotency key.
    let was = c.data.instalments[n].clone();
    let pausing = !paused && !c.data.instalments.iter().any(Instalment::unpaid);
    let i = &mut c.data.instalments[n];
    (i.status, i.sent_at, i.sent_on) = ("unknown".into(), Some(now()), Some(today.to_string()));
    c.data.paused |= pausing;
    save_collection(st, ctx, &mut c, Some(&m)).await?;
    if pausing && let Err(e) = pause(st, ctx, &c).await {
        tracing::warn!("direct debit {id}: reminders not paused: {e:?}");
    }
    let i = &c.data.instalments[n];
    let body = json!({ "account": route.account, "idempotency_key": i.key, "mandate": mandate,
                       "payer_iban": m.data.payer.iban, "amount": format!("{:.2}", i.amount), "currency": c.data.currency });
    let failure = match bankfeeds::call_locked(st, ctx, route.feed, FEATURE, "direct_debits/collections", body).await {
        Ok(v) => {
            take(&mut c.data.instalments[n], &v, false);
            None
        }
        Err(e @ Fail::Bridge("provider_unavailable")) => Some(e.into()),
        // Refused before it reached the bank: undo the reservation.
        Err(e) => {
            c.data.instalments[n] = was;
            Some(e.into())
        }
    };
    ctx.audit(&st.db, "direct_debit.sent", json!({ "collection_id": id, "instalments": 1 })).await;
    settle(st, ctx, &mut c, &statuses).await;
    // Paused for this attempt, of which nothing reached the bank, and nothing else is there: the reminders go on.
    if !paused
        && !c.data.instalments.iter().any(Instalment::at_bank)
        && let Err(e) = resume(st, ctx, &mut c).await
    {
        tracing::warn!("direct debit {id}: reminders not resumed: {e:?}");
    }
    // The bank's answer stands even if it cannot be kept now: what stays `unknown` is asked again.
    if let Err(e) = save_collection(st, ctx, &mut c, None).await {
        tracing::warn!("direct debit {id}: the bank's answer was not kept: {e:?}");
    }
    failure.map_or(Ok(c), Err)
}

/// What the bank says now of the instalments it has (or may have).
async fn check(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Collection> {
    let c = load_collection(st, ctx, id).await?;
    if !c.data.instalments.iter().any(Instalment::at_bank) {
        return Ok(c);
    }
    // A live collection is never asked of a sandbox, whose "nothing here" would let it go twice.
    let route = bankfeeds::pay_route(st, ctx, c.data.account_id.unwrap_or_default(), FEATURE)
        .await?
        .filter(|r| Some(&r.provider) == c.data.provider.as_ref() && (c.data.sandbox == Some(true) || !r.sandbox))
        .ok_or_else(no_route)?;
    let lease = bankfeeds::lease(st, route.feed).await?;
    let res = check_locked(st, ctx, id, &route).await;
    lease.release().await;
    res
}

async fn check_locked(st: &AppState, ctx: &CompanyCtx, id: Uuid, route: &PayRoute) -> AppResult<Collection> {
    let mut c = load_collection(st, ctx, id).await?;
    let m = load_mandate(st, ctx, c.mandate_id).await?;
    let mandate = m.data.mandate_reference.clone().unwrap_or_default();
    let statuses: Vec<String> = c.data.instalments.iter().map(|i| i.status.clone()).collect();
    let mut failure: Option<AppError> = None;
    for n in 0..c.data.instalments.len() {
        let i = &c.data.instalments[n];
        if !i.at_bank() {
            continue;
        }
        let waited = older_than(&i.sent_at, NOT_SENT_AFTER);
        let sent_on = i.went_on().unwrap_or_else(invoices::today);
        let body = json!({ "idempotency_key": i.key, "mandate": mandate, "sent_on": sent_on.to_string(),
                           "reference": i.reference });
        match bankfeeds::call_locked(st, ctx, route.feed, FEATURE, "direct_debits/collections/status", body).await {
            Ok(v) => take(&mut c.data.instalments[n], &v, waited),
            Err(e) => {
                failure = Some(e.into());
                break;
            }
        }
    }
    c.data.checked_at = Some(now());
    settle(st, ctx, &mut c, &statuses).await;
    save_collection(st, ctx, &mut c, None).await?;
    failure.map_or(Ok(c), Err)
}

async fn status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("dd-status:{id}"), 60, 3600).await?;
    let c = check(&st, &ctx, id).await?;
    Ok(Json(collection_json(&st, &ctx, &c).await?))
}

/// Stops a collection whose instalments are not at the bank: those left to send are cancelled.
async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut c = load_collection(&st, &ctx, id).await?;
    if !matches!(c.status.as_str(), "pending_approval" | "approved") {
        return Err(AppError::conflict("collection_status", "This collection is over"));
    }
    if c.data.instalments.iter().any(Instalment::at_bank) {
        return Err(AppError::conflict("collection_at_bank", "The bank has (or may have) an instalment of it"));
    }
    for i in c.data.instalments.iter_mut().filter(|i| !i.is_final()) {
        i.status = "cancelled".into();
    }
    c.status = "cancelled".into();
    resume(&st, &ctx, &mut c).await?;
    save_collection(&st, &ctx, &mut c, None).await?;
    ctx.audit(&st.db, "direct_debit.cancelled", json!({ "collection_id": id })).await;
    Ok(Json(collection_json(&st, &ctx, &c).await?))
}

// ---------------------------------------------------------------------------
// Overview, settings and automation
// ---------------------------------------------------------------------------

/// The settings, and the company's bank accounts whose connection offers direct debits (for the setting).
async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    let s = settings(&st, &ctx).await?;
    let mut accounts = Vec::new();
    for (id, name, currency) in crate::bank::account_names(&st, &ctx).await? {
        if let Some(r) = bankfeeds::pay_route(&st, &ctx, id, FEATURE).await? {
            accounts.push(json!({ "id": id, "name": name, "currency": currency, "provider_name": r.provider_name,
                                  "sandbox": r.sandbox }));
        }
    }
    let route = accounts.iter().find(|a| a["id"] == json!(s.account_id)).cloned();
    Ok(Json(json!({ "settings": s, "accounts": accounts, "route": route })))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(s): Input<Settings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if s.enabled && s.account_id.is_none() {
        return Err(AppError::field("account_id", "required"));
    }
    if let Some(a) = s.account_id
        && bankfeeds::pay_route(&st, &ctx, a, FEATURE).await?.is_none()
    {
        return Err(AppError::field("account_id", "invalid"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO dd_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "dd_settings", ctx.id, &s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "direct_debit.settings_saved", json!({ "enabled": s.enabled, "account_id": s.account_id })).await;
    overview(State(st), ctx).await
}

/// When a member opens the company: the bank's statuses of collections it has (or may have) and of mandates waiting
/// for the payer's bank, a few per run. Statuses only: nothing is ever sent from here.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    index_forms(st, ctx).await?;
    if ctx.role < Role::Accountant || !settings(st, ctx).await?.enabled {
        return Ok(json!({}));
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLLECTION_COLUMNS} FROM dd_collections WHERE company_id = $1 AND status = 'approved'"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut due = Vec::new();
    for r in &rows {
        let c = decode_collection(ctx, r)?;
        if c.data.instalments.iter().any(Instalment::at_bank) && older_than(&c.data.checked_at, CHECK_EVERY) {
            due.push(c.id);
        }
    }
    let mut checked = 0;
    for id in due.into_iter().take(5) {
        // A bank that does not answer is asked again later, a few times an hour at most.
        if st.guard.hit(&format!("dd-auto:{id}"), 4, 3600).await.is_ok() && check(st, ctx, id).await.is_ok() {
            checked += 1;
        }
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {MANDATE_COLUMNS} FROM dd_mandates WHERE company_id = $1 AND status = 'pending'"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut mandates = 0;
    for r in &rows {
        let m = decode_mandate(ctx, r)?;
        if mandates < 5
            && older_than(&m.data.checked_at, CHECK_EVERY)
            && st.guard.hit(&format!("dd-auto:{}", m.id), 4, 3600).await.is_ok()
            && check_mandate_status(st, ctx, m.id).await.is_ok()
        {
            mandates += 1;
        }
    }
    Ok(json!({ "checked": checked, "mandates": mandates }))
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/direct-debits";
    Router::new()
        .route(p, get(overview))
        .route(&format!("{p}/settings"), put(put_settings))
        .route(&format!("{p}/mandates"), get(list_mandates).post(register))
        .route(&format!("{p}/mandates/{{id}}/status"), post(mandate_status))
        .route(&format!("{p}/mandates/{{id}}/send"), post(resend_mandate))
        .route(&format!("{p}/mandates/{{id}}/cancel"), post(cancel_mandate))
        .route(&format!("{p}/collections"), get(list_collections).post(create_collection))
        .route(&format!("{p}/collections/{{id}}/approve"), post(approve))
        .route(&format!("{p}/collections/{{id}}/reject"), post(reject))
        .route(&format!("{p}/collections/{{id}}/send"), post(send))
        .route(&format!("{p}/collections/{{id}}/status"), post(status))
        .route(&format!("{p}/collections/{{id}}/cancel"), post(cancel))
}

/// For the fuzz target (`fuzz.rs`): an instalment `first` and a mandate after `answer`, as (status, texts kept).
#[cfg(test)]
pub(crate) fn after_answer(first: &str, answer: &Value, waited: bool) -> [(String, Vec<Option<String>>); 2] {
    let mut i = Instalment { key: "k1".into(), status: first.into(), amount: Decimal::ONE, ..Default::default() };
    take(&mut i, answer, waited);
    let (mut status, mut d) = (first.to_string(), MandateData::default());
    take_mandate(&mut status, &mut d, answer);
    [
        (i.status, vec![i.reference, i.reason, i.processed_on]),
        (status, vec![d.reference, d.mandate_reference, d.reason]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn mandate_in() -> MandateIn {
        MandateIn {
            customer_id: Some(Uuid::nil()),
            payer: Payer {
                name: "Oasis Retail LLC".into(),
                iban: "AE070331234567890123456".into(),
                kind: "business".into(),
                id_type: "trade_licence".into(),
                id_number: "CN-1234567".into(),
                reference: "C-0001".into(),
                mobile: Some("+971501234567".into()),
                email: Some("ap@oasis.ae".into()),
            },
            currency: "AED".into(),
            start_date: "2026-12-15".into(),
            expiry_date: Some("2027-12-31".into()),
            amount_type: "variable".into(),
            max_amount: Some(d("5000")),
            min_amount: Some(d("10")),
            frequency: "monthly".into(),
            purpose: Some("Monthly supplies".into()),
            form_file_id: None,
        }
    }

    fn fields(e: Errors) -> Vec<String> {
        e.0.into_iter().map(|(f, c)| format!("{f}:{c}")).collect()
    }

    #[test]
    fn mandates_are_checked_as_the_bridge_takes_them() {
        let today = date!(2026 - 12 - 15);
        assert!(fields(check_mandate(&mandate_in(), "AED", today)).is_empty());
        let mut m = mandate_in();
        m.payer.iban = "AE070331234567890123457".into();
        m.payer.name = "Oasis\nRetail".into();
        m.payer.id_number = "CN 1".into();
        m.payer.mobile = Some("050-123".into());
        m.start_date = "2026-12-14".into();
        m.min_amount = Some(d("5000.01"));
        m.frequency = "hourly".into();
        assert_eq!(
            fields(check_mandate(&m, "USD", today)),
            [
                "payer.name:invalid",
                "payer.iban:invalid",
                "payer.id_number:invalid",
                "payer.mobile:invalid",
                "currency:other_currency",
                "start_date:out_of_range",
                "min_amount:out_of_range",
                "frequency:invalid"
            ]
        );
        let mut fixed = mandate_in();
        fixed.amount_type = "fixed".into();
        assert_eq!(
            fields(check_mandate(&fixed, "AED", today)),
            ["min_amount:invalid"],
            "a fixed amount has no minimum"
        );
        fixed.min_amount = None;
        fixed.max_amount = Some(d("0.001"));
        assert_eq!(fields(check_mandate(&fixed, "AED", today)), ["max_amount:out_of_range"]);
        fixed.max_amount = Some(d("100.005"));
        assert_eq!(fields(check_mandate(&fixed, "AED", today)), ["max_amount:invalid_decimal"]);
    }

    fn mandate_data(kind: &str) -> MandateData {
        MandateData {
            amount_type: kind.into(),
            max_amount: d("1000"),
            min_amount: (kind == "variable").then(|| d("100")),
            start_date: "2026-12-01".into(),
            expiry_date: Some("2027-06-30".into()),
            ..Default::default()
        }
    }

    fn plan(list: &[(&str, &str)]) -> Vec<InstalmentIn> {
        list.iter().map(|(date, a)| InstalmentIn { date: (*date).into(), amount: Some(d(a)) }).collect()
    }

    #[test]
    fn instalments_stay_within_the_mandate_and_the_invoice() {
        let today = date!(2026 - 12 - 15);
        let m = mandate_data("variable");
        let ok = plan(&[("2026-12-15", "1000"), ("2027-01-15", "1000"), ("2027-02-15", "500.50")]);
        assert!(fields(check_instalments(&ok, &m, |_| d("2500.50"), today)).is_empty());
        assert_eq!(
            fields(check_instalments(&ok, &m, |_| d("2500.49"), today)),
            ["instalments:above_due"],
            "a cent over"
        );
        // 1,000 due now and 1,500.50 of retention released on 15 February.
        let later = |days: &[(&str, &str)]| {
            let due = |day| if day < date!(2027 - 02 - 15) { d("1000") } else { d("2500.50") };
            fields(check_instalments(&plan(days), &m, due, today))
        };
        assert!(later(&[("2026-12-15", "1000"), ("2027-02-15", "1000")]).is_empty());
        assert_eq!(later(&[("2026-12-15", "1000"), ("2027-02-14", "1000")]), ["instalments:above_due"], "a day early");
        let bad = plan(&[("2026-12-14", "99.99"), ("2027-07-01", "1000.01"), ("2027-01-01", "100")]);
        assert_eq!(
            fields(check_instalments(&bad, &m, |_| d("5000"), today)),
            [
                "instalments.0.date:out_of_range",
                "instalments.0.amount:out_of_range",
                "instalments.1.date:out_of_range",
                "instalments.1.amount:out_of_range"
            ],
            "yesterday, after the expiry, outside the limits"
        );
        let back = plan(&[("2027-01-15", "100"), ("2026-12-20", "100")]);
        assert_eq!(fields(check_instalments(&back, &m, |_| d("5000"), today)), ["instalments.1.date:out_of_range"]);
        let fixed = mandate_data("fixed");
        assert!(fields(check_instalments(&plan(&[("2026-12-20", "1000")]), &fixed, |_| d("1000"), today)).is_empty());
        assert_eq!(
            fields(check_instalments(&plan(&[("2026-12-20", "999.99")]), &fixed, |_| d("1000"), today)),
            ["instalments.0.amount:out_of_range"],
            "a fixed mandate takes its amount only"
        );
        assert_eq!(fields(check_instalments(&[], &m, |_| d("1000"), today)), ["instalments:out_of_range"]);
        let many: Vec<InstalmentIn> =
            (0..25).map(|_| InstalmentIn { date: "2026-12-20".into(), amount: Some(d("100")) }).collect();
        assert_eq!(fields(check_instalments(&many, &m, |_| d("1000000"), today)), ["instalments:out_of_range"]);
    }

    #[test]
    fn instalments_follow_the_mandates_frequency() {
        let today = date!(2026 - 12 - 15);
        let check = |frequency: &str, dates: &[&str]| {
            let m = MandateData { frequency: frequency.into(), expiry_date: None, ..mandate_data("variable") };
            let list: Vec<(&str, &str)> = dates.iter().map(|d| (*d, "100")).collect();
            fields(check_instalments(&plan(&list), &m, |_| d("5000"), today))
        };
        let soon = ["instalments.1.date:too_frequent"];
        for (frequency, too_soon, fine) in [
            ("daily", "2026-12-15", "2026-12-16"),
            ("weekly", "2026-12-21", "2026-12-22"),
            ("monthly", "2027-01-14", "2027-01-15"),
            ("quarterly", "2027-03-14", "2027-03-15"),
            ("half_yearly", "2027-06-14", "2027-06-15"),
            ("yearly", "2027-12-14", "2027-12-15"),
        ] {
            assert_eq!(check(frequency, &["2026-12-15", too_soon]), soon, "{frequency}: a day early");
            assert!(check(frequency, &["2026-12-15", fine]).is_empty(), "{frequency}: on the day");
        }
        // A month from the 31st is the month's last day; the next one counts from the day it fell on.
        assert!(check("monthly", &["2027-01-31", "2027-02-28", "2027-03-28"]).is_empty());
        assert_eq!(check("monthly", &["2027-01-31", "2027-02-27"]), soon);
    }

    fn instalment(status: &str) -> Instalment {
        Instalment {
            date: "2026-12-15".into(),
            amount: d("250"),
            key: "k1".into(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn bank_answers_move_instalments_once() {
        let mut i = instalment("unknown");
        take(&mut i, &json!({ "idempotency_key": "k1", "status": "pending", "reference": "COL\u{7}" }), false);
        assert_eq!(
            (i.status.as_str(), i.reference.as_deref()),
            ("pending", None),
            "a reference of letters and digits only"
        );
        take(
            &mut i,
            &json!({ "idempotency_key": "k1", "status": "paid", "processed_on": "2026-12-16", "reference": "COL-1" }),
            false,
        );
        assert_eq!(
            (i.status.as_str(), i.processed_on.as_deref(), i.reference.as_deref()),
            ("paid", Some("2026-12-16"), Some("COL-1"))
        );
        take(&mut i, &json!({ "idempotency_key": "k1", "status": "bounced" }), true);
        assert_eq!(i.status, "paid", "final statuses stay");
        let mut b = instalment("pending");
        take(
            &mut b,
            &json!({ "idempotency_key": "k1", "status": "bounced", "reason": "Account of Mr X closed" }),
            false,
        );
        assert_eq!((b.status.as_str(), b.reason.as_deref()), ("bounced", None), "free text is never kept");
        let mut b = instalment("pending");
        take(&mut b, &json!({ "idempotency_key": "k1", "status": "bounced", "reason": "INSUFFICIENT_FUNDS" }), false);
        assert_eq!(b.reason.as_deref(), Some("INSUFFICIENT_FUNDS"));
        // Nothing at the bank: "not sent" only once the wait is over, and only for what got no answer.
        let mut u = instalment("unknown");
        take(&mut u, &json!({ "idempotency_key": "k1", "status": "not_found" }), false);
        assert_eq!(u.status, "unknown");
        take(&mut u, &json!({ "idempotency_key": "k1", "status": "not_found" }), true);
        assert_eq!(u.status, "not_sent");
        let mut p = instalment("pending");
        take(&mut p, &json!({ "idempotency_key": "k1", "status": "not_found" }), true);
        assert_eq!(p.status, "pending");
        let mut other = instalment("unknown");
        take(&mut other, &json!({ "idempotency_key": "k2", "status": "paid" }), true);
        assert_eq!(other.status, "unknown", "another key's answer");
        take(&mut other, &json!({ "idempotency_key": "k1", "status": "done" }), true);
        assert_eq!(other.status, "unknown", "an unknown word");
    }

    #[test]
    fn a_payment_matched_by_hand_is_not_recorded_twice() {
        let mut i = instalment("paid");
        i.sent_at = Some("2026-12-15T06:00:00Z".into());
        let pay = |date: &str, amount: &str, reference: Option<&str>| invoices::Payment {
            id: Uuid::nil(),
            date: date.into(),
            amount: d(amount),
            method: "30".into(),
            reference: reference.map(str::to_string),
            online: false,
            provider: None,
            payout: None,
            applied_with: None,
            account: None,
            rate: None,
            deposit: None,
            cheque: None,
            reverse_settlement: false,
            voucher: None,
            voucher_balance: None,
            rate_missing: None,
        };
        let mut other = instalment("paid");
        (other.key, other.reference) = ("b".repeat(32), Some("COL-7".into()));
        let others = [other.clone()];
        let line = Some("BANK LINE");
        assert!(already_recorded(&[pay("2026-12-16", "250", line)], &i, &others), "its bank line, matched by hand");
        assert!(!already_recorded(&[pay("2026-12-14", "250", None)], &i, &others), "paid before it was sent");
        assert!(!already_recorded(&[pay("2026-12-16", "250.01", None)], &i, &others), "another amount");
        assert!(!already_recorded(&[pay("2026-12-16", "250", Some("DD COL-7"))], &i, &others), "another debit's");
        // The bank's own reference of its line, matched by hand, starts the way a debit's payment does.
        let by_hand = Some("DD COL-8 · 0193b4c2-0000-7000-8000-000000000001");
        assert!(already_recorded(&[pay("2026-12-16", "250", by_hand)], &i, &others), "a bank line, not a debit's");
        other.payment_id = Some(Uuid::from_u128(7));
        let mut kept = pay("2026-12-16", "250", Some("typed by hand"));
        kept.id = Uuid::from_u128(7);
        assert!(!already_recorded(&[kept], &i, &[other]), "another debit's, by its id");
        // Sent at 01:00 in the UAE, 21:00 UTC the day before: a payment of that day before is not its bank line.
        let mut early = instalment("paid");
        early.sent_at = Some("2026-12-14T21:00:00Z".into());
        assert!(!already_recorded(&[pay("2026-12-14", "250", None)], &early, &[]), "yesterday's payment");
        assert!(already_recorded(&[pay("2026-12-15", "250", None)], &early, &[]), "the UAE day it was sent");
    }

    #[test]
    fn due_instalments() {
        let today = date!(2026 - 12 - 15);
        assert!(instalment("scheduled").due(today));
        let mut later = instalment("scheduled");
        later.date = "2026-12-16".into();
        assert!(!later.due(today), "tomorrow's waits");
        assert!(instalment("not_sent").due(today));
        for s in ["unknown", "pending", "paid", "bounced", "rejected", "cancelled"] {
            assert!(!instalment(s).due(today), "{s}");
        }
    }

    #[test]
    fn one_debit_per_cycle_of_the_mandate() {
        let today = date!(2026 - 12 - 15);
        let on = v::parse_date;
        let due = [instalment("scheduled"), instalment("scheduled")];
        assert_eq!(next_due(&due, None, "monthly", today), Some(0), "the earliest, alone");
        for (last, frequency, next) in [
            ("2026-12-15", "daily", None),
            ("2026-11-16", "monthly", None),
            ("2026-11-15", "monthly", Some(0)),
            ("2026-12-08", "weekly", Some(0)),
            ("2026-12-09", "weekly", None),
        ] {
            assert_eq!(next_due(&due, on(last), frequency, today), next, "{last} {frequency}");
        }
        // What the bank has or had counts from the day it was sent; the rest never reached it.
        let sent = |status: &str| Instalment { sent_on: Some("2026-12-01".into()), ..instalment(status) };
        for s in ["unknown", "pending", "paid", "bounced", "rejected"] {
            assert_eq!(sent(s).went_on(), on("2026-12-01"), "{s}");
        }
        for s in ["scheduled", "not_sent", "cancelled"] {
            assert_eq!(sent(s).went_on(), None, "{s}");
        }
        // Sent before the day was kept: its time on the Gulf's clock.
        let old = Instalment { sent_at: Some("2026-11-14T21:00:00Z".into()), ..instalment("paid") };
        assert_eq!(old.went_on(), on("2026-11-15"));
    }

    #[test]
    fn only_an_active_mandate_of_the_same_bank_and_mode_collects() {
        let today = date!(2026 - 12 - 15);
        let route = PayRoute {
            feed: Uuid::nil(),
            provider: "bank".into(),
            provider_name: "Bank".into(),
            account: "1".into(),
            bank_account_id: Uuid::nil(),
            sandbox: false,
        };
        let mandate = |status: &str, provider: &str, sandbox: bool, expiry: Option<&str>| Mandate {
            id: Uuid::nil(),
            customer_id: Uuid::nil(),
            status: status.into(),
            data: MandateData {
                provider: provider.into(),
                sandbox,
                expiry_date: expiry.map(str::to_string),
                mandate_reference: Some("MDT-0001".into()),
                ..Default::default()
            },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        assert_eq!(
            usable(&mandate("active", "bank", false, Some("2026-12-15")), &route, today).as_deref(),
            Some("MDT-0001")
        );
        for (m, why) in [
            (mandate("active", "bank", true, None), "registered in a sandbox, sent live"),
            (mandate("active", "other", false, None), "another bank"),
            (mandate("pending", "bank", false, None), "not approved"),
            (mandate("active", "bank", false, Some("2026-12-14")), "expired"),
        ] {
            assert_eq!(usable(&m, &route, today), None, "{why}");
        }
        // What the screen offers is what sending checks (`sendable`): each refusal with its code.
        let collection = |provider: Option<&str>, sandbox: Option<bool>| Collection {
            id: Uuid::nil(),
            invoice_id: Uuid::nil(),
            mandate_id: Uuid::nil(),
            status: "approved".into(),
            data: CollectionData { provider: provider.map(str::to_string), sandbox, ..Default::default() },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let active = mandate("active", "bank", false, Some("2026-12-15"));
        let code = |r: AppResult<String>| match r {
            Ok(m) => m,
            Err(AppError::Api { code, .. }) => code.to_string(),
            Err(e) => panic!("{e:?}"),
        };
        for (c, m, route, enabled, want) in [
            (collection(None, None), &active, Some(&route), true, "MDT-0001"),
            (collection(Some("bank"), Some(false)), &active, Some(&route), true, "MDT-0001"),
            (collection(None, None), &active, Some(&route), false, "direct_debits_off"),
            (collection(None, None), &active, None, true, "direct_debits_unavailable"),
            (collection(Some("other"), Some(false)), &active, Some(&route), true, "direct_debits_unavailable"),
            (collection(Some("bank"), Some(true)), &active, Some(&route), true, "bank_mode_changed"),
            (
                collection(None, None),
                &mandate("active", "bank", false, Some("2026-12-14")),
                Some(&route),
                true,
                "mandate_not_active",
            ),
            (
                collection(None, None),
                &mandate("cancelled", "bank", false, None),
                Some(&route),
                true,
                "mandate_not_active",
            ),
        ] {
            assert_eq!(code(sendable(&c, m, route, enabled, today)), want);
        }
    }

    #[test]
    fn mandate_answers() {
        let (mut status, mut d) = ("unknown".to_string(), MandateData::default());
        take_mandate(&mut status, &mut d, &json!({ "status": "pending", "reference": "REG-0001" }));
        assert_eq!((status.as_str(), d.reference.as_deref()), ("pending", Some("REG-0001")));
        take_mandate(&mut status, &mut d, &json!({ "status": "not_found" }));
        assert_eq!(status, "pending", "not found changes nothing");
        take_mandate(&mut status, &mut d, &json!({ "status": "active", "mandate_reference": "MDT-0001" }));
        assert_eq!((status.as_str(), d.mandate_reference.as_deref()), ("active", Some("MDT-0001")));
        take_mandate(&mut status, &mut d, &json!({ "status": "active", "mandate_reference": "MDT-0002" }));
        assert_eq!(
            d.mandate_reference.as_deref(),
            Some("MDT-0001"),
            "collections sent under the first are asked under it"
        );
        take_mandate(&mut status, &mut d, &json!({ "status": "rejected", "reason": "AC04" }));
        assert_eq!((status.as_str(), d.reason.as_deref()), ("rejected", Some("AC04")));
        assert_eq!(mask("AE070331234567890123456"), "AE07…3456");
    }
}
