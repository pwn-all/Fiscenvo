//! Purchase orders and expense approvals.
//!
//! A purchase order is a commitment to a supplier: draft → sent → partially received → received →
//! billed, or cancelled. Receiving goods records stock receipts for tracked catalogue items (owed to
//! the supplier until billed); billing turns the order into an expense and links those receipts to
//! it. Nothing reaches the VAT return or Corporate Tax before the bill.
//!
//! Expense approvals (off by default): when on, expenses entered by accountants, and by admins above
//! a threshold, wait for an admin or the owner. Until approved they stay out of the VAT return, the
//! ledger, Corporate Tax and dashboards (`expenses::load_range` returns approved expenses only).
use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, ExpenseData, PurchaseLine, StoredExpense};
use crate::mail::{self, Outgoing};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, invoices, items, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "purchase_orders.data",
        aad: "purchase_orders",
        select: "SELECT id, data FROM purchase_orders WHERE company_id = $1",
        update: "UPDATE purchase_orders SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expenses.approval_enc",
        aad: "expenses-approval",
        select: "SELECT id, approval_enc AS data FROM expenses WHERE company_id = $1 AND approval_enc IS NOT NULL",
        update: "UPDATE expenses SET approval_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "purchasing_settings.data",
        aad: "purchasing_settings",
        select: "SELECT company_id AS id, data FROM purchasing_settings WHERE company_id = $1",
        update: "UPDATE purchasing_settings SET data = $2 WHERE company_id = $1",
    },
];

/// VAT categories a supplier can charge on an order line (reverse charge is the buyer's business).
const LINE_CATEGORIES: [&str; 4] = ["S", "Z", "E", "O"];
const MAX: i64 = 1_000_000_000;

fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

/// `1234567.8` → `1,234,567.80`, as in customer emails.
pub(crate) fn grouped(d: Decimal) -> String {
    let s = format!("{:.2}", round2(d).abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{out}.{frac}", if d < Decimal::ZERO { "-" } else { "" })
}

// ---------------------------------------------------------------------------
// Purchase orders: model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Supplier {
    pub lead_time_days: Option<u16>,
    pub safety_days: Option<u16>,
    pub name: String,
    pub trn: Option<String>,
    pub email: Option<String>,
    pub country: String,
    pub address: Option<String>,
}

impl Supplier {
    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        self.trn = self.trn.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        self.email = self.email.take().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty());
        self.country =
            if self.country.trim().is_empty() { "AE".into() } else { self.country.trim().to_ascii_uppercase() };
        self.address = self.address.take().map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
    }

    /// Field errors under `prefix` (`supplier.` on orders and items).
    pub fn check(&self, e: &mut Errors, prefix: &str) {
        let f = |k: &str| format!("{prefix}{k}");
        e.text(&f("name"), &self.name, 1, 200);
        e.opt(&f("trn"), &self.trn, v::is_trn, "invalid_trn");
        e.opt(&f("email"), &self.email, v::is_email, "invalid_email");
        if !v::is_country(&self.country) {
            e.add(f("country"), "invalid");
        }
        e.opt_text(&f("address"), &self.address, 500);
    }

    /// Orders and purchases of one supplier: same TRN, else same name.
    pub fn key(&self) -> String {
        self.trn.clone().unwrap_or_else(|| self.name.to_lowercase())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PoLine {
    /// Catalogue item; tracked items get a stock receipt when the goods arrive.
    pub item_id: Option<Uuid>,
    pub description: String,
    pub quantity: Decimal,
    pub unit_code: String,
    pub unit_price: Decimal,
    pub tax_category: String,
    /// Quantity received so far (kept by the server).
    pub received: Decimal,
}

impl Default for PoLine {
    fn default() -> Self {
        Self {
            item_id: None,
            description: String::new(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: Decimal::ZERO,
            tax_category: "S".into(),
            received: Decimal::ZERO,
        }
    }
}

impl PoLine {
    fn net(&self, qty: Decimal) -> Decimal {
        round2(qty * self.unit_price)
    }
}

/// What a user edits while the order is a draft.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PoInput {
    pub supplier: Supplier,
    pub issue_date: String,
    pub expected_date: Option<String>,
    pub currency: String,
    pub exchange_rate: Option<Decimal>,
    pub lines: Vec<PoLine>,
    /// Delivery address, instructions and terms for the supplier.
    pub notes: Option<String>,
    /// Stock location the goods are received into (default: the receiver's default location).
    pub location_id: Option<Uuid>,
    /// Custom fields of purchases (docs/CUSTOMIZATION.md), carried to the purchase the order is billed as.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

impl Default for PoInput {
    fn default() -> Self {
        Self {
            supplier: Supplier::default(),
            issue_date: String::new(),
            expected_date: None,
            currency: "AED".into(),
            exchange_rate: None,
            lines: Vec::new(),
            notes: None,
            location_id: None,
            custom_fields: Default::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ReceivedLine {
    pub line: usize,
    pub quantity: Decimal,
    /// Batches, serials and bins of a tracked item's units (docs/ITEMS.md "Batches, serials and bins").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lots: Vec<items::LotLine>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Receipt {
    pub date: String,
    pub lines: Vec<ReceivedLine>,
    /// Stock movements recorded for tracked items.
    pub movements: Vec<Uuid>,
    pub by: String,
    pub at: String,
}

/// The encrypted document in `purchase_orders.data`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PoDoc {
    #[serde(flatten)]
    pub input: PoInput,
    pub receipts: Vec<Receipt>,
    pub sent_at: Option<String>,
    pub sent_to: Vec<String>,
    pub created_by: Option<String>,
    /// The supplier's answer in its portal (docs/SUPPLIERS.md), written in by the next member request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier_ack: Option<SupplierAck>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SupplierAck {
    /// "accepted" or "rejected".
    pub decision: String,
    pub at: String,
    pub note: Option<String>,
}

impl PoInput {
    fn fx(&self) -> Decimal {
        if self.currency == "AED" { Decimal::ONE } else { self.exchange_rate.unwrap_or(Decimal::ONE) }
    }

    fn normalize(&mut self) {
        self.supplier.normalize();
        self.currency = self.currency.trim().to_ascii_uppercase();
        if self.currency == "AED" {
            self.exchange_rate = None;
        }
        self.expected_date = self.expected_date.take().filter(|d| !d.is_empty());
        self.notes = self.notes.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        for l in &mut self.lines {
            l.description = l.description.trim().to_string();
            l.unit_code = l.unit_code.trim().to_ascii_uppercase();
            l.tax_category = l.tax_category.trim().to_ascii_uppercase();
            l.received = Decimal::ZERO;
        }
    }

    fn validate(&self, catalogue: &[items::Item]) -> AppResult<()> {
        let mut e = Errors::default();
        self.supplier.check(&mut e, "supplier.");
        let issue = v::parse_date(&self.issue_date);
        if issue.is_none() {
            e.add("issue_date", if self.issue_date.is_empty() { "required" } else { "invalid_date" });
        }
        match (self.expected_date.as_deref().map(v::parse_date), issue) {
            (Some(None), _) => e.add("expected_date", "invalid_date"),
            (Some(Some(x)), Some(i)) if x < i => e.add("expected_date", "out_of_range"),
            _ => {}
        }
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        match self.exchange_rate {
            None if self.currency != "AED" => e.add("exchange_rate", "required"),
            Some(r) => e.decimal("exchange_rate", r, Decimal::new(1, 6), Decimal::from(100_000), 6),
            None => {}
        }
        if self.lines.is_empty() {
            e.add("lines", "required");
        }
        if self.lines.len() > 200 {
            e.add("lines", "too_many");
        }
        let max = Decimal::from(MAX);
        for (i, l) in self.lines.iter().enumerate() {
            let f = |k: &str| format!("lines.{i}.{k}");
            e.text(&f("description"), &l.description, 1, 500);
            if l.quantity <= Decimal::ZERO {
                e.add(f("quantity"), "out_of_range");
            } else {
                e.decimal(&f("quantity"), l.quantity, Decimal::ZERO, max, 4);
            }
            if !(1..=3).contains(&l.unit_code.len()) || !l.unit_code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                e.add(f("unit_code"), "invalid");
            }
            e.decimal(&f("unit_price"), l.unit_price, Decimal::ZERO, max, 4);
            if !LINE_CATEGORIES.contains(&l.tax_category.as_str()) {
                e.add(f("tax_category"), "invalid");
            }
            if l.item_id.is_some_and(|id| !catalogue.iter().any(|it| it.id == id)) {
                e.add(f("item_id"), "invalid");
            }
        }
        e.opt_text("notes", &self.notes, 2000);
        e.finish()
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PoTotals {
    pub net: Decimal,
    pub vat: Decimal,
    pub total: Decimal,
    pub total_aed: Decimal,
    /// Net value of what has been received.
    pub received_net: Decimal,
}

/// VAT rounded once per category, as on the order's PDF and on an invoice (`calc::compute`).
fn vat_of(lines: &[PoLine], qty: impl Fn(&PoLine) -> Decimal) -> Decimal {
    calc::CATEGORIES
        .iter()
        .map(|c| {
            let taxable: Decimal = lines.iter().filter(|l| l.tax_category == *c).map(|l| l.net(qty(l))).sum();
            round2(taxable * calc::charged_rate(c) / Decimal::ONE_HUNDRED)
        })
        .sum()
}

impl PoDoc {
    pub fn totals(&self) -> PoTotals {
        let lines = &self.input.lines;
        let net: Decimal = lines.iter().map(|l| l.net(l.quantity)).sum();
        let vat = vat_of(lines, |l| l.quantity);
        PoTotals {
            net,
            vat,
            total: net + vat,
            total_aed: round2((net + vat) * self.input.fx()),
            received_net: lines.iter().map(|l| l.net(l.received)).sum(),
        }
    }

    /// Received when every line is in full, partly received when anything arrived.
    fn receipt_status(&self) -> &'static str {
        let lines = &self.input.lines;
        if lines.iter().all(|l| l.received >= l.quantity) {
            "received"
        } else if lines.iter().any(|l| l.received > Decimal::ZERO) {
            "partially_received"
        } else {
            "sent"
        }
    }
}

/// Which actions an order in `status` allows. Drafts are the only editable state; anything received
/// cannot be cancelled (bill it, or correct stock).
pub fn allowed(status: &str, action: &str) -> bool {
    matches!(
        (status, action),
        ("draft", "edit" | "delete" | "send" | "cancel")
            | ("sent", "send" | "receive" | "bill" | "cancel")
            | ("partially_received", "send" | "receive" | "bill")
            | ("received", "bill")
            | ("cancelled", "delete")
    )
}

fn not_allowed(status: &str) -> AppError {
    AppError::conflict("status", format!("Not possible for a purchase order that is {status}"))
}

pub struct Po {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub expense_id: Option<Uuid>,
    pub doc: PoDoc,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Po {
    pub fn summary(&self) -> Value {
        let t = self.doc.totals();
        json!({
            "id": self.id, "number": self.number, "status": self.status, "expense_id": self.expense_id,
            "supplier_name": self.doc.input.supplier.name, "supplier_trn": self.doc.input.supplier.trn,
            "issue_date": self.doc.input.issue_date, "expected_date": self.doc.input.expected_date,
            "currency": self.doc.input.currency, "total": t.total, "total_aed": t.total_aed,
            "supplier_ack": self.doc.supplier_ack.as_ref().map(|a| &a.decision),
            "created_at": rfc3339(self.created_at),
        })
    }

    fn to_json(&self) -> Value {
        let mut out = serde_json::to_value(&self.doc).expect("purchase order serialises");
        let o = out.as_object_mut().expect("object");
        o.insert("id".into(), json!(self.id));
        o.insert("number".into(), json!(self.number));
        o.insert("status".into(), json!(self.status));
        o.insert("expense_id".into(), json!(self.expense_id));
        o.insert("totals".into(), json!(self.doc.totals()));
        o.insert("created_at".into(), json!(rfc3339(self.created_at)));
        o.insert("updated_at".into(), json!(rfc3339(self.updated_at)));
        out
    }
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Po> {
    let id: Uuid = r.get("id");
    Ok(Po {
        id,
        number: r.get("number"),
        status: r.get("status"),
        expense_id: r.get("expense_id"),
        doc: open_doc(&ctx.dek, "purchase_orders", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Po>> {
    let rows = sqlx::query(
        "SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders WHERE company_id = $1 ORDER BY created_at DESC LIMIT 1000"
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

pub async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Po> {
    let r = sqlx::query("SELECT id, number, status, expense_id, data, created_at, updated_at FROM purchase_orders WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

pub(crate) async fn save(st: &AppState, ctx: &CompanyCtx, po: &mut Po) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_in(&mut tx, ctx, po).await?;
    tx.commit().await?;
    Ok(())
}

/// Writes the order if nobody wrote it since it was loaded (`409 purchase_order_changed`): two receipts or
/// bills of one order at once never both land.
async fn save_in(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, po: &mut Po) -> AppResult<()> {
    po.updated_at = sqlx::query_scalar(
        "UPDATE purchase_orders SET status = $3, expense_id = $4, data = $5, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(po.id)
    .bind(ctx.id)
    .bind(&po.status)
    .bind(po.expense_id)
    .bind(seal_doc(&ctx.dek, "purchase_orders", po.id, &po.doc))
    .bind(po.updated_at)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| {
        AppError::conflict("purchase_order_changed", "This purchase order was changed meanwhile; reload it")
    })?;
    Ok(())
}

pub async fn checked(st: &AppState, ctx: &CompanyCtx, mut input: PoInput) -> AppResult<PoInput> {
    input.normalize();
    input.validate(&items::load_items(st, ctx).await?)?;
    if input.location_id.is_some() {
        crate::inventory::location_for(st, ctx, input.location_id).await?;
    }
    Ok(input)
}

pub async fn create_po(st: &AppState, ctx: &CompanyCtx, input: PoInput) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let input = checked(st, ctx, input).await?;
    let id = Uuid::now_v7();
    let doc = PoDoc { input, created_by: Some(ctx.auth.name.clone()), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    let seq: i64 = sqlx::query_scalar("UPDATE companies SET po_seq = po_seq + 1 WHERE id = $1 RETURNING po_seq")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let number = format!("PO-{seq:05}");
    let r = sqlx::query(
        "INSERT INTO purchase_orders (id, company_id, number, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(seal_doc(&ctx.dek, "purchase_orders", id, &doc))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.created", json!({ "purchase_order_id": id, "number": number })).await;
    crate::rules::emit(st, ctx.id, "purchase_order", id, "created", &[], &[]).await;
    Ok(Po {
        id,
        number,
        status: "draft".into(),
        expense_id: None,
        doc,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

// ---------------------------------------------------------------------------
// Purchase orders: handlers
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    crate::supplier_portal::apply_answers(&st, &ctx).await?; // suppliers' answers from their portal
    Ok(Json(load_all(&st, &ctx).await?.iter().map(Po::summary).collect()))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut input): Input<PoInput>) -> AppResult<Response> {
    crate::custom_fields::check(&st, &ctx, "purchase_order", None, &mut input.custom_fields).await?;
    let po = create_po(&st, &ctx, input).await?;
    Ok((StatusCode::CREATED, Json(po.to_json())).into_response())
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    crate::supplier_portal::apply_answers(&st, &ctx).await?;
    Ok(Json(load(&st, &ctx, id).await?.to_json()))
}

async fn download_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let po = load(&st, &ctx, id).await?;
    crate::sales::pdf_response(pdf_doc(&po, ctx.profile(&st.db).await?)).await
}

/// The order laid out like our other documents: we issue it, the supplier is the addressee.
fn pdf_doc(po: &Po, us: crate::company::CompanyProfile) -> crate::pdf::Doc {
    let i = &po.doc.input;
    let lines: Vec<invoices::Line> = i
        .lines
        .iter()
        .map(|l| invoices::Line {
            description: l.description.clone(),
            quantity: l.quantity,
            unit_code: l.unit_code.clone(),
            unit_price: l.unit_price,
            tax_category: l.tax_category.clone(),
            ..Default::default()
        })
        .collect();
    let s = &i.supplier;
    let supplier = crate::customers::CustomerData {
        kind: "business".into(),
        name: s.name.clone(),
        trn: s.trn.clone(),
        email: s.email.clone(),
        address: crate::company::Address {
            street: s.address.clone().unwrap_or_default(),
            country: s.country.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    crate::pdf::Doc {
        kind: "purchase_order".into(),
        draft: po.status == "draft",
        number: po.number.clone(),
        type_code: None,
        totals: calc::compute(&lines, &[], i.fx()),
        input: invoices::InvoiceInput {
            issue_date: i.issue_date.clone(),
            due_date: i.expected_date.clone(),
            currency: i.currency.clone(),
            exchange_rate: i.exchange_rate,
            notes: i.notes.clone(),
            lines,
            ..Default::default()
        },
        seller: us,
        buyer: Some(crate::customers::Customer {
            id: Uuid::nil(),
            data: supplier,
            created_at: String::new(),
            updated_at: String::new(),
        }),
        pay_url: None,
        uuid: None,
        simplified: false,
        principal: None,
        fields: Vec::new(),
    }
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(input): Input<PoInput>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    if !allowed(&po.status, "edit") {
        return Err(not_allowed(&po.status));
    }
    po.doc.input = checked(&st, &ctx, input).await?;
    let changed =
        crate::custom_fields::check(&st, &ctx, "purchase_order", Some(id), &mut po.doc.input.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "purchase_orders", id, &po.doc).await?;
    save_in(&mut tx, &ctx, &mut po).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.updated", json!({ "purchase_order_id": id })).await;
    crate::rules::emit(&st, ctx.id, "purchase_order", id, "updated", &changed, &[]).await;
    Ok(Json(po.to_json()))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let po = load(&st, &ctx, id).await?;
    if !allowed(&po.status, "delete") {
        return Err(not_allowed(&po.status));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let gone = sqlx::query("DELETE FROM purchase_orders WHERE id = $1 AND company_id = $2 AND updated_at = $3")
        .bind(id)
        .bind(ctx.id)
        .bind(po.updated_at)
        .execute(&mut *tx)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(AppError::conflict(
            "purchase_order_changed",
            "This purchase order was changed meanwhile; reload it",
        ));
    }
    tx.commit().await?;
    ctx.audit(&st.db, "purchase_order.deleted", json!({ "purchase_order_id": id, "number": po.number })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    if !allowed(&po.status, "cancel") {
        return Err(not_allowed(&po.status));
    }
    po.status = "cancelled".into();
    save(&st, &ctx, &mut po).await?;
    ctx.audit(&st.db, "purchase_order.cancelled", json!({ "purchase_order_id": id })).await;
    Ok(Json(po.to_json()))
}

/// For orders sent outside the app (phone, WhatsApp, the supplier's portal).
async fn mark_sent(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut po = load(&st, &ctx, id).await?;
    if po.status != "draft" {
        return Err(not_allowed(&po.status));
    }
    po.status = "sent".into();
    po.doc.sent_at.get_or_insert_with(now);
    save(&st, &ctx, &mut po).await?;
    ctx.audit(&st.db, "purchase_order.marked_sent", json!({ "purchase_order_id": id })).await;
    crate::supplier_portal::touch_supplier(&st, &ctx, &po.doc.input.supplier).await; // to acknowledge in its portal
    crate::rules::emit(&st, ctx.id, "purchase_order", id, "sent", &[], &[]).await;
    Ok(Json(po.to_json()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SendIn {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub message: Option<String>,
}

/// Plain-text order in English and Arabic.
fn compose(company: &str, po: &Po, message: Option<&str>) -> (String, String) {
    let d = &po.doc.input;
    let t = po.doc.totals();
    let cur = &d.currency;
    let lines: Vec<String> = d
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            format!(
                "{}. {} — {} {} × {cur} {} = {cur} {}",
                i + 1,
                l.description,
                l.quantity.normalize(),
                l.unit_code,
                grouped(l.unit_price),
                grouped(l.net(l.quantity))
            )
        })
        .collect();
    let expected = d.expected_date.as_deref().map(|x| format!("Expected delivery: {x}\n")).unwrap_or_default();
    let expected_ar = d.expected_date.as_deref().map(|x| format!("موعد التسليم المتوقع: {x}\n")).unwrap_or_default();
    let notes = d.notes.as_deref().map(|n| format!("\n{n}\n")).unwrap_or_default();
    let note = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let subject = format!("Purchase order {} from {company} / أمر شراء", po.number);
    let body = format!(
        "{note}Purchase order {num} from {company}\nDate: {date}\n{expected}\n{lines}\n\n\
         Total excl. VAT: {cur} {net}\nVAT: {cur} {vat}\nTotal: {cur} {total}\n{notes}\n\
         Please confirm the order and the delivery date by replying to this email, and quote {num} on your invoice.\n\n\
         أمر شراء رقم {num} من {company}\nالتاريخ: {date}\n{expected_ar}\
         الإجمالي شامل الضريبة: {cur} {total}\n\
         يرجى تأكيد الطلب وموعد التسليم بالرد على هذه الرسالة، وذكر الرقم {num} في فاتورتكم.{footer}",
        num = po.number,
        date = d.issue_date,
        lines = lines.join("\n"),
        net = grouped(t.net),
        vat = grouped(t.vat),
        total = grouped(t.total),
        footer = mail::FOOTER,
    );
    (subject, body)
}

pub async fn send_po(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: SendIn) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let po = load(st, ctx, id).await?;
    if !allowed(&po.status, "send") {
        return Err(not_allowed(&po.status));
    }
    let mut e = Errors::default();
    for (i, a) in req.to.iter().enumerate() {
        if !v::is_email(a) {
            e.add(format!("to.{i}"), "invalid_email");
        }
    }
    for (i, a) in req.cc.iter().enumerate() {
        if !v::is_email(a) {
            e.add(format!("cc.{i}"), "invalid_email");
        }
    }
    if req.to.len() + req.cc.len() > 10 {
        e.add("to", "too_many");
    }
    e.opt_text("message", &req.message, 2000);
    e.finish()?;
    let to = if req.to.is_empty() { po.doc.input.supplier.email.clone().into_iter().collect() } else { req.to };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let mailer = crate::smtp::mailer(st, ctx)
        .await?
        .ok_or_else(|| AppError::conflict("email_disabled", "No SMTP server is configured for this company"))?;
    st.guard.hit(&format!("supplier-email:{}", ctx.id), 200, 3600).await?;
    let profile = ctx.profile(&st.db).await?;
    let (subject, body) = compose(profile.display_name(), &po, req.message.as_deref());
    let doc = pdf_doc(&po, profile.clone());
    let attachments = vec![(doc.filename(), "application/pdf".to_string(), crate::sales::render_pdf(doc).await?)];
    let out = Outgoing {
        to: to.clone(),
        cc: req.cc.clone(),
        reply_to: profile.email.clone().or_else(|| Some(ctx.auth.email.clone())),
        from_name: Some(profile.display_name().to_string()),
        subject,
        body,
        attachments,
    };
    let sent = mailer.send_full(&out).await;
    ctx.audit(
        &st.db,
        "purchase_order.email",
        json!({ "purchase_order_id": id, "ok": sent.is_ok(), "recipients": to.len() + req.cc.len() }),
    )
    .await;
    if let Err(err) = sent {
        tracing::warn!("purchase order email {id} failed: {err}");
        return Err(AppError::new(
            StatusCode::FAILED_DEPENDENCY,
            "email_failed",
            format!("The email was not sent: {err}"),
        ));
    }
    // The email took a while: what it changes goes onto the order as it is now (a receipt may have landed).
    let mut po = load(st, ctx, id).await?;
    if po.status == "draft" {
        po.status = "sent".into();
    }
    po.doc.sent_at = Some(now());
    po.doc.sent_to = to;
    save(st, ctx, &mut po).await?;
    let data = json!({ "object": "purchase_order", "id": po.id, "number": po.number, "status": po.status });
    crate::webhooks::emit(st, ctx.id, "purchase_order.sent", data).await;
    crate::supplier_portal::touch_supplier(st, ctx, &po.doc.input.supplier).await;
    Ok(po)
}

async fn email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(send_po(&st, &ctx, id, req).await?.to_json()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ReceiveIn {
    pub date: Option<String>,
    /// Empty: everything still outstanding.
    pub lines: Vec<ReceivedLine>,
    /// Where the goods go (default: the order's location, else the receiver's default location).
    pub location_id: Option<Uuid>,
}

/// Books goods in: tracked catalogue items get a stock receipt at the order price in AED.
pub async fn receive_po(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ReceiveIn) -> AppResult<Po> {
    ctx.require(Role::Accountant)?;
    let mut po = load(st, ctx, id).await?;
    if !allowed(&po.status, "receive") {
        return Err(not_allowed(&po.status));
    }
    let date = req.date.filter(|d| !d.is_empty()).unwrap_or_else(|| invoices::today().to_string());
    let mut e = Errors::default();
    if v::parse_date(&date).is_none() {
        e.add("date", "invalid_date");
    }
    let wanted: Vec<ReceivedLine> = if req.lines.is_empty() {
        po.doc
            .input
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.received < l.quantity)
            .map(|(i, l)| ReceivedLine { line: i, quantity: l.quantity - l.received, lots: Vec::new() })
            .collect()
    } else {
        req.lines.into_iter().filter(|r| !r.quantity.is_zero()).collect()
    };
    if wanted.is_empty() {
        e.add("lines", "required");
    }
    let mut seen = std::collections::HashSet::new();
    for (i, r) in wanted.iter().enumerate() {
        match po.doc.input.lines.get(r.line) {
            None => e.add(format!("lines.{i}.line"), "invalid"),
            Some(_) if !seen.insert(r.line) => e.add(format!("lines.{i}.line"), "invalid"),
            Some(l) if r.quantity < Decimal::ZERO || l.received + r.quantity > l.quantity => {
                e.add(format!("lines.{i}.quantity"), "out_of_range")
            }
            Some(_) => e.decimal(&format!("lines.{i}.quantity"), r.quantity, Decimal::ZERO, Decimal::from(MAX), 4),
        }
    }
    e.finish()?;
    let location = crate::inventory::location_for(st, ctx, req.location_id.or(po.doc.input.location_id)).await?;
    let fx = po.doc.input.fx();
    let catalogue = items::load_items(st, ctx).await?;
    let mut checked = Vec::new();
    for (i, r) in wanted.iter().enumerate() {
        let line = &po.doc.input.lines[r.line];
        let Some(item) = line.item_id.and_then(|iid| catalogue.iter().find(|i| i.id == iid)) else { continue };
        if !item.data.track_stock {
            continue;
        }
        let m = items::MovementData {
            kind: "receipt".into(),
            date: date.clone(),
            quantity: r.quantity,
            unit_cost: Some((line.unit_price * fx).round_dp(4)),
            expense_id: None,
            reason: Some(po.number.clone()),
            location_id: Some(location),
            lots: r.lots.clone(),
            ..Default::default()
        };
        checked.push((i, item, items::checked_movement(st, ctx, item, m).await?));
    }
    // The stock and the order change together: a second receipt of the same units at once (or a retry
    // after a failure) finds the order changed and books nothing.
    let mut tx = ctx.begin(&st.db).await?;
    // Batches and serials arrive with the goods, all lines checked together (a serial on two lines is one
    // too many); errors name the received line (`lines.<i>.lots`).
    if let Some(day) = v::parse_date(&date) {
        let wants = checked
            .iter_mut()
            .map(|(i, item, m)| crate::lots::Want {
                item_id: item.id,
                quantity: m.quantity,
                lots: &mut m.lots,
                field: format!("lines.{i}.lots"),
            })
            .collect();
        crate::lots::resolve(st, ctx, &mut tx, location, day, wants, false).await?;
    }
    let mut movements = Vec::new();
    for (_, item, m) in &checked {
        movements.push(items::insert_movement(&mut tx, ctx, item.id, m).await?);
    }
    for r in &wanted {
        po.doc.input.lines[r.line].received += r.quantity;
    }
    po.doc.receipts.push(Receipt {
        date,
        lines: wanted,
        movements: movements.clone(),
        by: ctx.auth.name.clone(),
        at: now(),
    });
    po.status = po.doc.receipt_status().into();
    save_in(&mut tx, ctx, &mut po).await?;
    tx.commit().await?;
    for (mid, (_, item, m)) in movements.iter().zip(&checked) {
        ctx.audit(&st.db, "stock.movement_recorded", json!({ "item_id": item.id, "movement_id": mid, "kind": m.kind }))
            .await;
    }
    ctx.audit(&st.db, "purchase_order.received", json!({ "purchase_order_id": id, "status": po.status })).await;
    Ok(po)
}

async fn receive(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ReceiveIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(receive_po(&st, &ctx, id, req).await?.to_json()))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct BillIn {
    date: Option<String>,
    /// The supplier's invoice number.
    document_number: Option<String>,
    category: Option<String>,
    /// Record it although a purchase with this supplier and number is already recorded (the duplicate check of
    /// manual entry, FTA checklist 2.17).
    #[serde(default)]
    allow_duplicate: bool,
}

/// The purchase an order turns into: what was received (everything ordered when nothing was), a line per order
/// line with its own VAT treatment, so a bill mixing categories reports each in its box. Each category's VAT is the
/// order's (rounded on the category's total), shared over its lines. A foreign supplier charges no UAE VAT: the buyer
/// self-accounts for it (reverse charge) at 5% on the lines that would be standard rated here; its zero-rated, exempt
/// and out-of-scope lines carry none. The bill is paid later, due on the supplier's terms (`bill_po`).
fn bill_data(po: &Po, catalogue: &[items::Item], date: String) -> ExpenseData {
    let d = &po.doc.input;
    let any_received = d.lines.iter().any(|l| l.received > Decimal::ZERO);
    let qty = |l: &PoLine| if any_received { l.received } else { l.quantity };
    let foreign = d.supplier.country != "AE";
    let stock =
        |l: &PoLine| l.item_id.and_then(|id| catalogue.iter().find(|i| i.id == id)).is_some_and(|i| i.data.track_stock);
    let billed: Vec<&PoLine> = d.lines.iter().filter(|l| !qty(l).is_zero()).collect();
    let treatment = |c: &str| match (foreign, c) {
        (true, "S" | "AE") | (false, "AE") => "reverse_charge",
        (false, "S") => "standard",
        (_, "Z") => "zero",
        (_, "E") => "exempt",
        _ => "out_of_scope",
    };
    let mut vat: Vec<Decimal> = vec![Decimal::ZERO; billed.len()];
    for t in ["standard", "reverse_charge"] {
        let idx: Vec<usize> = (0..billed.len()).filter(|&i| treatment(&billed[i].tax_category) == t).collect();
        let Some(&last) = idx.last() else { continue };
        let net = |i: usize| billed[i].net(qty(billed[i]));
        let total = round2(idx.iter().map(|&i| net(i)).sum::<Decimal>() * Decimal::new(5, 2));
        for &i in &idx {
            vat[i] = if i == last {
                total - idx.iter().filter(|&&j| j != last).map(|&j| vat[j]).sum::<Decimal>()
            } else {
                round2(net(i) * Decimal::new(5, 2))
            };
        }
    }
    let lines = billed
        .iter()
        .zip(vat)
        .map(|(l, vat)| PurchaseLine {
            description: if l.description.trim().is_empty() { po.number.clone() } else { l.description.clone() },
            category: if stock(l) { "cost_of_sales" } else { "other" }.into(),
            net_amount: l.net(qty(l)),
            vat_amount: vat,
            treatment: treatment(&l.tax_category).into(),
            ..Default::default()
        })
        .collect();
    let descriptions: Vec<&str> = billed.iter().map(|l| l.description.as_str()).collect();
    ExpenseData {
        date,
        supplier_name: d.supplier.name.clone(),
        supplier_trn: d.supplier.trn.clone(),
        supplier_country: d.supplier.country.clone(),
        description: format!("{}: {}", po.number, descriptions.join("; ")).chars().take(500).collect(),
        currency: d.currency.clone(),
        exchange_rate: d.exchange_rate,
        lines,
        notes: Some(format!("From purchase order {}", po.number)),
        custom_fields: d.custom_fields.clone(),
        ..Default::default()
    }
}

pub async fn bill_po(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    date: Option<String>,
    document_number: Option<String>,
    category: Option<String>,
    allow_duplicate: bool,
) -> AppResult<(Po, StoredExpense)> {
    ctx.require(Role::Accountant)?;
    let po = load(st, ctx, id).await?;
    if !allowed(&po.status, "bill") {
        return Err(not_allowed(&po.status));
    }
    let catalogue = items::load_items(st, ctx).await?;
    let date = date.filter(|d| !d.is_empty()).unwrap_or_else(|| invoices::today().to_string());
    let mut data = bill_data(&po, &catalogue, date);
    data.document_number = document_number.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if let Some(c) = category.filter(|c| !c.is_empty()) {
        data.category = c.clone();
        for l in &mut data.lines {
            l.category = c.clone();
        }
    }
    data.normalize();
    data.due_date = Some(crate::suppliers::due_date(st, ctx, &data).await?);
    let day = data.validate()?;
    let mut po = po;
    // The duplicate check of manual entry (FTA checklist 2.17) in the transaction that claims the order: a second
    // click waits for the first and finds the order billed.
    let (expense, mut tx) = expenses::insert_tx(st, ctx, data, day, None, allow_duplicate).await?;
    claim_bill(&mut tx, ctx, &mut po, expense.id).await?;
    tx.commit().await?;
    expenses::inserted(st, ctx, &expense).await;
    billed(st, ctx, &po, &expense).await?;
    Ok((po, expense))
}

/// Marks an order billed by `expense` (from the order itself or a supplier e-invoice) on the transaction
/// that records the expense: an order billed meanwhile (`409 purchase_order_changed`) rolls the expense back,
/// so it is never in the books twice.
pub async fn claim_bill(db: &mut sqlx::PgConnection, ctx: &CompanyCtx, po: &mut Po, expense: Uuid) -> AppResult<()> {
    if !allowed(&po.status, "bill") {
        return Err(not_allowed(&po.status));
    }
    po.status = "billed".into();
    po.expense_id = Some(expense);
    save_in(db, ctx, po).await
}

/// Once the bill is committed: its stock receipts move onto the purchase once the purchase is in the
/// books (now, or when approved).
pub async fn billed(st: &AppState, ctx: &CompanyCtx, po: &Po, expense: &StoredExpense) -> AppResult<()> {
    if expense.approval.is_none() {
        link_stock(st, ctx, po, expense.id).await?;
    }
    ctx.audit(&st.db, "purchase_order.billed", json!({ "purchase_order_id": po.id, "expense_id": expense.id })).await;
    Ok(())
}

async fn link_stock(st: &AppState, ctx: &CompanyCtx, po: &Po, expense_id: Uuid) -> AppResult<()> {
    let ids: Vec<Uuid> = po.doc.receipts.iter().flat_map(|r| r.movements.iter().copied()).collect();
    if ids.is_empty() { Ok(()) } else { items::link_receipts(st, ctx, &ids, expense_id).await }
}

async fn bill(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<BillIn>,
) -> AppResult<Json<Value>> {
    let (po, expense) =
        bill_po(&st, &ctx, id, req.date, req.document_number, req.category, req.allow_duplicate).await?;
    Ok(Json(json!({ "purchase_order": po.to_json(), "expense": expenses::to_json_for(&st, &ctx, &expense).await? })))
}

/// The open order (sent or received, not billed) that a supplier invoice most likely bills: same
/// supplier (TRN, else name) and currency, net amount within 1% (at least 1.00).
pub async fn match_for(
    st: &AppState,
    ctx: &CompanyCtx,
    trn: Option<&str>,
    name: &str,
    currency: &str,
    net: Decimal,
) -> AppResult<Option<Value>> {
    let tolerance = (net.abs() / Decimal::ONE_HUNDRED).max(Decimal::ONE);
    let same = |s: &Supplier| match (trn, s.trn.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => s.name.trim().eq_ignore_ascii_case(name.trim()),
    };
    let best = load_all(st, ctx)
        .await?
        .into_iter()
        .filter(|p| allowed(&p.status, "bill") && same(&p.doc.input.supplier) && p.doc.input.currency == currency)
        .filter_map(|p| {
            let t = p.doc.totals();
            let target = if t.received_net.is_zero() { t.net } else { t.received_net };
            let gap = (target - net).abs();
            (gap <= tolerance).then_some((gap, p))
        })
        .min_by_key(|(gap, _)| *gap);
    Ok(best.map(|(_, p)| json!({ "id": p.id, "number": p.number, "total": p.doc.totals().total, "status": p.status })))
}

/// Suppliers seen on orders and purchases, for the order form.
async fn suppliers(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(known_suppliers(&st, &ctx).await?.into_iter().take(500).map(|s| json!(s)).collect()))
}

/// Suppliers seen on orders and purchases, by name (supplier profiles add bank details: `suppliers.rs`).
pub async fn known_suppliers(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Supplier>> {
    let mut by_key: BTreeMap<String, Supplier> = BTreeMap::new();
    for e in expenses::load_range(st, ctx, None, None).await? {
        let key = e.data.supplier_trn.clone().unwrap_or_else(|| e.data.supplier_name.to_lowercase());
        by_key.entry(key).or_insert_with(|| Supplier {
            name: e.data.supplier_name.clone(),
            trn: e.data.supplier_trn.clone(),
            country: e.data.supplier_country.clone(),
            ..Default::default()
        });
    }
    // Orders are newer and carry emails: they win.
    for p in load_all(st, ctx).await?.into_iter().rev() {
        let s = p.doc.input.supplier;
        by_key.insert(s.key(), s);
    }
    let mut list: Vec<Supplier> = by_key.into_values().collect();
    list.sort_by_key(|s| s.name.to_lowercase());
    Ok(list)
}

// ---------------------------------------------------------------------------
// Expense approvals
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ApprovalSettings {
    pub enabled: bool,
    /// With approvals on, accountants' expenses always wait for approval; admins' only above this
    /// total in AED (VAT included). The owner's never do.
    pub threshold_aed: Option<Decimal>,
}

pub async fn settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<ApprovalSettings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM purchasing_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map_or_else(|| Ok(ApprovalSettings::default()), |d| open_doc(&ctx.dek, "purchasing_settings", ctx.id, &d))
}

/// The rule itself, kept pure for tests.
pub fn needs_approval(s: &ApprovalSettings, role: Role, total_aed: Decimal) -> bool {
    s.enabled && role != Role::Owner && (role < Role::Admin || s.threshold_aed.is_some_and(|t| total_aed > t))
}

/// Whether an expense entered (or changed) by this member now waits for approval.
pub async fn approval_needed(st: &AppState, ctx: &CompanyCtx, data: &ExpenseData) -> AppResult<bool> {
    if ctx.role == Role::Owner {
        return Ok(false);
    }
    Ok(needs_approval(&settings(st, ctx).await?, ctx.role, data.totals().total_aed))
}

/// Admins and the owner decide; nobody but the owner decides on their own expense.
fn can_decide(ctx: &CompanyCtx, e: &StoredExpense) -> bool {
    ctx.role >= Role::Admin && (ctx.role == Role::Owner || e.submitted_by != Some(ctx.auth.user_id))
}

/// Who decided, when and why (encrypted in `expenses.approval_enc`).
#[derive(Serialize, Deserialize)]
struct Decision {
    status: String,
    by: Uuid,
    by_name: String,
    at: String,
    comment: Option<String>,
}

fn approvals_link(st: &AppState, ctx: &CompanyCtx) -> String {
    format!("{}/c/{}/approvals", st.cfg.public_url, ctx.id)
}

/// Emails the approvers about a new pending expense (in the background).
pub async fn notify_submitted(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense) {
    let rows: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND m.role IN ('owner', 'admin') AND m.user_id <> $2",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_all(&st.db)
    .await;
    let Ok(to) = rows else { return };
    if to.is_empty() {
        return;
    }
    let total = grouped(e.data.totals().total_aed);
    let (who, supplier, link) = (&ctx.auth.name, &e.data.supplier_name, approvals_link(st, ctx));
    let subject = format!("Expense to approve: {supplier}, AED {total} / مصروف بانتظار الموافقة");
    let body = format!(
        "{who} submitted an expense for approval: {supplier}, AED {total} ({date}).\n\
         It stays out of the VAT return and the books until it is approved. Review it here:\n{link}\n\n\
         أرسل {who} مصروفًا للموافقة: {supplier}، {total} درهم ({date}).\n\
         لن يُحتسب في إقرار ضريبة القيمة المضافة أو الدفاتر حتى تتم الموافقة عليه. راجعه هنا:\n{link}{footer}",
        date = e.data.date,
        footer = mail::FOOTER,
    );
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), to, subject, body);
}

async fn notify_decided(st: &AppState, ctx: &CompanyCtx, e: &StoredExpense, approved: bool, comment: Option<&str>) {
    let Some(uid) = e.submitted_by.filter(|u| *u != ctx.auth.user_id) else { return };
    let Ok(Some(email)) =
        sqlx::query_scalar::<_, String>("SELECT email FROM users WHERE id = $1").bind(uid).fetch_optional(&st.db).await
    else {
        return;
    };
    let total = grouped(e.data.totals().total_aed);
    let (supplier, who) = (&e.data.supplier_name, &ctx.auth.name);
    let link = format!("{}/c/{}/expenses?open={}", st.cfg.public_url, ctx.id, e.id);
    let why = comment.map(|c| format!("\n“{c}”\n")).unwrap_or_default();
    let (subject, en, ar) = if approved {
        (
            format!("Expense approved: {supplier}, AED {total} / تمت الموافقة"),
            format!("{who} approved your expense {supplier}, AED {total}. It is now in the books."),
            format!("وافق {who} على مصروفك {supplier}، {total} درهم، وأصبح مسجلًا في الدفاتر."),
        )
    } else {
        (
            format!("Expense rejected: {supplier}, AED {total} / تم الرفض"),
            format!("{who} rejected your expense {supplier}, AED {total}. Edit it to submit it again."),
            format!("رفض {who} مصروفك {supplier}، {total} درهم. عدّله لإرساله مرة أخرى."),
        )
    };
    let body = format!("{en}{why}\n{link}\n\n{ar}\n{link}{}", mail::FOOTER);
    mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), vec![email], subject, body);
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    comment: Option<String>,
    /// `updated_at` of the version the approver reviewed: a decision on an expense edited since is refused.
    updated_at: Option<String>,
}

async fn decide(st: &AppState, ctx: &CompanyCtx, id: Uuid, approve: bool, req: DecisionIn) -> AppResult<Value> {
    ctx.require(Role::Admin)?;
    let comment = req.comment;
    let mut e = expenses::load_one(st, ctx, id).await?;
    let reviewed = v::version(&req.updated_at)?.unwrap_or(e.updated_at);
    match (e.approval.as_deref(), approve) {
        (Some("pending"), _) | (Some("rejected"), true) => {}
        _ => return Err(AppError::conflict("not_pending", "This expense is not waiting for approval")),
    }
    if !can_decide(ctx, &e) {
        return Err(AppError::conflict("own_expense", "Another admin or the owner must decide on your own expense"));
    }
    let comment = comment.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let mut err = Errors::default();
    if approve {
        err.opt_text("comment", &comment, 500);
    } else {
        err.text("comment", comment.as_deref().unwrap_or(""), 1, 500);
    }
    err.finish()?;
    if approve {
        expenses::ensure_open(st, ctx, &e.data, e.imported).await?; // its payment and spread months post too
    }
    // The corrected copy of a posted purchase (`expenses::reverse`): approving it reverses the purchase it corrects.
    let original = match e.data.corrects.filter(|_| approve) {
        Some(oid) => {
            let gone = || AppError::conflict("already_reversed", "The purchase this corrects was reversed or deleted");
            let o = expenses::load_one(st, ctx, oid).await.map_err(|_| gone())?;
            match o.data.reversal.as_ref().map(|r| r.replaced_by) {
                Some(by) if by == Some(id) => None, // reversed with it already
                Some(_) => return Err(gone()),
                None => {
                    // The version the correction was made from: an edit since would be undone by reversing it.
                    if v::version(&e.data.corrects_version)?.is_some_and(|made| made != o.updated_at) {
                        return Err(AppError::conflict(
                            "correction_outdated",
                            "The purchase this corrects was changed since: reject this correction and correct it again",
                        ));
                    }
                    expenses::ensure_reversible(st, ctx, &o).await?;
                    Some(o)
                }
            }
        }
        None => None,
    };
    let decision = Decision {
        status: if approve { "approved" } else { "rejected" }.into(),
        by: ctx.auth.user_id,
        by_name: ctx.auth.name.clone(),
        at: now(),
        comment: comment.clone(),
    };
    let approval = (!approve).then(|| "rejected".to_string());
    let mut tx = ctx.begin(&st.db).await?;
    // Only the version that was reviewed, still waiting and not in the trash: an edit meanwhile (which may
    // change the amount) needs a new look.
    let decided: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE expenses SET approval = $3, approval_enc = $4, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $5 AND approval = $6 AND deleted_at IS NULL \
         RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&approval)
    .bind(seal_doc(&ctx.dek, "expenses-approval", id, &decision))
    .bind(reviewed)
    .bind(e.approval.as_deref())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(updated) = decided else {
        return Err(AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it"));
    };
    if let Some(o) = &original {
        expenses::reverse_tx(st, ctx, &mut tx, o, o.updated_at, Some(id)).await?;
    }
    tx.commit().await?;
    if let Some(o) = &original {
        ctx.audit(&st.db, "expense.reversed", json!({ "expense_id": o.id, "replaced_by": id })).await;
    }
    e.updated_at = updated;
    ctx.audit(&st.db, if approve { "expense.approved" } else { "expense.rejected" }, json!({ "expense_id": id })).await;
    if approve {
        let data = json!({ "object": "expense", "id": id, "status": "approved" });
        crate::webhooks::emit(st, ctx.id, "expense.approved", data).await;
    }
    e.approval = approval;
    e.decision = Some(json!(decision));
    if approve {
        let po: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM purchase_orders WHERE company_id = $1 AND expense_id = $2")
                .bind(ctx.id)
                .bind(id)
                .fetch_optional(&st.db)
                .await?;
        if let Some(po) = po {
            link_stock(st, ctx, &load(st, ctx, po).await?, id).await?;
        }
    }
    notify_decided(st, ctx, &e, approve, comment.as_deref()).await;
    expenses::to_json_for(st, ctx, &e).await
}

async fn approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, id, true, req).await?))
}

async fn reject(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, id, false, req).await?))
}

/// The approval queue: pending and rejected expenses with who submitted them.
pub async fn queue(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let list = expenses::awaiting(st, ctx).await?;
    let ids: Vec<Uuid> = list.iter().filter_map(|e| e.submitted_by).collect();
    let names: BTreeMap<Uuid, String> = sqlx::query("SELECT id, name FROM users WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_all(&st.db)
        .await?
        .iter()
        .map(|r| (r.get("id"), r.get("name")))
        .collect();
    let item = |e: &StoredExpense| {
        let mut j = expenses::to_json(e);
        j["submitted_by_name"] = json!(e.submitted_by.and_then(|u| names.get(&u)));
        j["can_decide"] = json!(can_decide(ctx, e));
        j
    };
    let (pending, rejected): (Vec<&StoredExpense>, Vec<&StoredExpense>) =
        list.iter().partition(|e| e.approval.as_deref() == Some("pending"));
    Ok(json!({
        "settings": settings(st, ctx).await?,
        "pending": pending.into_iter().map(item).collect::<Vec<_>>(),
        "rejected": rejected.into_iter().map(item).collect::<Vec<_>>(),
    }))
}

async fn get_queue(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(queue(&st, &ctx).await?))
}

/// For the navigation badge: what this member can decide, and their own rejected expenses.
async fn count(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE approval = 'pending' AND ($2 OR submitted_by IS DISTINCT FROM $3)) AS to_decide, \
                count(*) FILTER (WHERE approval = 'rejected' AND submitted_by = $3) AS mine_rejected \
         FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND approval IS NOT NULL",
    )
    .bind(ctx.id)
    .bind(ctx.role == Role::Owner)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    let to_decide: i64 = if ctx.role >= Role::Admin { r.get("to_decide") } else { 0 };
    Ok(Json(json!({ "pending": to_decide, "rejected": r.get::<i64, _>("mine_rejected") })))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(s): Input<ApprovalSettings>,
) -> AppResult<Json<ApprovalSettings>> {
    ctx.require(Role::Admin)?;
    if let Some(t) = s.threshold_aed {
        let mut e = Errors::default();
        e.decimal("threshold_aed", t, Decimal::ZERO, Decimal::from(MAX), 2);
        e.finish()?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "purchasing_settings", ctx.id, &s).await?;
    sqlx::query(
        "INSERT INTO purchasing_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "purchasing_settings", ctx.id, &s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "purchasing.approvals_updated", json!({ "enabled": s.enabled })).await;
    Ok(Json(s))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/purchase-orders", get(list).post(create))
        .route("/api/companies/{cid}/purchase-orders/suppliers", get(suppliers))
        .route("/api/companies/{cid}/purchase-orders/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/purchase-orders/{id}/email", post(email))
        .route("/api/companies/{cid}/purchase-orders/{id}/pdf", get(download_pdf))
        .route("/api/companies/{cid}/purchase-orders/{id}/mark-sent", post(mark_sent))
        .route("/api/companies/{cid}/purchase-orders/{id}/receive", post(receive))
        .route("/api/companies/{cid}/purchase-orders/{id}/bill", post(bill))
        .route("/api/companies/{cid}/purchase-orders/{id}/cancel", post(cancel))
        .route("/api/companies/{cid}/expense-approvals", get(get_queue))
        .route("/api/companies/{cid}/expense-approvals/count", get(count))
        .route("/api/companies/{cid}/expense-approvals/settings", put(put_settings))
        .route("/api/companies/{cid}/expenses/{id}/approve", post(approve))
        .route("/api/companies/{cid}/expenses/{id}/reject", post(reject))
}

// ---------------------------------------------------------------------------
// AI tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_purchase_orders",
        description: "List purchase orders (newest first) with supplier, status (draft, sent, partially_received, received, billed, cancelled) and total. Pass an id or number for one order with its lines and receipts.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "order": { "type": "string", "description": "id or number, e.g. PO-00012" }, "status": { "type": "string" } }),
                &[],
            )
        },
    },
    Tool {
        name: "create_purchase_order",
        description: "Create a draft purchase order to a supplier. Lines may reference catalogue items (item_id from search_items); tax_category is S (5%), Z, E or O. Foreign currency needs exchange_rate.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "supplier": { "type": "object", "properties": {
                        "name": { "type": "string" }, "trn": { "type": "string" }, "email": { "type": "string" },
                        "country": { "type": "string", "description": "ISO alpha-2, default AE" }, "address": { "type": "string" } },
                        "required": ["name"] },
                    "issue_date": { "type": "string", "description": "YYYY-MM-DD, default today" },
                    "expected_date": { "type": "string" },
                    "currency": { "type": "string", "description": "default AED" },
                    "exchange_rate": { "type": "string" },
                    "lines": { "type": "array", "items": { "type": "object", "properties": {
                        "item_id": { "type": "string" }, "description": { "type": "string" }, "quantity": { "type": "string" },
                        "unit_code": { "type": "string" }, "unit_price": { "type": "string", "description": "excluding VAT" },
                        "tax_category": { "type": "string", "enum": LINE_CATEGORIES } },
                        "required": ["description", "quantity", "unit_price"] } },
                    "notes": { "type": "string" }
                }),
                &["supplier", "lines"],
            )
        },
    },
    Tool {
        name: "send_purchase_order",
        description: "Email a purchase order to the supplier (their email on the order unless `to` is given). Sends an email outside the company.",
        access: Access::Critical,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "order": { "type": "string", "description": "id or number" }, "to": { "type": "array", "items": { "type": "string" } }, "message": { "type": "string" } }),
                &["order"],
            )
        },
    },
    Tool {
        name: "list_expense_approvals",
        description: "Expenses waiting for approval and recently rejected ones. Approving or rejecting is done by an admin in the app only; the assistant cannot do it.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
];

/// Models sometimes send numbers where the API takes decimal strings.
fn stringify_numbers(v: &mut Value) {
    match v {
        Value::Number(n) => *v = Value::String(n.to_string()),
        Value::Array(a) => a.iter_mut().for_each(stringify_numbers),
        Value::Object(o) => o.values_mut().for_each(stringify_numbers),
        _ => {}
    }
}

async fn find(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Po> {
    if let Ok(id) = key.trim().parse::<Uuid>() {
        return load(st, ctx, id).await;
    }
    load_all(st, ctx)
        .await?
        .into_iter()
        .find(|p| p.number.eq_ignore_ascii_case(key.trim()))
        .ok_or_else(AppError::not_found)
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let mut input = input.clone();
    stringify_numbers(&mut input);
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let card = |summary: String, id: Uuid| {
        Some(ChatAction {
            tool: name.into(),
            ok: true,
            summary,
            link: Some(format!("/c/{}/purchase-orders/{id}", ctx.id)),
        })
    };
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_purchase_orders" => match s("order") {
                Some(key) => Ok((find(st, ctx, &key).await?.to_json(), None)),
                None => {
                    let status = s("status");
                    let list: Vec<Value> = load_all(st, ctx)
                        .await?
                        .iter()
                        .filter(|p| status.as_deref().is_none_or(|x| p.status == x))
                        .take(50)
                        .map(Po::summary)
                        .collect();
                    Ok((json!({ "purchase_orders": list }), None))
                }
            },
            "create_purchase_order" => {
                let mut fields = input.clone();
                if fields["issue_date"].as_str().is_none_or(str::is_empty) {
                    fields["issue_date"] = json!(invoices::today().to_string());
                }
                let mut po_in: PoInput = serde_json::from_value(fields)
                    .map_err(|e| AppError::bad_request(format!("Invalid purchase order: {e}")))?;
                crate::custom_fields::check(st, ctx, "purchase_order", None, &mut po_in.custom_fields).await?;
                let po = create_po(st, ctx, po_in).await?;
                let t = po.doc.totals();
                let summary = format!(
                    "Draft {} to {}: {} {}",
                    po.number,
                    po.doc.input.supplier.name,
                    po.doc.input.currency,
                    grouped(t.total)
                );
                Ok((po.to_json(), card(summary, po.id)))
            }
            "send_purchase_order" => {
                let po = find(st, ctx, &s("order").unwrap_or_default()).await?;
                let to =
                    input["to"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
                let req = SendIn { to: to.unwrap_or_default(), cc: Vec::new(), message: s("message") };
                let po = send_po(st, ctx, po.id, req).await?;
                let summary = format!("Sent {} to {}", po.number, po.doc.sent_to.join(", "));
                Ok((po.summary(), card(summary, po.id)))
            }
            "list_expense_approvals" => Ok((queue(st, ctx).await?, None)),
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn line(qty: &str, price: &str, cat: &str) -> PoLine {
        PoLine {
            description: "Paper".into(),
            quantity: d(qty),
            unit_price: d(price),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    fn order(lines: Vec<PoLine>) -> Po {
        Po {
            id: Uuid::nil(),
            number: "PO-00001".into(),
            status: "sent".into(),
            expense_id: None,
            doc: PoDoc {
                input: PoInput {
                    supplier: Supplier { name: "Gulf Paper".into(), country: "AE".into(), ..Default::default() },
                    issue_date: "2026-12-01".into(),
                    lines,
                    ..Default::default()
                },
                ..Default::default()
            },
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn status_transitions() {
        assert!(allowed("draft", "edit") && allowed("draft", "send") && allowed("draft", "delete"));
        assert!(!allowed("draft", "receive") && !allowed("draft", "bill"));
        assert!(allowed("sent", "receive") && allowed("sent", "bill") && allowed("sent", "cancel"));
        assert!(!allowed("sent", "edit") && !allowed("sent", "delete"));
        assert!(allowed("partially_received", "receive") && !allowed("partially_received", "cancel"));
        assert!(allowed("received", "bill") && !allowed("received", "receive"));
        for a in ["edit", "send", "receive", "bill", "cancel", "delete"] {
            assert!(!allowed("billed", a), "billed orders are final: {a}");
        }
        assert!(allowed("cancelled", "delete") && !allowed("cancelled", "bill"));

        let mut po = order(vec![line("10", "2", "S"), line("1", "100", "Z")]);
        assert_eq!(po.doc.receipt_status(), "sent");
        po.doc.input.lines[0].received = d("4");
        assert_eq!(po.doc.receipt_status(), "partially_received");
        po.doc.input.lines[0].received = d("10");
        po.doc.input.lines[1].received = d("1");
        assert_eq!(po.doc.receipt_status(), "received");
    }

    #[test]
    fn totals_and_bill() {
        let mut po = order(vec![line("10", "2.50", "S"), line("1", "100", "Z")]);
        let t = po.doc.totals();
        assert_eq!((t.net, t.vat, t.total), (d("125.00"), d("1.25"), d("126.25")));
        let bill = |po: &Po| {
            let mut e = bill_data(po, &[], "2026-12-05".into());
            e.normalize();
            e
        };
        let lines = |e: &ExpenseData| -> Vec<(String, Decimal, Decimal)> {
            e.lines.iter().map(|l| (l.treatment.clone(), l.net_amount, l.vat_amount)).collect()
        };
        let row = |t: &str, net: &str, vat: &str| (t.to_string(), d(net), d(vat));
        // Nothing received: the bill is the full order, a line per order line in its own box (no collapse).
        let e = bill(&po);
        assert_eq!((e.net_amount, e.vat_amount), (d("125.00"), d("1.25")));
        assert_eq!(lines(&e), [row("standard", "25.00", "1.25"), row("zero", "100.00", "0")]);
        assert!(e.description.starts_with("PO-00001: "));
        assert!(e.validate().is_ok());
        // Partly received: the bill covers what arrived; one line is the purchase itself.
        po.doc.input.lines[0].received = d("4");
        let e = bill(&po);
        assert_eq!((e.net_amount, e.vat_amount, e.lines.len()), (d("10.00"), d("0.50"), 0));
        // A foreign supplier: reverse charge, VAT self-assessed at 5%.
        po.doc.input.supplier.country = "DE".into();
        let e = bill(&po);
        assert_eq!((e.treatment.as_str(), e.vat_amount), ("reverse_charge", d("0.50")));
        assert!(e.validate().is_ok());
        // Only on what would be standard rated here: the zero-rated line stays zero rated, without VAT.
        po.doc.input.lines[0].received = Decimal::ZERO;
        let e = bill(&po);
        assert_eq!(lines(&e), [row("reverse_charge", "25.00", "1.25"), row("zero", "100.00", "0")]);
        // VAT is rounded per category, as on the PDF: 2 × 1.10 at 5% is 0.11, not 0.06 + 0.06.
        let po = order(vec![line("1", "1.10", "S"), line("1", "1.10", "S")]);
        assert_eq!((po.doc.totals().vat, po.doc.totals().total), (d("0.11"), d("2.31")));
        let e = bill(&po);
        assert_eq!((e.vat_amount, lines(&e)[1].2), (d("0.11"), d("0.05")), "the last line takes the rounding");
    }

    #[test]
    fn approval_rule() {
        let off = ApprovalSettings::default();
        assert!(!needs_approval(&off, Role::Accountant, d("10")));
        let on = ApprovalSettings { enabled: true, threshold_aed: Some(d("5000")) };
        assert!(needs_approval(&on, Role::Accountant, d("10")), "accountants always need approval");
        assert!(!needs_approval(&on, Role::Admin, d("5000")));
        assert!(needs_approval(&on, Role::Admin, d("5000.01")));
        assert!(!needs_approval(&on, Role::Owner, d("1000000")));
        let no_threshold = ApprovalSettings { enabled: true, threshold_aed: None };
        assert!(!needs_approval(&no_threshold, Role::Admin, d("1000000")));
    }

    #[test]
    fn email_is_bilingual_and_grouped() {
        let po = order(vec![line("1000", "1234.5", "S")]);
        let (subject, body) = compose("Falcon Trading", &po, Some("Urgent"));
        assert!(subject.contains("PO-00001") && subject.contains("أمر شراء"));
        assert!(body.starts_with("Urgent"));
        assert!(body.contains("AED 1,234,500.00") && body.contains("Total: AED 1,296,225.00"), "{body}");
    }
}
