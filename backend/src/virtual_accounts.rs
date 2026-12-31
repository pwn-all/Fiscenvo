//! Virtual accounts (docs/VIRTUAL-ACCOUNTS.md): an IBAN per customer at the company's bank, opened on request
//! through the bank bridge (`virtual_accounts`, docs/BANK-CONNECTORS.md). Once open, its IBAN is where that
//! customer pays: the bank details of its invoices (the e-invoice's payee account, IBT-084) and the payment
//! instruction on its statements. Bank lines that name it are suggested for, and matched to, that customer's
//! invoices (`bank.rs`); the bank's statement of it is the evidence of who paid, kept in Files on request.
//!
//! - One live virtual account per customer (pending, active or closing: a unique index). Its number, IBAN and the
//!   references of its statement's lines are sealed with the company key (`virtual_accounts.data`).
//! - Opening and closing one is a change at the bank: owners and admins only, signed in or with a `full` API token
//!   (`integrations::http_access`); the assistant has no tool for it. The row's id is the idempotency key (a restored
//!   backup keeps the old one, `VaData::key`), so a retry is the same request at the bank. Accountants fetch its statement; whoever sees sales and the bank sees it.
//! - Audit rows carry ids only.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::bank::norm;
use crate::bankfeeds::{self, PayRoute};
use crate::company::{Bank, CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::io::Sheet;
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, customers, invoices, rfc3339};

const AAD: &str = "virtual_accounts";
const FEATURE: &str = "virtual_accounts";
/// Statement references kept per virtual account for matching bank lines (the latest).
const MAX_REFS: usize = 500;
const MAX_DAYS: i64 = 366;

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "virtual_accounts.data",
    aad: AAD,
    select: "SELECT id, data FROM virtual_accounts WHERE company_id = $1",
    update: "UPDATE virtual_accounts SET data = $2 WHERE id = $1",
}];

/// The sealed part of a virtual account.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct VaData {
    /// The app bank account its payments land in, and that account's id at the bank.
    bank_account_id: Option<Uuid>,
    account: String,
    provider: String,
    provider_name: String,
    /// Opened in a bank's test environment: no real money moves.
    sandbox: bool,
    /// What the bank knows the customer as.
    reference: String,
    number: Option<String>,
    iban: Option<String>,
    currency: Option<String>,
    /// The bank's reason code, or the bridge's error code while the bank's answer is unknown.
    reason: Option<String>,
    /// References of the bank's statement lines of it: bank lines naming one were paid through it.
    refs: Vec<String>,
    /// The idempotency key the bank knows its opening by, when it is not the row's id: a restored backup renews ids
    /// and keeps the old one here (`backup::apply_rows`).
    #[serde(skip_serializing_if = "String::is_empty")]
    key: String,
    /// Closings the bank refused: the next one goes under a new key, as the bank answers a key it refused with that
    /// refusal again.
    close_refusals: u32,
}

struct Va {
    id: Uuid,
    customer_id: Uuid,
    status: String,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    data: VaData,
}

impl Va {
    fn key(&self) -> String {
        if self.data.key.is_empty() { self.id.to_string() } else { self.data.key.clone() }
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Va> {
    let id: Uuid = r.get("id");
    Ok(Va {
        id,
        customer_id: r.get("customer_id"),
        status: r.get("status"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
        data: open_doc(&ctx.dek, AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
    })
}

const COLUMNS: &str = "id, customer_id, status, created_at, updated_at, data";

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Va>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM virtual_accounts WHERE company_id = $1 ORDER BY created_at"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

/// The customer's live virtual account, else its latest.
async fn latest(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Option<Va>> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM virtual_accounts WHERE company_id = $1 AND customer_id = $2 \
         ORDER BY status IN ('pending', 'active', 'closing') DESC, created_at DESC LIMIT 1"
    )))
    .bind(ctx.id)
    .bind(customer)
    .fetch_optional(&st.db)
    .await?;
    r.map(|r| decode(ctx, &r)).transpose()
}

/// Writes `va` back only while its status is still `was` (as read): a statement fetched while another request closed
/// the account must not make it open again (and printed on invoices). Without `data`, its status only: a closing
/// changes nothing else, and the references a statement stored meanwhile stay.
async fn save(st: &AppState, ctx: &CompanyCtx, va: &Va, was: &str, data: bool) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, va, was, data).await?;
    tx.commit().await?;
    Ok(())
}

async fn save_in(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, va: &Va, was: &str, data: bool) -> AppResult<()> {
    let done = sqlx::query(
        "UPDATE virtual_accounts SET status = $3, data = coalesce($4, data), updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND status = $5",
    )
    .bind(va.id)
    .bind(ctx.id)
    .bind(&va.status)
    .bind(data.then(|| seal_doc(&ctx.dek, AAD, va.id, &va.data)))
    .bind(was)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("virtual_account_changed", "The virtual account changed meanwhile: reload it"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The bridge's answers (untrusted: a company may run its own bridge)
// ---------------------------------------------------------------------------

/// A bank code: capital letters, digits and underscores.
fn code_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// What the bridge said about a virtual account.
#[derive(Debug, PartialEq)]
pub(crate) struct Answer {
    /// `pending`, `active`, `rejected`, `closed` or `not_found`.
    status: &'static str,
    number: Option<String>,
    /// Only an IBAN whose check digits hold.
    pub(crate) iban: Option<String>,
    currency: Option<String>,
    /// The bank's reason code.
    reason: Option<String>,
}

/// The bridge's answer about a virtual account; `None` when it is not one.
pub(crate) fn answer(v: &Value) -> Option<Answer> {
    let a = &v["virtual_account"];
    let status = ["pending", "active", "rejected", "closed", "not_found"].into_iter().find(|s| a["status"] == *s)?;
    let text = |k: &str| a[k].as_str().map(str::trim).filter(|x| !x.is_empty());
    Some(Answer {
        status,
        number: text("id").filter(|n| n.len() <= 34 && n.bytes().all(|b| b.is_ascii_alphanumeric())).map(String::from),
        iban: text("iban").map(|i| i.replace(' ', "").to_uppercase()).filter(|i| v::is_iban(i)),
        currency: text("currency")
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))
            .map(String::from),
        reason: text("reason").filter(|r| code_ok(r)).map(String::from),
    })
}

/// One line of the bank's statement of a virtual account.
#[derive(Debug, PartialEq)]
pub(crate) struct VaLine {
    id: String,
    date: Date,
    /// Signed: money in is positive.
    amount: Decimal,
    currency: String,
    description: String,
    reference: Option<String>,
}

/// A PDF is the evidence for the entire requested period (CD 74/2023, Arts. 2 and 4). Reject a partial
/// or malformed response before it supplies either a matching reference or a document.
pub(crate) fn statement_lines(v: &Value) -> AppResult<Vec<VaLine>> {
    let incomplete = || {
        AppError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            "virtual_statement_incomplete",
            "Request a shorter period or check the bank's statement data",
        )
    };
    let lines = v["lines"].as_array().ok_or_else(incomplete)?;
    if lines.len() > crate::reports::MAX_ROWS
        || (!v["next_cursor"].is_null() && v["next_cursor"] != "")
        || v["has_more"] == true
    {
        return Err(incomplete());
    }
    let cut = |s: &str, n: usize| s.chars().filter(|c| !c.is_control()).take(n).collect::<String>();
    lines
        .iter()
        .map(|l| {
            let s = |k: &str| l[k].as_str().map(str::trim).filter(|x| !x.is_empty());
            let currency = s("currency").filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()))?;
            Some(VaLine {
                id: cut(s("id")?, 100),
                date: v::parse_date(s("booking_date")?)?,
                amount: s("amount")?.parse().ok()?,
                currency: currency.to_string(),
                description: cut(s("description").unwrap_or_default(), 200),
                reference: s("reference").map(|r| cut(r, 100)),
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(incomplete)
}

// ---------------------------------------------------------------------------
// What other modules read
// ---------------------------------------------------------------------------

fn reaches(va: &Va, route: &PayRoute) -> bool {
    Some(route.bank_account_id) == va.data.bank_account_id
        && route.provider == va.data.provider
        && route.sandbox == va.data.sandbox
}

/// A test IBAN may name a real recipient at the live bank. Only include test records
/// while the same provider still offers the mapped account exclusively in its sandbox.
async fn usable_accounts(st: &AppState, ctx: &CompanyCtx, mut records: Vec<Va>) -> AppResult<Vec<Va>> {
    if records.iter().any(|va| va.data.sandbox) {
        let routes = bankfeeds::pay_routes(st, ctx, FEATURE).await?;
        records.retain(|va| {
            !va.data.sandbox
                || (routes.iter().any(|o| reaches(va, o))
                    && !routes.iter().any(|o| Some(o.bank_account_id) == va.data.bank_account_id && !o.sandbox))
        });
    }
    Ok(records)
}

/// What names a virtual account in a bank line (normalised as `bank::norm`), and the app bank account whose lines it
/// counts on (`None`: any).
pub(crate) type Identifier = (String, Option<Uuid>);

/// Per customer, what names its virtual account: the number and the IBAN anywhere, the references of its statement's
/// lines only on the account it pays into (another bank gives the same reference to another payer), six characters or
/// more. Closed ones still name their customer; one that several customers' accounts name (a test bank's fixed answers,
/// a bridge's mistake) names none of them.
pub(crate) async fn identifiers(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, Vec<Identifier>>> {
    let mut owner: HashMap<Identifier, Option<Uuid>> = HashMap::new();
    for va in usable_accounts(st, ctx, load_all(st, ctx).await?).await? {
        let d = va.data;
        let own = d.number.iter().chain(&d.iban).map(|s| (norm(s), None));
        let learned = d.refs.iter().filter(|_| d.bank_account_id.is_some()).map(|s| (norm(s), d.bank_account_id));
        for id in own.chain(learned).filter(|(s, _)| s.chars().count() >= 6) {
            let c = owner.entry(id).or_insert(Some(va.customer_id));
            if *c != Some(va.customer_id) {
                *c = None;
            }
        }
    }
    let mut out: HashMap<Uuid, Vec<Identifier>> = HashMap::new();
    for (id, c) in owner {
        if let Some(c) = c {
            out.entry(c).or_default().push(id);
        }
    }
    Ok(out)
}

/// A customer with a live virtual account is not deleted: purged with it, the account would stay open at the bank with
/// nothing left in the app to close it or to name its payer.
pub(crate) async fn ensure_none_live(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, customer: Uuid) -> AppResult<()> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM virtual_accounts WHERE company_id = $1 AND customer_id = $2 \
         AND status IN ('pending', 'active', 'closing'))",
    )
    .bind(ctx.id)
    .bind(customer)
    .fetch_one(&mut *tx)
    .await?;
    if live {
        return Err(AppError::conflict("virtual_account_open", "Close the customer's virtual account first"));
    }
    Ok(())
}

/// Where the customer pays an invoice in `currency`: its open virtual account's IBAN, with the bank and BIC of the
/// app account it pays into; `None` without one (the company's own bank details stay).
pub(crate) async fn payee(
    st: &AppState,
    ctx: &CompanyCtx,
    customer: Uuid,
    currency: &str,
    own: Option<&Bank>,
) -> AppResult<Option<(Uuid, Bank)>> {
    let active = latest(st, ctx, customer).await?.filter(|va| va.status == "active");
    let Some(va) = usable_accounts(st, ctx, active.into_iter().collect()).await?.pop() else { return Ok(None) };
    let Some(iban) = va.data.iban.filter(|_| va.data.currency.as_deref().is_none_or(|c| c == currency)) else {
        return Ok(None);
    };
    let (bank_name, swift) = match va.data.bank_account_id {
        Some(a) => crate::bank::bank_details(st, ctx, a).await?,
        None => (None, None),
    };
    Ok(Some((
        va.id,
        Bank { bank_name, account_name: own.and_then(|b| b.account_name.clone()), iban: Some(iban), swift },
    )))
}

/// Keep a selected IBAN active until the issue or correction commits. The closing step updates the same row.
pub(crate) async fn hold_payee(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<()> {
    let Some(id) = id else { return Ok(()) };
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM virtual_accounts WHERE company_id=$1 AND id=$2 AND status='active' FOR SHARE",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_optional(tx)
    .await?
    .ok_or_else(|| AppError::conflict("virtual_account_changed", "Reload the customer's payment instructions"))?;
    Ok(())
}

/// The IBAN and currency a customer's statement asks to be paid to, per customer.
pub(crate) async fn pay_to(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, Value>> {
    let active = load_all(st, ctx).await?.into_iter().filter(|va| va.status == "active").collect();
    Ok(usable_accounts(st, ctx, active)
        .await?
        .into_iter()
        .filter_map(|va| Some((va.customer_id, json!({ "iban": va.data.iban?, "currency": va.data.currency }))))
        .collect())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn out(va: &Va, banks: &[(Uuid, String, String)]) -> Value {
    let d = &va.data;
    json!({
        "id": va.id, "customer_id": va.customer_id, "status": va.status, "number": d.number, "iban": d.iban,
        "currency": d.currency, "bank_account_id": d.bank_account_id,
        "bank_account": d.bank_account_id.and_then(|a| banks.iter().find(|b| b.0 == a)).map(|b| &b.1),
        "provider": d.provider_name, "sandbox": d.sandbox, "reason": d.reason,
        "created_at": rfc3339(va.created_at), "updated_at": rfc3339(va.updated_at),
    })
}

/// The accounts a new virtual account can pay into: mapped by a connection whose bank offers them, not archived.
async fn offers(st: &AppState, ctx: &CompanyCtx, banks: &[(Uuid, String, String)]) -> AppResult<Vec<PayRoute>> {
    let mut list = bankfeeds::pay_routes(st, ctx, FEATURE).await?;
    list.retain(|o| banks.iter().any(|b| b.0 == o.bank_account_id));
    Ok(list)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    customers::load(&st.db, &ctx, customer).await?;
    let banks = crate::bank::account_names(&st, &ctx).await?;
    let va = latest(&st, &ctx, customer).await?;
    let live = va.as_ref().is_some_and(|v| ["pending", "active", "closing"].contains(&v.status.as_str()));
    // Only those who may open one are offered the accounts (it asks the bridge).
    let offers: Vec<Value> = if live || ctx.role < Role::Admin {
        Vec::new()
    } else {
        offers(&st, &ctx, &banks)
            .await?
            .iter()
            .filter_map(|o| {
                let b = banks.iter().find(|b| b.0 == o.bank_account_id)?;
                Some(json!({ "bank_account_id": b.0, "name": b.1, "currency": b.2, "provider": o.provider_name,
                             "sandbox": o.sandbox }))
            })
            .collect()
    };
    let mut details = va.as_ref().map(|v| out(v, &banks));
    if live
        && let (Some(va), Some(details)) = (va, &mut details)
        && va.data.sandbox
        && usable_accounts(&st, &ctx, vec![va]).await?.is_empty()
    {
        details["sandbox_disconnected"] = json!(true);
    }
    Ok(Json(json!({ "virtual_account": details, "offers": offers })))
}

#[derive(Deserialize)]
struct CreateIn {
    bank_account_id: Uuid,
}

/// Writes the bridge's answer into the row; `not_found`: the bank never received the creation.
fn apply(va: &mut Va, v: &Value) -> AppResult<&'static str> {
    let a = answer(v).ok_or_else(unexpected)?;
    match a.status {
        "not_found" => return Ok(a.status),
        // An open one without a number is no answer the app can print.
        "active" if a.number.is_none() && va.data.number.is_none() => return Err(unexpected()),
        s => va.status = s.into(),
    }
    va.data.number = a.number.or(va.data.number.take());
    va.data.iban = a.iban.or(va.data.iban.take());
    va.data.currency = a.currency.or(va.data.currency.take());
    va.data.reason = a.reason;
    Ok(a.status)
}

fn unexpected() -> AppError {
    AppError::new(axum::http::StatusCode::BAD_GATEWAY, "bank_unavailable", "The bank bridge sent an unexpected answer")
}

fn code(e: &AppError) -> String {
    match e {
        AppError::Api { code, .. } => (*code).to_string(),
        AppError::Validation(_) => "invalid".into(),
        AppError::Internal(_) => "internal".into(),
    }
}

/// Asks the bank to open the virtual account `va` (again, with the same key: the same request at the bank). An
/// answer lost on the way, or one the app cannot read, leaves it pending: refreshing asks the bank with the same key.
async fn send_create(st: &AppState, ctx: &CompanyCtx, va: &mut Va, feed: Uuid, name: &str) -> AppResult<()> {
    let body = json!({ "action": "create", "account": va.data.account, "reference": va.data.reference,
                       "name": name.chars().take(105).collect::<String>(), "idempotency_key": va.key() });
    match bankfeeds::capability(st, ctx, feed, FEATURE, FEATURE, body, false).await.and_then(|v| apply(va, &v)) {
        Ok(_) => Ok(()),
        Err(AppError::Api { code: "bank_unavailable", .. }) => {
            va.data.reason = Some("bank_unavailable".into());
            Ok(())
        }
        Err(e) => Err(e),
    }
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
    Input(req): Input<CreateIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("virtual-account:{}", ctx.id), 30, 3600).await?;
    let c = customers::load(&st.db, &ctx, customer).await?;
    let banks = crate::bank::account_names(&st, &ctx).await?;
    let offer = offers(&st, &ctx, &banks)
        .await?
        .into_iter()
        .find(|o| o.bank_account_id == req.bank_account_id)
        .ok_or_else(|| AppError::field("bank_account_id", "invalid"))?;
    let mut va = Va {
        id: Uuid::now_v7(),
        customer_id: c.id,
        status: "pending".into(),
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
        data: VaData {
            bank_account_id: Some(offer.bank_account_id),
            account: offer.account.clone(),
            provider: offer.provider.clone(),
            provider_name: offer.provider_name.clone(),
            sandbox: offer.sandbox,
            reference: c.id.simple().to_string(),
            ..Default::default()
        },
    };
    let mut tx = ctx.begin(&st.db).await?;
    // The customer as it is now, held until this commits: a deletion meanwhile waits and then sees this account
    // (`trash::move_to_trash`), or went first and this one is refused.
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM customers WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(c.id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let made = sqlx::query(
        "INSERT INTO virtual_accounts (id, company_id, customer_id, status, created_by, data) VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT DO NOTHING",
    )
    .bind(va.id)
    .bind(ctx.id)
    .bind(c.id)
    .bind(&va.status)
    .bind(ctx.auth.user_id)
    .bind(seal_doc(&ctx.dek, AAD, va.id, &va.data))
    .execute(&mut *tx)
    .await?;
    if made.rows_affected() == 0 {
        return Err(AppError::conflict("virtual_account_exists", "This customer already has a virtual account"));
    }
    tx.commit().await?;
    if let Err(e) = send_create(&st, &ctx, &mut va, offer.feed, c.data.legal_name()).await {
        // Refused before the bank opened anything (or by the bank itself): nothing is left behind.
        sqlx::query("DELETE FROM virtual_accounts WHERE id = $1 AND company_id = $2")
            .bind(va.id)
            .bind(ctx.id)
            .execute(&st.db)
            .await?;
        return Err(e);
    }
    save(&st, &ctx, &va, "pending", true).await?;
    ctx.audit(&st.db, "virtual_account.created", json!({ "virtual_account_id": va.id, "customer_id": c.id })).await;
    Ok(Json(out(&va, &banks)))
}

/// The connection to reach a virtual account through: one mapping its app account, whose bank offers them.
async fn route(st: &AppState, ctx: &CompanyCtx, va: &Va) -> AppResult<PayRoute> {
    bankfeeds::pay_routes(st, ctx, FEATURE)
        .await?
        .into_iter()
        // A test environment's account never through a live connection (its number may be a real one there).
        .find(|o| reaches(va, o))
        .ok_or_else(|| AppError::conflict("bank_not_supported", "No bank connection reaches this virtual account now"))
}

async fn live(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Va> {
    latest(st, ctx, customer)
        .await?
        .filter(|v| ["pending", "active", "closing"].contains(&v.status.as_str()))
        .ok_or_else(AppError::not_found)
}

/// Asks the bank where a pending creation or closing stands.
async fn refresh(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("virtual-account:{}", ctx.id), 30, 3600).await?;
    let c = customers::load(&st.db, &ctx, customer).await?;
    let mut va = live(&st, &ctx, customer).await?;
    let was = va.status.clone();
    let offer = route(&st, &ctx, &va).await?;
    match va.status.as_str() {
        "pending" => {
            let body = json!({ "action": "status", "account": va.data.account, "idempotency_key": va.key() });
            let v = bankfeeds::capability(&st, &ctx, offer.feed, FEATURE, FEATURE, body, false).await?;
            // Never received: sent again with the same key; refused now, it is no longer pending (a busy connection or
            // the bank's limit refused nothing: it stays pending for the next refresh).
            if apply(&mut va, &v)? == "not_found"
                && let Err(e) = send_create(&st, &ctx, &mut va, offer.feed, c.data.legal_name()).await
            {
                if !matches!(e, AppError::Api { code: "sync_running" | "bank_rate_limited", .. }) {
                    (va.status, va.data.reason) = ("rejected".into(), Some(code(&e)));
                    save(&st, &ctx, &va, &was, true).await?;
                }
                return Err(e);
            }
        }
        "closing" => send_close(&st, &ctx, &mut va, offer.feed).await?,
        // Open: nothing to ask, and nothing written back over a close made meanwhile.
        _ => return Ok(Json(out(&va, &crate::bank::account_names(&st, &ctx).await?))),
    }
    if was == "pending" {
        save(&st, &ctx, &va, &was, true).await?;
    }
    Ok(Json(out(&va, &crate::bank::account_names(&st, &ctx).await?)))
}

async fn close_status(st: &AppState, ctx: &CompanyCtx, va: &mut Va, status: &str) -> AppResult<()> {
    let was = std::mem::replace(&mut va.status, status.to_string());
    let mut tx = ctx.begin(&st.db).await?;
    let refused = status == "active";
    if refused {
        // Counted on the data as stored now, under the row's lock: a statement's references written meanwhile stay.
        let r = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM virtual_accounts WHERE id = $1 AND company_id = $2 FOR UPDATE"
        )))
        .bind(va.id)
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        va.data = decode(ctx, &r)?.data;
        va.data.close_refusals += 1;
    }
    save_in(&mut tx, ctx, va, &was, refused).await?;
    if was != status {
        let action = match status {
            "closing" => "virtual_account.closing",
            "closed" => "virtual_account.closed",
            _ => "virtual_account.close_refused",
        };
        ctx.audit_tx(&mut tx, action, json!({ "virtual_account_id": va.id, "customer_id": va.customer_id })).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn send_close(st: &AppState, ctx: &CompanyCtx, va: &mut Va, feed: Uuid) -> AppResult<()> {
    let number = va.data.number.clone().ok_or_else(|| AppError::conflict("virtual_account_pending", "Not open yet"))?;
    let key = match va.data.close_refusals {
        0 => format!("{}:close", va.key()),
        n => format!("{}:close:{n}", va.key()),
    };
    let body = json!({ "action": "close", "account": va.data.account, "id": number, "idempotency_key": key });
    let lease = bankfeeds::lease(st, feed).await?;
    let result = async {
        let fresh = va.status == "active";
        // Commit before dispatch. A lost reply or a failed local commit must leave a retryable record
        // which cannot be selected as the payee for a new invoice.
        close_status(st, ctx, va, "closing").await?;
        match bankfeeds::call_locked(st, ctx, feed, FEATURE, FEATURE, body).await {
            Ok(v) => match answer(&v).map(|a| a.status) {
                Some("closed") => close_status(st, ctx, va, "closed").await,
                Some("pending") => Ok(()),
                _ => Err(unexpected()),
            },
            Err(bankfeeds::Fail::Bridge("provider_unavailable")) => Ok(()),
            Err(e) => {
                // A definite refusal of the first call means nothing was sent. A retry's refusal
                // says nothing about an earlier call whose answer was lost.
                if fresh {
                    close_status(st, ctx, va, "active").await?;
                }
                Err(e.into())
            }
        }
    }
    .await;
    lease.release().await;
    result
}

/// Closes the customer's virtual account at the bank: it no longer takes payments nor is printed.
async fn close(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("virtual-account:{}", ctx.id), 30, 3600).await?;
    customers::load(&st.db, &ctx, customer).await?;
    let mut va = live(&st, &ctx, customer).await?;
    if va.status == "pending" {
        return Err(AppError::conflict("virtual_account_pending", "The bank has not opened it yet: refresh first"));
    }
    let offer = route(&st, &ctx, &va).await?;
    send_close(&st, &ctx, &mut va, offer.feed).await?;
    Ok(Json(out(&va, &crate::bank::account_names(&st, &ctx).await?)))
}

#[derive(Deserialize)]
struct StatementIn {
    from: String,
    to: String,
    /// Keep it in Files, linked to the customer.
    #[serde(default)]
    save: bool,
}

/// The bank's statement of the customer's virtual account: its lines, remembered for matching bank lines, and on
/// request a PDF in Files linked to the customer.
async fn statement(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
    Input(req): Input<StatementIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    let (from, to) = (v::parse_date(&req.from), v::parse_date(&req.to));
    if from.is_none() {
        e.add("from", "invalid_date");
    }
    match (from, to) {
        (_, None) => e.add("to", "invalid_date"),
        (Some(f), Some(t)) if f > t || (t - f).whole_days() >= MAX_DAYS => e.add("to", "out_of_range"),
        (_, Some(t)) if t > invoices::today() => e.add("to", "out_of_range"),
        _ => {}
    }
    e.finish()?;
    let (from, to) = (from.expect("checked"), to.expect("checked"));
    st.guard.hit(&format!("virtual-account-statement:{}", ctx.id), 30, 3600).await?;
    let c = customers::load(&st.db, &ctx, customer).await?;
    let mut va = latest(&st, &ctx, customer).await?.ok_or_else(AppError::not_found)?;
    let number = va.data.number.clone().ok_or_else(|| AppError::conflict("virtual_account_pending", "Not open yet"))?;
    let offer = route(&st, &ctx, &va).await?;
    let body = json!({ "action": "statement", "account": va.data.account, "id": number,
                       "from": from.to_string(), "to": to.to_string() });
    let v = bankfeeds::capability(&st, &ctx, offer.feed, FEATURE, FEATURE, body, false).await?;
    let lines = statement_lines(&v)?;
    // In the currency of the account it pays into: only that account's lines are matched by them (`identifiers`).
    let accounts = crate::bank::account_names(&st, &ctx).await?;
    let paid_into = accounts.iter().find(|(id, ..)| Some(*id) == va.data.bank_account_id).map(|(_, _, c)| c.as_str());
    let learned = lines.iter().filter(|l| Some(l.currency.as_str()) == paid_into);
    let refs: Vec<String> = learned.filter_map(|l| l.reference.clone()).filter(|r| norm(r).len() >= 6).collect();
    if refs.iter().any(|r| !va.data.refs.contains(r)) {
        // Added to the references as stored now, under the row's lock: a statement asked meanwhile keeps its own.
        let mut tx = ctx.begin(&st.db).await?;
        let r = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM virtual_accounts WHERE id = $1 AND company_id = $2 FOR UPDATE"
        )))
        .bind(va.id)
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        let was = va.status.clone();
        va = decode(&ctx, &r)?;
        for r in refs {
            if !va.data.refs.contains(&r) {
                va.data.refs.push(r);
            }
        }
        let over = va.data.refs.len().saturating_sub(MAX_REFS);
        va.data.refs.drain(..over);
        save_in(&mut tx, &ctx, &va, &was, true).await?;
        tx.commit().await?;
    }
    let file = if req.save {
        let company = ctx.profile(&st.db).await?.display_name().to_string();
        let sheet = Sheet {
            title: format!("Virtual account statement / كشف الحساب الافتراضي · {number}"),
            note: format!("{} · {} · {from} – {to}", c.data.legal_name(), va.data.iban.as_deref().unwrap_or(&number)),
            header: ["Date / التاريخ", "Details / التفاصيل", "Reference / المرجع", "Amount / المبلغ"]
                .map(String::from)
                .to_vec(),
            numeric: vec![false, false, false, true],
            rows: lines
                .iter()
                .map(|l| {
                    let reference = l.reference.clone().unwrap_or_default();
                    vec![l.date.to_string(), l.description.clone(), reference, format!("{} {}", l.currency, l.amount)]
                })
                .collect(),
            strong: Vec::new(),
        };
        let pdf = crate::reports::render_pdf(company, format!("Virtual account {number}"), vec![sheet]).await?;
        let name = format!("{}.pdf", crate::reports::file_name(&format!("Virtual account {number} {from} {to}")));
        let link = crate::files::RecordLink { kind: "customer".into(), id: c.id, label: c.data.name.clone() };
        Some(crate::files::store_generated(&st, &ctx, &name, &pdf, "application/pdf", vec![link]).await?)
    } else {
        None
    };
    ctx.audit(&st.db, "virtual_account.statement", json!({ "virtual_account_id": va.id, "file_id": file })).await;
    let lines: Vec<Value> = lines
        .iter()
        .map(|l| {
            json!({ "id": l.id, "date": l.date.to_string(), "amount": l.amount, "currency": l.currency,
                         "description": l.description, "reference": l.reference })
        })
        .collect();
    Ok(Json(json!({ "lines": lines, "file_id": file, "sandbox": va.data.sandbox })))
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/customers/{id}/virtual-account";
    Router::new()
        .route(p, get(read).post(create).delete(close))
        .route(&format!("{p}/refresh"), post(refresh))
        .route(&format!("{p}/statement"), post(statement))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_answers_are_checked() {
        let a = answer(&json!({ "virtual_account": { "id": "000012345678", "iban": "AE30 0330 0000 0001 2345 678",
                                                      "currency": "AED", "status": "active" } }))
        .unwrap();
        assert_eq!(
            a,
            Answer {
                status: "active",
                number: Some("000012345678".into()),
                iban: Some("AE300330000000012345678".into()),
                currency: Some("AED".into()),
                reason: None
            }
        );
        // A bad IBAN (check digits), number, currency or reason is dropped; an unknown status is no answer.
        let b =
            answer(&json!({ "virtual_account": { "id": "12 34", "iban": "AE990330000000012345678", "currency": "aed",
                                                      "status": "rejected", "reason": "Account of Mr X" } }))
            .unwrap();
        assert_eq!(b, Answer { status: "rejected", number: None, iban: None, currency: None, reason: None });
        let c = answer(&json!({ "virtual_account": { "status": "rejected", "reason": "INVALID_REFERENCE" } })).unwrap();
        assert_eq!(c.reason.as_deref(), Some("INVALID_REFERENCE"));
        assert!(answer(&json!({ "virtual_account": { "status": "open" } })).is_none());
        assert!(answer(&json!({ "lines": [] })).is_none());
    }

    #[test]
    fn statement_lines_need_id_date_amount_currency() {
        let v = json!({ "lines": [
            { "id": "a", "booking_date": "2026-12-01", "amount": "100.00", "currency": "AED", "description": "In", "reference": "TT2612010000417" },
            { "id": "b", "booking_date": "01/12/2026", "amount": "1", "currency": "AED" },
            { "id": "c", "booking_date": "2026-12-01", "amount": "x", "currency": "AED" },
            { "booking_date": "2026-12-01", "amount": "1", "currency": "AED" },
            { "id": "d", "booking_date": "2026-12-01", "amount": "1", "currency": "aed" }] });
        assert!(statement_lines(&v).is_err());
        let lines = statement_lines(&json!({"lines":[v["lines"][0]]})).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].amount, lines[0].reference.as_deref()), (Decimal::new(10000, 2), Some("TT2612010000417")));
        assert_eq!(norm("AE30 0330-0000"), "AE3003300000");
    }
}
