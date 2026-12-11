//! Point of sale (docs/POS.md): register sessions, sales and refunds at a shop counter.
//!
//! A sale is an ordinary invoice built from catalogue items and issued through the invoice engine (in the
//! POS number series), with its payments already in the document; a refund is a credit note against the
//! sale with the money paid back. The ledger, the VAT return and stock therefore follow from the documents
//! as for any invoice. Only what documents cannot carry lives here: which session took the money, the change
//! handed back, the drawer's float, cash in and out, and the count at closing, whose difference posts to cash
//! over and short.
use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::{self, CustomerData};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceDoc, InvoiceInput, Line, Payment, Stored};
use crate::ledger::{PostLine, Posting, acct};
use crate::registry::Rotated;
use crate::sales::grouped;
use crate::validate::{Errors, Input};
use crate::{AppState, items, pdf, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "pos_settings.data",
        aad: "pos_settings",
        select: "SELECT company_id AS id, data FROM pos_settings WHERE company_id = $1",
        update: "UPDATE pos_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "pos_sessions.data",
        aad: "pos_sessions",
        select: "SELECT id, data FROM pos_sessions WHERE company_id = $1",
        update: "UPDATE pos_sessions SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "pos_sales.data",
        aad: "pos_sales",
        select: "SELECT invoice_id AS id, data FROM pos_sales WHERE company_id = $1",
        update: "UPDATE pos_sales SET data = $2 WHERE invoice_id = $1",
    },
];

const MAX: i64 = 1_000_000_000;
const TENDERS: [&str; 2] = ["cash", "card"];

/// UNTDID 4461 payment means on the document: 10 cash (posts to 1000 Cash), 48 bank card (1010 Bank).
fn means(method: &str) -> &'static str {
    if method == "cash" { "10" } else { "48" }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PosSettings {
    /// Prefix of the POS receipt series, numbered by its own counter (Executive Regulation Art. 59(1)(d)
    /// asks for a sequential number identifying the invoice in its sequence; a shop may keep several).
    pub prefix: String,
    /// Largest discount (percent of a line) a cashier may give; accountants and above give up to 100%.
    pub cashier_max_discount: Decimal,
    /// Cashiers may refund; otherwise refunds need an accountant or above.
    pub cashier_refunds: bool,
    /// The consumer sales go to unless the cashier picks a customer (made on first use).
    pub walk_in_customer_id: Option<Uuid>,
}

impl Default for PosSettings {
    fn default() -> Self {
        Self {
            prefix: "POS-".into(),
            cashier_max_discount: Decimal::ZERO,
            cashier_refunds: false,
            walk_in_customer_id: None,
        }
    }
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PosSettings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM pos_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map_or(Ok(PosSettings::default()), |d| open_doc(&ctx.dek, "pos_settings", ctx.id, &d))
}

async fn store_settings(st: &AppState, ctx: &CompanyCtx, s: &PosSettings) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO pos_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "pos_settings", ctx.id, s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn max_discount(ctx: &CompanyCtx, s: &PosSettings) -> Decimal {
    if ctx.role >= Role::Accountant { Decimal::ONE_HUNDRED } else { s.cashier_max_discount }
}

fn can_refund(ctx: &CompanyCtx, s: &PosSettings) -> bool {
    ctx.role >= Role::Accountant || (ctx.role >= Role::Cashier && s.cashier_refunds)
}

/// The invoice engine asks for an accountant. The POS builds every document itself, from catalogue prices
/// and within its own role rules (cashier discounts and refunds), so a cashier's sale runs the engine at
/// that level; audit entries still name the member.
fn engine(ctx: &CompanyCtx) -> CompanyCtx {
    CompanyCtx { role: ctx.role.max(Role::Accountant), ..ctx.clone() }
}

/// The default buyer: an individual without TRN, TIN or Peppol endpoint, so issuing makes a simplified tax
/// invoice (`pint_ae::consumer`). Its address is the shop's, where a counter sale is supplied.
// shortcut: two first sessions opened at the same moment may each make one; harmless (one is used).
async fn walk_in(st: &AppState, ctx: &CompanyCtx, settings: &mut PosSettings) -> AppResult<Uuid> {
    if let Some(id) = settings.walk_in_customer_id {
        if customers::load(&st.db, ctx, id).await.is_ok() {
            return Ok(id);
        }
    }
    let data = CustomerData {
        kind: "individual".into(),
        name: "Walk-in customer / عميل نقدي".into(),
        address: ctx.profile(&st.db).await?.address,
        ..Default::default()
    };
    let id = customers::insert(st, &engine(ctx), data).await?.id;
    settings.walk_in_customer_id = Some(id);
    store_settings(st, ctx, settings).await?;
    Ok(id)
}

// ---------------------------------------------------------------------------
// Tenders and session figures (pure)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Tender {
    /// cash | card
    pub method: String,
    pub amount: Decimal,
}

/// Splits what the customer handed over into payments: card amounts as given (never more than is due: a
/// card gives no change), then cash up to what is left; the rest of the cash is change.
pub fn settle(total: Decimal, given: &[Tender]) -> AppResult<(Vec<Tender>, Decimal)> {
    let mut e = Errors::default();
    if given.len() > 10 {
        e.add("payments", "too_long");
    }
    for (i, t) in given.iter().enumerate() {
        if !TENDERS.contains(&t.method.as_str()) {
            e.add(format!("payments.{i}.method"), "invalid");
        }
        if t.amount <= Decimal::ZERO {
            e.add(format!("payments.{i}.amount"), "out_of_range");
        } else {
            e.decimal(&format!("payments.{i}.amount"), t.amount, Decimal::ZERO, Decimal::from(MAX), 2);
        }
    }
    e.finish()?;
    let sum = |m: &str| given.iter().filter(|t| t.method == m).map(|t| t.amount).sum::<Decimal>();
    let (card, cash) = (sum("card"), sum("cash"));
    if card > total {
        return Err(AppError::field("payments", "out_of_range"));
    }
    if card + cash < total {
        return Err(AppError::field("payments", "insufficient"));
    }
    let applied = total - card;
    let mut out: Vec<Tender> =
        given.iter().filter(|t| t.method == "card").map(|t| Tender { amount: round2(t.amount), ..t.clone() }).collect();
    if applied > Decimal::ZERO {
        out.push(Tender { method: "cash".into(), amount: round2(applied) });
    }
    Ok((out, round2(cash - applied)))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CashMove {
    /// in | out
    pub kind: String,
    pub amount: Decimal,
    pub reason: String,
    pub at: String,
}

/// A session's sealed figures (`pos_sessions.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SessionData {
    pub register: Option<String>,
    pub float: Decimal,
    pub moves: Vec<CashMove>,
    pub counted: Option<Decimal>,
    pub note: Option<String>,
    pub closed_by: Option<Uuid>,
    /// Frozen when the session closes, so its Z report never changes afterwards.
    pub report: Option<Report>,
}

/// A sale's or refund's till record (`pos_sales.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SaleData {
    /// What reached the document: card as given, cash net of change; on a refund, what was paid back.
    pub tenders: Vec<Tender>,
    pub change: Decimal,
    /// A refund: each returned line of the sale (its index) and quantity.
    pub returned: Vec<(usize, Decimal)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TenderTotal {
    pub method: String,
    pub sales: Decimal,
    pub refunds: Decimal,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct VatTotal {
    pub category: String,
    pub rate: Option<Decimal>,
    /// Net of refunds, in AED.
    pub taxable: Decimal,
    pub tax: Decimal,
}

/// X report (open session) or Z report (closed): totals by tender and VAT rate, and the cash drawer.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Report {
    pub sales: u32,
    pub refunds: u32,
    /// Including VAT.
    pub gross_sales: Decimal,
    pub refunded: Decimal,
    pub net_sales: Decimal,
    /// Line discounts given on sales, less those taken back by refunds.
    pub discounts: Decimal,
    pub tenders: Vec<TenderTotal>,
    pub vat: Vec<VatTotal>,
    pub float: Decimal,
    pub cash_in: Decimal,
    pub cash_out: Decimal,
    pub expected_cash: Decimal,
    pub counted: Option<Decimal>,
    /// Counted minus expected: positive over, negative short.
    pub difference: Option<Decimal>,
}

/// An issued document of a session with its till record.
pub struct SessionDoc {
    pub id: Uuid,
    pub kind: String,
    pub number: Option<String>,
    pub doc: InvoiceDoc,
    pub sale: SaleData,
}

pub fn report(data: &SessionData, docs: &[SessionDoc]) -> Report {
    let z = round2(Decimal::ZERO);
    let mut r = Report { float: round2(data.float), ..Default::default() };
    let (mut cash_in, mut cash_out) = (z, z);
    for m in &data.moves {
        if m.kind == "in" { cash_in += m.amount } else { cash_out += m.amount }
    }
    let (mut gross, mut refunded, mut discounts) = (z, z, z);
    let mut tenders: Vec<TenderTotal> =
        TENDERS.iter().map(|m| TenderTotal { method: m.to_string(), sales: z, refunds: z }).collect();
    let mut vat: Vec<VatTotal> = Vec::new();
    for d in docs {
        let t = d.doc.totals();
        let refund = d.kind == "credit_note";
        let sign = if refund { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        if refund {
            r.refunds += 1;
            refunded += t.tax_inclusive_aed;
        } else {
            r.sales += 1;
            gross += t.tax_inclusive_aed;
        }
        discounts += sign * t.lines.iter().map(|l| l.discount).sum::<Decimal>();
        for b in &t.breakdown {
            let fx = d.doc.fx();
            let row = match vat.iter_mut().position(|v| v.category == b.category) {
                Some(i) => &mut vat[i],
                None => {
                    vat.push(VatTotal { category: b.category.clone(), rate: b.rate, taxable: z, tax: z });
                    vat.last_mut().expect("just pushed")
                }
            };
            row.taxable += sign * round2(b.taxable * fx);
            row.tax += sign * round2(b.tax * fx);
        }
        for p in &d.sale.tenders {
            if let Some(row) = tenders.iter_mut().find(|x| x.method == p.method) {
                if refund { row.refunds += p.amount } else { row.sales += p.amount }
            }
        }
    }
    vat.sort_by_key(|v| calc::CATEGORIES.iter().position(|c| *c == v.category));
    // Sums with zero lose the scale (0 × 0.00 is 0): show every figure with two decimals.
    for v in &mut vat {
        (v.taxable, v.tax) = (round2(v.taxable), round2(v.tax));
    }
    for t in &mut tenders {
        (t.sales, t.refunds) = (round2(t.sales), round2(t.refunds));
    }
    let (gross, refunded, discounts) = (round2(gross), round2(refunded), round2(discounts));
    let cash = &tenders[0];
    r.expected_cash = r.float + cash_in - cash_out + cash.sales - cash.refunds;
    r.counted = data.counted;
    r.difference = data.counted.map(|c| c - r.expected_cash);
    Report {
        gross_sales: gross,
        refunded,
        net_sales: gross - refunded,
        discounts,
        tenders,
        vat,
        cash_in,
        cash_out,
        ..r
    }
}

// ---------------------------------------------------------------------------
// Sessions (storage)
// ---------------------------------------------------------------------------

struct Session {
    id: Uuid,
    number: i64,
    user_id: Option<Uuid>,
    cashier: String,
    status: String,
    data: SessionData,
    opened_at: OffsetDateTime,
    closed_at: Option<OffsetDateTime>,
}

/// A session query with the cashier's name: `session_sql!("WHERE …")`.
macro_rules! session_sql {
    ($tail:literal) => {
        concat!(
            "SELECT s.id, s.number, s.user_id, coalesce(u.name, '') AS cashier, s.status, s.data, s.opened_at, \
             s.closed_at FROM pos_sessions s LEFT JOIN users u ON u.id = s.user_id ",
            $tail
        )
    };
}

fn decode_session(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Session> {
    let id: Uuid = r.get("id");
    Ok(Session {
        id,
        number: r.get("number"),
        user_id: r.get("user_id"),
        cashier: r.get("cashier"),
        status: r.get("status"),
        data: open_doc(&ctx.dek, "pos_sessions", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        opened_at: r.get("opened_at"),
        closed_at: r.get("closed_at"),
    })
}

/// This member's open session.
async fn own_session(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Session>> {
    let row = sqlx::query(session_sql!("WHERE s.company_id = $1 AND s.user_id = $2 AND s.status = 'open'"))
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .fetch_optional(&st.db)
        .await?;
    row.map(|r| decode_session(ctx, &r)).transpose()
}

fn no_session() -> AppError {
    AppError::conflict("no_open_session", "Open a register session first")
}

/// The session row locked for a change; only its cashier or an accountant and above may change it, and only
/// while it is open.
async fn lock_session(db: &mut PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Session> {
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2 FOR UPDATE OF s"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = decode_session(ctx, &row)?;
    if s.user_id != Some(ctx.auth.user_id) {
        ctx.require(Role::Accountant)?;
    }
    if s.status != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    Ok(s)
}

async fn save_session(db: &mut PgConnection, ctx: &CompanyCtx, s: &Session, close: bool) -> AppResult<()> {
    sqlx::query(
        "UPDATE pos_sessions SET data = $3, status = CASE WHEN $4 THEN 'closed' ELSE status END, \
         closed_at = CASE WHEN $4 THEN now() ELSE closed_at END WHERE id = $1 AND company_id = $2",
    )
    .bind(s.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "pos_sessions", s.id, &s.data))
    .bind(close)
    .execute(db)
    .await?;
    Ok(())
}

/// The issued documents of a session, read on `db` (closing reads them after locking the session).
async fn session_docs(db: &mut PgConnection, ctx: &CompanyCtx, session: Uuid) -> AppResult<Vec<SessionDoc>> {
    let rows = sqlx::query(
        "SELECT i.id, i.kind, i.number, i.data, p.data AS sale FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.session_id = $1 AND p.company_id = $2 AND i.status = 'issued' ORDER BY p.created_at",
    )
    .bind(session)
    .bind(ctx.id)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(SessionDoc {
                id,
                kind: r.get("kind"),
                number: r.get("number"),
                doc: open_doc(&ctx.dek, "invoices", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                sale: open_doc(&ctx.dek, "pos_sales", id, r.get::<Vec<u8>, _>("sale").as_slice())?,
            })
        })
        .collect()
}

fn session_json(s: &Session, report: &Report) -> Value {
    json!({
        "id": s.id, "number": s.number, "status": s.status, "user_id": s.user_id, "cashier": s.cashier,
        "register": s.data.register, "float": round2(s.data.float), "moves": s.data.moves, "note": s.data.note,
        "opened_at": rfc3339(s.opened_at), "closed_at": s.closed_at.map(rfc3339), "report": report,
    })
}

async fn detail(st: &AppState, ctx: &CompanyCtx, s: &Session) -> AppResult<Value> {
    let docs = session_docs(&mut *st.db.acquire().await?, ctx, s.id).await?;
    let mut out = session_json(s, &s.data.report.clone().unwrap_or_else(|| report(&s.data, &docs)));
    out["documents"] = docs
        .iter()
        .rev()
        .map(|d| {
            json!({ "id": d.id, "kind": d.kind, "number": d.number, "total": d.doc.totals().tax_inclusive,
                    "issued_at": d.doc.issued_at, "tenders": d.sale.tenders })
        })
        .collect();
    Ok(out)
}

// ---------------------------------------------------------------------------
// Handlers: settings and sessions
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/pos", get(state))
        .route("/api/companies/{cid}/pos/settings", put(put_settings))
        .route("/api/companies/{cid}/pos/sessions", get(list_sessions).post(open))
        .route("/api/companies/{cid}/pos/sessions/{id}", get(read_session))
        .route("/api/companies/{cid}/pos/sessions/{id}/cash", post(cash))
        .route("/api/companies/{cid}/pos/sessions/{id}/close", post(close))
        .route("/api/companies/{cid}/pos/sessions/{id}/report", get(report_pdf))
        .route("/api/companies/{cid}/pos/sales", post(sell))
        .route("/api/companies/{cid}/pos/sales/{id}", get(read_sale))
        .route("/api/companies/{cid}/pos/sales/{id}/refund", post(refund))
}

fn settings_json(ctx: &CompanyCtx, s: &PosSettings) -> Value {
    json!({
        "settings": { "prefix": s.prefix, "cashier_max_discount": s.cashier_max_discount,
                      "cashier_refunds": s.cashier_refunds, "walk_in_customer_id": s.walk_in_customer_id },
        "max_discount": max_discount(ctx, s), "can_refund": can_refund(ctx, s),
    })
}

/// Settings, what this member may do, and this member's open session (with its running X figures).
async fn state(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let settings = load_settings(&st, &ctx).await?;
    let mut out = settings_json(&ctx, &settings);
    out["session"] = match own_session(&st, &ctx).await? {
        Some(s) => detail(&st, &ctx, &s).await?,
        None => Value::Null,
    };
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    prefix: String,
    cashier_max_discount: Decimal,
    cashier_refunds: bool,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let profile = ctx.profile(&st.db).await?;
    let mut e = Errors::default();
    if req.prefix.is_empty()
        || req.prefix.len() > 10
        || !req.prefix.chars().all(|c| c.is_ascii_alphanumeric() || "-/_".contains(c))
    {
        e.add("prefix", "invalid");
    } else if [&profile.invoice_prefix, &profile.credit_note_prefix].contains(&&req.prefix) {
        e.add("prefix", "taken"); // a series of its own, so numbers never collide
    }
    e.decimal("cashier_max_discount", req.cashier_max_discount, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    e.finish()?;
    let mut s = load_settings(&st, &ctx).await?;
    s.prefix = req.prefix;
    s.cashier_max_discount = req.cashier_max_discount;
    s.cashier_refunds = req.cashier_refunds;
    store_settings(&st, &ctx, &s).await?;
    ctx.audit(&st.db, "pos.settings_updated", json!({ "cashier_refunds": s.cashier_refunds })).await;
    Ok(Json(settings_json(&ctx, &s)))
}

async fn list_sessions(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let rows = sqlx::query(session_sql!("WHERE s.company_id = $1 ORDER BY s.number DESC LIMIT 200"))
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let s = decode_session(&ctx, r)?;
        let report = s.data.report.as_ref();
        out.push(json!({
            "id": s.id, "number": s.number, "status": s.status, "cashier": s.cashier, "register": s.data.register,
            "opened_at": rfc3339(s.opened_at), "closed_at": s.closed_at.map(rfc3339),
            "net_sales": report.map(|r| r.net_sales), "difference": report.and_then(|r| r.difference),
        }));
    }
    Ok(Json(out))
}

async fn read_session(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(Json(detail(&st, &ctx, &decode_session(&ctx, &row)?).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OpenIn {
    float: Decimal,
    register: Option<String>,
}

async fn open(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<OpenIn>) -> AppResult<Response> {
    ctx.require(Role::Cashier)?;
    let mut e = Errors::default();
    e.decimal("float", req.float, Decimal::ZERO, Decimal::from(MAX), 2);
    e.opt_text("register", &req.register, 60);
    e.finish()?;
    // Made now, so the first sale finds it.
    walk_in(&st, &ctx, &mut load_settings(&st, &ctx).await?).await?;
    let id = Uuid::now_v7();
    let data = SessionData { register: req.register, float: round2(req.float), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    let number: i64 = sqlx::query_scalar(
        "UPDATE companies SET pos_session_seq = pos_session_seq + 1 WHERE id = $1 RETURNING pos_session_seq",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO pos_sessions (id, company_id, user_id, number, status, data) VALUES ($1, $2, $3, $4, 'open', $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(number)
    .bind(seal_doc(&ctx.dek, "pos_sessions", id, &data))
    .execute(&mut *tx)
    .await;
    match inserted {
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            return Err(AppError::conflict("session_open", "You already have an open register session"));
        }
        other => other?,
    };
    tx.commit().await?;
    ctx.audit(&st.db, "pos.session_opened", json!({ "session_id": id, "number": number })).await;
    let s = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    Ok((StatusCode::CREATED, Json(detail(&st, &ctx, &s).await?)).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CashIn {
    kind: String,
    amount: Decimal,
    reason: String,
}

/// Cash put into or taken out of the drawer (change from the safe, a bank deposit). It moves cash between
/// places the books already count as 1000 Cash, so it posts nothing; it changes the cash expected at closing.
async fn cash(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CashIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Cashier)?;
    let mut e = Errors::default();
    if !["in", "out"].contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    if req.amount <= Decimal::ZERO {
        e.add("amount", "out_of_range");
    } else {
        e.decimal("amount", req.amount, Decimal::ZERO, Decimal::from(MAX), 2);
    }
    e.text("reason", &req.reason, 1, 200);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    let at = rfc3339(OffsetDateTime::now_utc());
    s.data.moves.push(CashMove { kind: req.kind.clone(), amount: round2(req.amount), reason: req.reason, at });
    save_session(&mut tx, &ctx, &s, false).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "pos.cash_moved", json!({ "session_id": id, "kind": req.kind })).await;
    Ok(Json(detail(&st, &ctx, &s).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CloseIn {
    counted: Decimal,
    note: Option<String>,
}

/// Closes the drawer with the counted cash. The figures are frozen in the session (its Z report); the
/// difference from the expected cash posts to 7350 Cash over and short (`postings`).
async fn close(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CloseIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Cashier)?;
    let mut e = Errors::default();
    e.decimal("counted", req.counted, Decimal::ZERO, Decimal::from(MAX), 2);
    e.opt_text("note", &req.note, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    // A sale still being issued is dropped (it fails) rather than landing after the count: once the session
    // is locked no new one can start, and the documents read below include every one issued meanwhile.
    sqlx::query(
        "DELETE FROM invoices WHERE company_id = $1 AND status = 'draft' \
         AND id IN (SELECT invoice_id FROM pos_sales WHERE session_id = $2)",
    )
    .bind(ctx.id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let docs = session_docs(&mut tx, &ctx, id).await?;
    s.data.counted = Some(round2(req.counted));
    s.data.note = req.note;
    s.data.closed_by = Some(ctx.auth.user_id);
    s.data.report = Some(report(&s.data, &docs));
    save_session(&mut tx, &ctx, &s, true).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "pos.session_closed", json!({ "session_id": id, "number": s.number })).await;
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    Ok(Json(detail(&st, &ctx, &decode_session(&ctx, &row)?).await?))
}

/// The X (open) or Z (closed) report as an A4 PDF, English and Arabic.
async fn report_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let found = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = decode_session(&ctx, &found)?;
    let r = match &s.data.report {
        Some(r) => r.clone(),
        None => report(&s.data, &session_docs(&mut *st.db.acquire().await?, &ctx, id).await?),
    };
    let profile = ctx.profile(&st.db).await?;
    let (closed, number) = (s.status == "closed", format!("Z-{:05}", s.number));
    let title =
        format!("{} {number}", if closed { pdf::bi("Z report", "تقرير Z") } else { pdf::bi("X report", "تقرير X") });
    let gulf = |t: OffsetDateTime| {
        let t = t.to_offset(time::macros::offset!(+4));
        format!("{} {:02}:{:02}", t.date(), t.hour(), t.minute())
    };
    let mut notes = vec![
        format!("{} · TRN {}", profile.display_name(), profile.trn.as_deref().unwrap_or("-")),
        format!(
            "{}: {} · {}: {}",
            pdf::bi("Cashier", "أمين الصندوق"),
            s.cashier,
            pdf::bi("Register", "الصندوق"),
            s.data.register.as_deref().unwrap_or("-")
        ),
        format!("{}: {} → {}", pdf::bi("Opened", "فُتح"), gulf(s.opened_at), s.closed_at.map(gulf).unwrap_or_default()),
    ];
    if !closed {
        notes.push(pdf::bi("Interim figures: the session is still open.", "أرقام مؤقتة: الجلسة ما زالت مفتوحة."));
    }
    let row = |label: String, count: String, amount: Decimal| vec![label, count, grouped(amount)];
    let heading = |label: String| vec![label, String::new(), String::new()];
    let mut rows = vec![
        heading(pdf::bi("Sales", "المبيعات")),
        row(pdf::bi("Sales incl. VAT", "المبيعات شاملة الضريبة"), r.sales.to_string(), r.gross_sales),
        row(pdf::bi("Refunds incl. VAT", "المرتجعات شاملة الضريبة"), r.refunds.to_string(), -r.refunded),
        row(pdf::bi("Net sales", "صافي المبيعات"), String::new(), r.net_sales),
        row(pdf::bi("Discounts given", "الخصومات الممنوحة"), String::new(), r.discounts),
        heading(pdf::bi("By tender", "حسب طريقة الدفع")),
    ];
    for t in &r.tenders {
        let (en, ar) = if t.method == "cash" { ("Cash", "نقدًا") } else { ("Card", "بطاقة") };
        rows.push(row(pdf::bi(&format!("{en} sales"), &format!("مبيعات {ar}")), String::new(), t.sales));
        rows.push(row(pdf::bi(&format!("{en} refunds"), &format!("مرتجعات {ar}")), String::new(), -t.refunds));
    }
    rows.push(heading(pdf::bi("By VAT rate (net of refunds)", "حسب نسبة الضريبة (بعد المرتجعات)")));
    for v in &r.vat {
        let rate = v.rate.map(|x| format!("{x}%")).unwrap_or_else(|| v.category.clone());
        rows.push(row(format!("{} {rate}", pdf::bi("Taxable amount", "المبلغ الخاضع")), String::new(), v.taxable));
        rows.push(row(format!("{} {rate}", pdf::bi("VAT", "ضريبة القيمة المضافة")), String::new(), v.tax));
    }
    rows.push(heading(pdf::bi("Cash drawer", "درج النقد")));
    rows.push(row(pdf::bi("Opening float", "الرصيد الافتتاحي"), String::new(), r.float));
    rows.push(row(pdf::bi("Cash in", "إيداع نقدي"), String::new(), r.cash_in));
    rows.push(row(pdf::bi("Cash out", "سحب نقدي"), String::new(), -r.cash_out));
    rows.push(row(pdf::bi("Expected cash", "النقد المتوقع"), String::new(), r.expected_cash));
    if let (Some(c), Some(d)) = (r.counted, r.difference) {
        rows.push(row(pdf::bi("Counted cash", "النقد المعدود"), String::new(), c));
        rows.push(row(pdf::bi("Over (+) / short (−)", "زيادة (+) / عجز (−)"), String::new(), d));
    }
    let head = [String::new(), pdf::bi("Count", "العدد"), pdf::bi("AED", "درهم")];
    let bytes = pdf::table(&title, &notes, &head, &rows).map_err(AppError::internal)?;
    let filename = format!("attachment; filename=\"{}-{:05}.pdf\"", if closed { "Z" } else { "X" }, s.number);
    Ok(([(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, filename)], bytes)
        .into_response())
}

// ---------------------------------------------------------------------------
// Handlers: sales and refunds
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SaleLineIn {
    pub item_id: Option<Uuid>,
    pub quantity: Decimal,
    /// Line and order discount together (the app compounds them); within the member's limit.
    pub discount_percent: Option<Decimal>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SaleIn {
    /// Default: the walk-in customer (a simplified tax invoice). A business buyer gets a full tax invoice.
    pub customer_id: Option<Uuid>,
    pub lines: Vec<SaleLineIn>,
    /// What the customer hands over: cash beyond what is due is change.
    pub payments: Vec<Tender>,
    pub notes: Option<String>,
}

/// Stores a sale or refund as a draft linked to the session, in a transaction that finds the session still
/// open (closing locks it and drops drafts left behind, so a document lands in exactly one session).
async fn insert_pending(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    doc: &InvoiceDoc,
    session: Uuid,
    refund_of: Option<Uuid>,
    sale: &SaleData,
) -> AppResult<()> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR SHARE")
            .bind(session)
            .bind(ctx.id)
            .fetch_optional(&mut *db)
            .await?;
    if status.as_deref() != Some("open") {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    sqlx::query("INSERT INTO invoices (id, company_id, kind, status, data) VALUES ($1, $2, $3, 'draft', $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(&doc.input.kind)
        .bind(seal_doc(&ctx.dek, "invoices", id, doc))
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO pos_sales (invoice_id, company_id, session_id, refund_of, data) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(session)
    .bind(refund_of)
    .bind(seal_doc(&ctx.dek, "pos_sales", id, sale))
    .execute(&mut *db)
    .await?;
    Ok(())
}

/// Issues a pending document through the invoice engine. One that cannot be issued was never a sale: it is
/// dropped, so it neither lingers as a draft nor counts in the session.
async fn issue(st: &AppState, ctx: &CompanyCtx, id: Uuid, prefix: Option<&str>) -> AppResult<Stored> {
    match invoices::issue_in_series(st, &engine(ctx), id, prefix).await {
        Ok(s) => {
            for p in &s.doc.payments {
                invoices::emit_payment(st, ctx, &s, p.id).await;
            }
            Ok(s)
        }
        Err(e) => {
            sqlx::query("DELETE FROM invoices WHERE id = $1 AND company_id = $2 AND status = 'draft'")
                .bind(id)
                .bind(ctx.id)
                .execute(&st.db)
                .await?;
            Err(e)
        }
    }
}

fn payments(tenders: &[Tender], date: &str) -> Vec<Payment> {
    tenders
        .iter()
        .map(|t| Payment {
            id: Uuid::now_v7(),
            date: date.into(),
            amount: t.amount,
            method: means(&t.method).into(),
            ..Default::default()
        })
        .collect()
}

/// Rings up a sale: catalogue prices, the member's discount limit, tenders; issues the receipt.
async fn sell(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SaleIn>) -> AppResult<Response> {
    ctx.require(Role::Cashier)?;
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let mut settings = load_settings(&st, &ctx).await?;
    let customer_id = match req.customer_id {
        Some(id) => id,
        None => walk_in(&st, &ctx, &mut settings).await?,
    };
    let mut e = Errors::default();
    if req.lines.is_empty() || req.lines.len() > 200 {
        e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
    }
    let catalogue: HashMap<Uuid, items::Item> =
        items::load_items(&st, &ctx).await?.into_iter().map(|i| (i.id, i)).collect();
    let limit = max_discount(&ctx, &settings);
    let mut lines = Vec::with_capacity(req.lines.len());
    for (i, l) in req.lines.iter().enumerate() {
        // Sold in AED at the catalogue price: the till never takes a price from the request.
        let Some(item) =
            l.item_id.and_then(|id| catalogue.get(&id)).filter(|it| !it.data.archived && it.data.currency == "AED")
        else {
            e.add(format!("lines.{i}.item_id"), "invalid");
            continue;
        };
        let discount = l.discount_percent.filter(|d| !d.is_zero());
        if discount.is_some_and(|d| d > limit) {
            e.add(format!("lines.{i}.discount_percent"), "discount_limit");
        }
        let d = &item.data;
        lines.push(Line {
            description: d.description.clone().unwrap_or_else(|| d.name.clone()),
            name: Some(d.name.clone()),
            item_type: d.item_type.clone(),
            hs_code: d.hs_code.clone(),
            quantity: l.quantity,
            unit_code: d.unit_code.clone(),
            unit_price: d.price,
            discount_percent: discount,
            tax_category: d.tax_category.clone(),
            item_id: Some(item.id),
            ..Default::default()
        });
    }
    e.finish()?;
    let today = invoices::today().to_string();
    let mut input = InvoiceInput {
        customer_id: Some(customer_id),
        issue_date: today.clone(),
        // Paid at the counter: due on the day of supply.
        due_date: Some(today.clone()),
        lines,
        notes: req.notes,
        ..Default::default()
    };
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    let total = calc::compute(&input.lines, &[], Decimal::ONE).tax_inclusive;
    let (tenders, change) = settle(total, &req.payments)?;
    if tenders.iter().all(|t| t.method == "card") && !tenders.is_empty() {
        input.payment_means = "48".into();
    } else {
        input.payment_means = "10".into();
    }
    let doc = InvoiceDoc {
        payments: payments(&tenders, &today),
        input,
        created_by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    insert_pending(&mut tx, &ctx, id, &doc, session.id, None, &SaleData { tenders, change, returned: Vec::new() })
        .await?;
    tx.commit().await?;
    issue(&st, &ctx, id, Some(&settings.prefix)).await?;
    ctx.audit(&st.db, "pos.sale", json!({ "invoice_id": id, "session_id": session.id })).await;
    Ok((StatusCode::CREATED, Json(receipt(&st, &ctx, id).await?)).into_response())
}

/// Quantities already returned per line of `sale`, by refunds issued or still being issued.
async fn returned(db: &mut PgConnection, ctx: &CompanyCtx, sale: Uuid) -> AppResult<HashMap<usize, Decimal>> {
    let rows = sqlx::query("SELECT invoice_id, data FROM pos_sales WHERE refund_of = $1 AND company_id = $2")
        .bind(sale)
        .bind(ctx.id)
        .fetch_all(db)
        .await?;
    let mut out: HashMap<usize, Decimal> = HashMap::new();
    for r in rows {
        let data: SaleData =
            open_doc(&ctx.dek, "pos_sales", r.get("invoice_id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        for (line, qty) in data.returned {
            *out.entry(line).or_default() += qty;
        }
    }
    Ok(out)
}

/// The receipt: the issued document (with the seller as issued), its tenders and change, and for a sale the
/// refunds made against it.
async fn receipt(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let row =
        sqlx::query("SELECT session_id, refund_of, data FROM pos_sales WHERE invoice_id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    let sale: SaleData = open_doc(&ctx.dek, "pos_sales", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    let s = invoices::load(st, ctx, id).await?;
    if !s.issued() {
        return Err(AppError::not_found());
    }
    let mut doc = s.to_json(None);
    doc["seller"] = json!(s.doc.seller);
    let back = returned(&mut *st.db.acquire().await?, ctx, id).await?;
    let refunds: Vec<Value> = sqlx::query(
        "SELECT i.id, i.number FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.refund_of = $1 AND p.company_id = $2 AND i.status = 'issued' ORDER BY p.created_at",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .iter()
    .map(|r| json!({ "id": r.get::<Uuid, _>("id"), "number": r.get::<Option<String>, _>("number") }))
    .collect();
    Ok(json!({
        "document": doc, "session_id": row.get::<Uuid, _>("session_id"), "refund_of": row.get::<Option<Uuid>, _>("refund_of"),
        "tenders": sale.tenders, "change": sale.change,
        "returned": (0..s.doc.input.lines.len()).map(|i| back.get(&i).copied().unwrap_or_default()).collect::<Vec<_>>(),
        "refunds": refunds,
    }))
}

async fn read_sale(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(receipt(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RefundLine {
    /// Index of the line on the sale.
    pub line: usize,
    pub quantity: Decimal,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RefundIn {
    pub lines: Vec<RefundLine>,
    /// How the money goes back: cash (from this drawer) or card.
    pub method: String,
    pub reason: Option<String>,
}

/// Returns goods of a POS sale: a credit note for the returned quantities at the sale's prices and
/// discounts (reason DL8.61.1.D, goods returned: VAT law Art. 61(1)(d)), with the refund paid.
async fn refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RefundIn>,
) -> AppResult<Response> {
    ctx.require(Role::Cashier)?;
    if !can_refund(&ctx, &load_settings(&st, &ctx).await?) {
        return Err(AppError::forbidden());
    }
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let orig = invoices::load(&st, &ctx, id).await?;
    if !orig.issued() || orig.kind != "invoice" {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    let mut e = Errors::default();
    if req.lines.is_empty() || req.lines.len() > 200 {
        e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
    }
    if !TENDERS.contains(&req.method.as_str()) {
        e.add("method", "invalid");
    }
    e.opt_text("reason", &req.reason, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // Locks the sale, so two refunds of it never both pass the quantity check below.
    let linked: Option<Uuid> = sqlx::query_scalar(
        "SELECT session_id FROM pos_sales WHERE invoice_id = $1 AND company_id = $2 AND refund_of IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    if linked.is_none() {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    let back = returned(&mut tx, &ctx, id).await?;
    let mut e = Errors::default();
    let mut lines = Vec::new();
    let mut taken: Vec<(usize, Decimal)> = Vec::new();
    for (i, r) in req.lines.iter().enumerate() {
        let Some(sold) = orig.doc.input.lines.get(r.line) else {
            e.add(format!("lines.{i}.line"), "invalid");
            continue;
        };
        let left = sold.quantity
            - back.get(&r.line).copied().unwrap_or_default()
            - taken.iter().filter(|(l, _)| *l == r.line).map(|(_, q)| *q).sum::<Decimal>();
        if r.quantity <= Decimal::ZERO || r.quantity > left {
            e.add(format!("lines.{i}.quantity"), "out_of_range");
            continue;
        }
        taken.push((r.line, r.quantity));
        lines.push(Line { quantity: r.quantity, ..sold.clone() });
    }
    e.finish()?;
    let mut input = invoices::credit_note_input(&orig, Some(lines), Some("DL8.61.1.D".into()), req.reason);
    input.payment_means = means(&req.method).into();
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    let total = calc::compute(&input.lines, &[], Decimal::ONE).tax_inclusive;
    let tenders: Vec<Tender> =
        (!total.is_zero()).then(|| Tender { method: req.method.clone(), amount: total }).into_iter().collect();
    let doc = InvoiceDoc {
        payments: payments(&tenders, &input.issue_date),
        input,
        created_by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    let cn = Uuid::now_v7();
    let sale = SaleData { tenders, change: Decimal::ZERO, returned: taken };
    insert_pending(&mut tx, &ctx, cn, &doc, session.id, Some(id), &sale).await?;
    tx.commit().await?;
    issue(&st, &ctx, cn, None).await?;
    ctx.audit(&st.db, "pos.refund", json!({ "credit_note_id": cn, "invoice_id": id, "session_id": session.id })).await;
    Ok((StatusCode::CREATED, Json(receipt(&st, &ctx, cn).await?)).into_response())
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Cash over and short of closed sessions (see `registry::module_postings`): the counted cash replaces the
/// expected cash in 1000 Cash, on the closing day (Gulf time).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let rows =
        sqlx::query("SELECT id, number, data, closed_at FROM pos_sessions WHERE company_id = $1 AND status = 'closed'")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    let mut out = Vec::new();
    for r in rows {
        let id: Uuid = r.get("id");
        let data: SessionData = open_doc(&ctx.dek, "pos_sessions", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let (Some(diff), Some(closed)) =
            (data.report.and_then(|x| x.difference), r.get::<Option<OffsetDateTime>, _>("closed_at"))
        else {
            continue;
        };
        out.extend(over_short(id, r.get("number"), closed.to_offset(time::macros::offset!(+4)).date(), diff));
    }
    Ok(out)
}

fn over_short(id: Uuid, number: i64, date: time::Date, diff: Decimal) -> Option<Posting> {
    let amount = diff.abs();
    let lines = if diff > Decimal::ZERO {
        vec![PostLine::debit(acct::CASH, amount), PostLine::credit(acct::CASH_OVER_SHORT, amount)]
    } else {
        vec![PostLine::debit(acct::CASH_OVER_SHORT, amount), PostLine::credit(acct::CASH, amount)]
    };
    let memo = if diff > Decimal::ZERO { "Cash over at closing" } else { "Cash short at closing" };
    (!diff.is_zero()).then(|| Posting {
        date,
        source: "pos_session",
        source_id: Some(id),
        reference: format!("Z-{number:05}"),
        memo: memo.into(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn t(method: &str, amount: &str) -> Tender {
        Tender { method: method.into(), amount: d(amount) }
    }

    #[test]
    fn cash_beyond_the_total_is_change_and_cards_never_give_change() {
        let (paid, change) = settle(d("45.50"), &[t("cash", "50")]).unwrap();
        assert_eq!((paid, change), (vec![t("cash", "45.50")], d("4.50")));
        let (paid, change) = settle(d("100.00"), &[t("cash", "50"), t("card", "60")]).unwrap();
        assert_eq!((paid, change), (vec![t("card", "60"), t("cash", "40.00")], d("10.00")));
        assert_eq!(settle(d("100.00"), &[t("card", "100")]).unwrap().1, d("0.00"));
        assert!(settle(d("100.00"), &[t("card", "100.01")]).is_err(), "a card is never charged more than is due");
        assert!(settle(d("100.00"), &[t("cash", "60"), t("card", "39.99")]).is_err(), "not enough");
        assert!(settle(d("10.00"), &[t("cheque", "10")]).is_err());
        assert!(settle(d("10.00"), &[t("cash", "10.001")]).is_err());
        assert_eq!(settle(d("0.00"), &[]).unwrap(), (vec![], d("0.00")), "a free sale needs no tender");
    }

    fn sale(kind: &str, lines: Vec<Line>, tenders: Vec<Tender>) -> SessionDoc {
        let doc =
            InvoiceDoc { input: InvoiceInput { kind: kind.into(), lines, ..Default::default() }, ..Default::default() };
        SessionDoc {
            id: Uuid::nil(),
            kind: kind.into(),
            number: None,
            doc,
            sale: SaleData { tenders, ..Default::default() },
        }
    }
    fn line(qty: &str, price: &str, disc: Option<&str>, cat: &str) -> Line {
        Line {
            quantity: d(qty),
            unit_price: d(price),
            discount_percent: disc.map(d),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    #[test]
    fn report_totals_by_tender_and_vat_rate_net_of_refunds() {
        let docs = vec![
            // 2 × 10 = 20 + 1 VAT; 5 zero-rated: 26.00, cash
            sale("invoice", vec![line("2", "10", None, "S"), line("1", "5", None, "Z")], vec![t("cash", "26.00")]),
            // 100 − 10% = 90 + 4.50 VAT: 94.50, split
            sale("invoice", vec![line("1", "100", Some("10"), "S")], vec![t("card", "50"), t("cash", "44.50")]),
            // one unit returned: 10 + 0.50, cash back
            sale("credit_note", vec![line("1", "10", None, "S")], vec![t("cash", "10.50")]),
        ];
        let data = SessionData {
            float: d("200"),
            moves: vec![
                CashMove { kind: "in".into(), amount: d("50"), ..Default::default() },
                CashMove { kind: "out".into(), amount: d("100"), ..Default::default() },
            ],
            counted: Some(d("209.00")),
            ..Default::default()
        };
        let r = report(&data, &docs);
        assert_eq!((r.sales, r.refunds), (2, 1));
        assert_eq!((r.gross_sales, r.refunded, r.net_sales), (d("120.50"), d("10.50"), d("110.00")));
        assert_eq!(r.discounts, d("10.00"));
        assert_eq!(r.tenders[0], TenderTotal { method: "cash".into(), sales: d("70.50"), refunds: d("10.50") });
        assert_eq!(r.tenders[1], TenderTotal { method: "card".into(), sales: d("50"), refunds: d("0.00") });
        let vat: Vec<_> = r.vat.iter().map(|v| (v.category.as_str(), v.taxable, v.tax)).collect();
        assert_eq!(vat, vec![("S", d("100.00"), d("5.00")), ("Z", d("5.00"), d("0.00"))]);
        // 200 + 50 − 100 + 70.50 − 10.50 = 210.00 expected; 209 counted: 1.00 short
        assert_eq!(r.expected_cash, d("210.00"));
        assert_eq!(r.difference, Some(d("-1.00")));
        let p = over_short(Uuid::nil(), 7, time::macros::date!(2027 - 01 - 05), d("-1.00")).unwrap();
        assert!(p.is_balanced());
        assert_eq!((p.lines[0].account.as_str(), p.lines[1].account.as_str()), (acct::CASH_OVER_SHORT, acct::CASH));
        assert_eq!(p.reference, "Z-00007");
        assert!(over_short(Uuid::nil(), 7, time::macros::date!(2027 - 01 - 05), d("0.00")).is_none());
    }
}
