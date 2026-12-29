//! Sales: quotes, recurring invoices, emailing documents to customers with share links, and
//! automatic payment reminders.
//!
//! Share links: the customer-facing snapshot of a document is encrypted with a fresh 256-bit key
//! (AES-256-GCM, which the customer's browser decrypts with WebCrypto). The key travels only in the
//! link's URL fragment (`/s/{id}#{key}`, which browsers never send to servers) and, sealed with the
//! company key like every business record, in `shares.key_enc`, so members and automation can send
//! the same link again. The public endpoint serves ciphertext only.
//!
//! Automation (recurring runs, payment reminders) needs the company key, so it runs in `automate()`
//! when a member opens the app or an API token calls it.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use base64::Engine;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, Month, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::auth::ReqMeta;
use crate::calc::{self, Totals};
use crate::company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc};
use crate::customers::{self, Customer};
use crate::error::{AppError, AppResult};
use crate::expenses::ExpenseData;
use crate::invoices::{self, Attribute, InvoiceInput, Stored};
use crate::ledger::JournalData;
use crate::mail::Outgoing;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, pdf, rfc3339};

const SHARE_DAYS: i64 = 90;
const MAX_RECIPIENTS: usize = 10;
/// At most this many runs of one schedule are caught up per call.
const CATCH_UP_LIMIT: usize = 36;
const FREQUENCIES: [&str; 4] = ["weekly", "monthly", "quarterly", "yearly"];
const QUOTE_STATUSES: [&str; 4] = ["draft", "sent", "accepted", "declined"];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "quotes.data",
        aad: "quotes",
        select: "SELECT id, data FROM quotes WHERE company_id = $1",
        update: "UPDATE quotes SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "recurring.data",
        aad: "recurring",
        select: "SELECT id, data FROM recurring WHERE company_id = $1",
        update: "UPDATE recurring SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "recurring_runs.plan_enc",
        aad: "recurring_runs",
        select: "SELECT invoice_id AS id, plan_enc AS data FROM recurring_runs WHERE plan_enc IS NOT NULL \
                 AND recurring_id IN (SELECT id FROM recurring WHERE company_id = $1)",
        update: "UPDATE recurring_runs SET plan_enc = $2 WHERE invoice_id = $1",
    },
    Rotated {
        column: "sales_emails.data",
        aad: "sales_emails",
        select: "SELECT id, data FROM sales_emails WHERE company_id = $1",
        update: "UPDATE sales_emails SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "shares.key_enc",
        aad: "shares-key",
        select: "SELECT id, key_enc AS data FROM shares WHERE company_id = $1",
        update: "UPDATE shares SET key_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "sales_settings.data",
        aad: "sales_settings",
        select: "SELECT company_id AS id, data FROM sales_settings WHERE company_id = $1",
        update: "UPDATE sales_settings SET data = $2 WHERE company_id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/quotes", get(list_quotes).post(create_quote))
        .route("/api/companies/{cid}/quotes/{id}", get(read_quote).put(update_quote))
        .route("/api/companies/{cid}/quotes/{id}/status", post(set_quote_status))
        .route("/api/companies/{cid}/quotes/{id}/convert", post(convert_quote))
        .route("/api/companies/{cid}/quotes/{id}/order", post(convert_quote_to_order))
        .route("/api/companies/{cid}/quotes/{id}/sales", get(quote_card))
        .route("/api/companies/{cid}/quotes/{id}/share", post(share_quote))
        .route("/api/companies/{cid}/quotes/{id}/email", post(email_quote))
        .route("/api/companies/{cid}/quotes/{id}/pdf", get(quote_pdf))
        .route("/api/companies/{cid}/invoices/{id}/sales", get(invoice_card))
        .route("/api/companies/{cid}/invoices/{id}/share", post(share_invoice))
        .route("/api/companies/{cid}/invoices/{id}/email", post(email_invoice))
        .route("/api/companies/{cid}/invoices/{id}/pdf", get(invoice_pdf))
        .route("/api/companies/{cid}/shares/{id}", delete(revoke_share))
        .route("/api/companies/{cid}/recurring", get(list_recurring).post(create_recurring))
        .route(
            "/api/companies/{cid}/recurring/{id}",
            get(read_recurring).put(update_recurring).delete(delete_recurring),
        )
        .route("/api/companies/{cid}/recurring/{id}/pause", post(pause_recurring))
        .route("/api/companies/{cid}/sales/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/invoices/{id}/whatsapp", post(whatsapp_invoice))
        .route("/api/companies/{cid}/quotes/{id}/whatsapp", post(whatsapp_quote))
        .route("/api/companies/{cid}/invoices/{id}/reminders", axum::routing::put(pause_reminders))
}

pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/share/{id}", get(public_share))
}

pub(crate) fn now() -> String {
    rfc3339(OffsetDateTime::now_utc())
}

pub(crate) fn email_off() -> AppError {
    AppError::conflict("email_disabled", "No SMTP server is configured for this company or this server")
}

// ---------------------------------------------------------------------------
// Quotes
// ---------------------------------------------------------------------------

/// The encrypted document in `quotes.data`. `input.kind` is always "invoice" so the invoice rules
/// validate the lines; `input.due_date` is the date the quote is valid until.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct QuoteDoc {
    #[serde(flatten)]
    input: InvoiceInput,
    /// Buyer frozen when the quote is first sent.
    customer: Option<Customer>,
    created_by: Option<Uuid>,
    sent_at: Option<String>,
    accepted_at: Option<String>,
    declined_at: Option<String>,
    converted_at: Option<String>,
}

pub(crate) struct Quote {
    pub(crate) id: Uuid,
    number: String,
    status: String,
    invoice_id: Option<Uuid>,
    doc: QuoteDoc,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl Quote {
    fn totals(&self) -> Totals {
        let i = &self.doc.input;
        let fx = if i.currency == "AED" { Decimal::ONE } else { i.exchange_rate.unwrap_or(Decimal::ONE) };
        calc::compute(&i.lines, &[], fx)
    }

    /// `sent` quotes past their validity date read as `expired`.
    fn state(&self, today: Date) -> String {
        let lapsed = self.doc.input.due_date.as_deref().and_then(v::parse_date).is_some_and(|d| d < today);
        if self.status == "sent" && lapsed { "expired".into() } else { self.status.clone() }
    }

    /// Same shape as an invoice, so the document view renders both.
    fn to_json(&self, live: Option<&Customer>, today: Date) -> Value {
        let mut out = serde_json::to_value(&self.doc).expect("quote serialises");
        let o = out.as_object_mut().expect("quote is an object");
        o.remove("created_by");
        o.insert("id".into(), json!(self.id));
        o.insert("kind".into(), json!("quote"));
        o.insert("status".into(), json!(self.state(today)));
        o.insert("number".into(), json!(self.number));
        o.insert("invoice_id".into(), json!(self.invoice_id));
        if self.doc.customer.is_none() {
            o.insert("customer".into(), json!(live));
        }
        o.insert("totals".into(), crate::words::with_words(json!(self.totals()), &self.doc.input.currency));
        o.insert("payments".into(), json!([]));
        o.insert("einvoice".into(), json!({ "status": "not_sent" }));
        o.insert("created_at".into(), json!(rfc3339(self.created_at)));
        o.insert("updated_at".into(), json!(rfc3339(self.updated_at)));
        out
    }

    fn summary(&self, customer: &str, today: Date) -> Value {
        let t = self.totals();
        json!({
            "id": self.id, "number": self.number, "status": self.state(today), "issue_date": self.doc.input.issue_date,
            "valid_until": self.doc.input.due_date, "currency": self.doc.input.currency, "customer_name": customer,
            "total": t.tax_inclusive, "total_aed": t.tax_inclusive_aed, "invoice_id": self.invoice_id,
        })
    }

    fn customer_name<'a>(&'a self, customers: &'a HashMap<Uuid, Customer>) -> &'a str {
        self.doc
            .customer
            .as_ref()
            .or_else(|| self.doc.input.customer_id.and_then(|id| customers.get(&id)))
            .map(|c| c.data.name.as_str())
            .unwrap_or("")
    }
}

fn decode_quote(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Quote> {
    let id: Uuid = r.get("id");
    Ok(Quote {
        id,
        number: r.get("number"),
        status: r.get("status"),
        invoice_id: r.get("invoice_id"),
        doc: open_doc(&ctx.dek, "quotes", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

async fn load_quote(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Quote> {
    let r = sqlx::query(
        "SELECT id, number, status, invoice_id, data, created_at, updated_at FROM quotes WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_quote(ctx, &r)
}

/// How many open quotes and running recurring invoices name this customer.
pub(crate) async fn open_with(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<usize> {
    let open = |q: &&Quote| ["draft", "sent", "accepted"].contains(&q.status.as_str());
    let quotes = load_quotes(st, ctx).await?;
    let quotes = quotes.iter().filter(open).filter(|q| q.doc.input.customer_id == Some(customer)).count();
    let recurring = load_recurring(st, ctx, None, "invoice").await?;
    let running = |r: &&RecurringRow| !r.paused && r.next_run.is_some();
    Ok(quotes + recurring.iter().filter(running).filter(|r| r.data.template.customer_id == Some(customer)).count())
}

async fn load_quotes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Quote>> {
    let rows = sqlx::query(
        "SELECT id, number, status, invoice_id, data, created_at, updated_at FROM quotes WHERE company_id = $1 \
         ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode_quote(ctx, r)).collect()
}

/// A customer's quotes as CRM timeline events: created, sent and accepted.
pub(crate) async fn quote_events(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    for q in load_quotes(st, ctx).await?.iter().filter(|q| q.doc.input.customer_id == Some(customer)) {
        let t = q.totals();
        let base = json!({ "title": q.number, "id": q.id, "amount": t.tax_inclusive, "currency": q.doc.input.currency,
                           "link": format!("/c/{}/quotes/{}", ctx.id, q.id) });
        let at = [
            ("quote_created", Some(rfc3339(q.created_at))),
            ("quote_sent", q.doc.sent_at.clone()),
            ("quote_accepted", q.doc.accepted_at.clone()),
        ];
        for (kind, when) in at {
            if let Some(when) = when {
                let mut e = base.clone();
                e["type"] = json!(kind);
                e["at"] = json!(when);
                out.push(e);
            }
        }
    }
    Ok(out)
}

/// An issued invoice or credit note (or a draft) as its PDF copy.
pub(crate) async fn invoice_pdf_bytes(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<Vec<u8>> {
    render_pdf(invoice_print(st, ctx, s).await?).await
}

/// Saves `q` over the version it was read from (`updated_at`): a conversion, a customer's answer or another
/// save meanwhile wins (`409 quote_changed`).
async fn save_quote(st: &AppState, ctx: &CompanyCtx, q: &mut Quote, moved: bool) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    // A quote saved for another customer leaves every other customer's portal in this transaction, so
    // their open pages cannot answer it before those portals are rebuilt (portal rows are locked first,
    // as `portal::public_answer` does).
    let previous: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE portals SET open_quotes = (SELECT COALESCE(jsonb_agg(e), '[]'::jsonb) \
         FROM jsonb_array_elements(open_quotes) e WHERE e->>'id' <> $2) \
         WHERE company_id = $1 AND customer_id IS DISTINCT FROM $3 \
         AND open_quotes @> jsonb_build_array(jsonb_build_object('id', $2::text)) RETURNING customer_id",
    )
    .bind(ctx.id)
    .bind(q.id.to_string())
    .bind(q.doc.input.customer_id)
    .fetch_all(&mut *tx)
    .await?;
    let saved: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE quotes SET status = $3, invoice_id = $4, data = $5, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(q.id)
    .bind(ctx.id)
    .bind(&q.status)
    .bind(q.invoice_id)
    .bind(seal_doc(&ctx.dek, "quotes", q.id, &q.doc))
    .bind(q.updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    q.updated_at = saved.ok_or_else(changed_quote)?;
    if moved {
        sqlx::query(
            "UPDATE shares SET revoked_at = now() WHERE company_id = $1 AND doc_id = $2 \
             AND doc_kind IN ('quote', 'proforma') AND revoked_at IS NULL",
        )
        .bind(ctx.id)
        .bind(q.id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    for c in previous.into_iter().map(Some).chain([q.doc.input.customer_id]) {
        crate::portal::touch(st, ctx, c).await;
    }
    refresh_share(st, ctx, DocKind::Quote, q.id).await;
    Ok(())
}

fn changed_quote() -> AppError {
    AppError::conflict("quote_changed", "This quote changed meanwhile; reload it and try again")
}

/// `409` when the quote is no longer the one a page showed (`v::check_seen`).
fn check_quote(seen: Option<OffsetDateTime>, q: &Quote) -> AppResult<()> {
    v::check_seen(seen, q.updated_at).map_err(|_| changed_quote())
}

/// Quote lines follow the invoice rules; the quote itself is never a tax document.
async fn checked_quote_input(st: &AppState, ctx: &CompanyCtx, mut input: InvoiceInput) -> AppResult<InvoiceInput> {
    input.kind = "invoice".into();
    input.credit_note = None;
    // What only an invoice carries: its document-level discounts and charges, its e-invoice's attachments, why it keeps
    // another date.
    (input.adjustments, input.attachments, input.embed_pdf, input.issue_date_reason) =
        (Vec::new(), Vec::new(), false, None);
    invoices::normalize(&mut input);
    // A quote holds retention terms (B151); the invoice made from it withholds. No certificate before an order.
    input.lines.retain(|l| !l.retention);
    input.certificate = None;
    invoices::validate(&input)?;
    customers::of_document(&st.db, ctx, input.customer_id.unwrap()).await?;
    Ok(input)
}

pub async fn insert_quote(st: &AppState, ctx: &CompanyCtx, input: InvoiceInput) -> AppResult<Value> {
    let (q, tx) = insert_quote_tx(st, ctx, input).await?;
    tx.commit().await?;
    quote_inserted(st, ctx, &q).await;
    quote_json(st, ctx, &q).await
}

/// Keep the number, draft and any source link in one transaction.
pub(crate) async fn insert_quote_tx(
    st: &AppState,
    ctx: &CompanyCtx,
    input: InvoiceInput,
) -> AppResult<(Quote, crate::db::Tx)> {
    ctx.require(Role::Accountant)?;
    let mut input = checked_quote_input(st, ctx, input).await?;
    crate::custom_fields::check(st, ctx, "quote", None, &mut input.custom_fields).await?;
    let id = Uuid::now_v7();
    let doc = QuoteDoc { input, created_by: Some(ctx.auth.user_id), ..Default::default() };
    let mut tx = ctx.begin(&st.db).await?;
    let seq: i64 =
        sqlx::query_scalar("UPDATE companies SET quote_seq = quote_seq + 1 WHERE id = $1 RETURNING quote_seq")
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let number = format!("QUO-{seq:05}");
    let r = sqlx::query(
        "INSERT INTO quotes (id, company_id, number, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&number)
    .bind(seal_doc(&ctx.dek, "quotes", id, &doc))
    .fetch_one(&mut *tx)
    .await?;
    let q = Quote {
        id,
        number,
        status: "draft".into(),
        invoice_id: None,
        doc,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    };
    Ok((q, tx))
}

pub(crate) async fn quote_inserted(st: &AppState, ctx: &CompanyCtx, q: &Quote) {
    ctx.audit(&st.db, "quote.created", json!({ "quote_id": q.id, "number": q.number })).await;
    let data = json!({ "object": "quote", "id": q.id, "number": q.number, "status": "draft" });
    crate::webhooks::emit(st, ctx.id, "quote.created", data).await;
}

async fn quote_json(st: &AppState, ctx: &CompanyCtx, q: &Quote) -> AppResult<Value> {
    let live = match (&q.doc.customer, q.doc.input.customer_id) {
        (None, Some(c)) => customers::load(&st.db, ctx, c).await.ok(),
        _ => None,
    };
    let mut out = q.to_json(live.as_ref(), invoices::today());
    out["sales_order"] = json!(crate::orders::of_quote(st, ctx, q.id).await?);
    Ok(out)
}

async fn list_quotes(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let (all, customers, today) =
        (load_quotes(&st, &ctx).await?, invoices::customer_map(&st, &ctx).await?, invoices::today());
    Ok(Json(all.iter().map(|q| q.summary(q.customer_name(&customers), today)).collect()))
}

async fn create_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(input): Input<InvoiceInput>,
) -> AppResult<Response> {
    Ok((StatusCode::CREATED, Json(insert_quote(&st, &ctx, input).await?)).into_response())
}

async fn read_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let q = load_quote(&st, &ctx, id).await?;
    Ok(Json(quote_json(&st, &ctx, &q).await?))
}

async fn update_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(edit): Input<invoices::DraftEdit>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut q = load_quote(&st, &ctx, id).await?;
    check_quote(v::version(&edit.updated_at)?, &q)?;
    if !["draft", "sent"].contains(&q.status.as_str()) {
        return Err(AppError::conflict("conflict", "Accepted, declined and converted quotes cannot be edited"));
    }
    let input = checked_quote_input(&st, &ctx, edit.input).await?;
    let moved = q.doc.input.customer_id != input.customer_id;
    q.doc.input = input;
    let changed = crate::custom_fields::check(&st, &ctx, "quote", Some(id), &mut q.doc.input.custom_fields).await?;
    q.doc.customer = None; // re-frozen on the next send
    save_quote(&st, &ctx, &mut q, moved).await?;
    ctx.audit(&st.db, "quote.updated", json!({ "quote_id": id })).await;
    crate::rules::emit(&st, ctx.id, "quote", id, "updated", &changed, &[]).await;
    Ok(Json(quote_json(&st, &ctx, &q).await?))
}

#[derive(Deserialize)]
struct StatusIn {
    status: String,
}

async fn freeze_customer(st: &AppState, ctx: &CompanyCtx, q: &mut Quote) {
    if q.doc.customer.is_none() {
        if let Some(c) = q.doc.input.customer_id {
            q.doc.customer = customers::load(&st.db, ctx, c).await.ok();
        }
    }
}

async fn set_quote_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Edit(req, seen): v::Edit<StatusIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    if !QUOTE_STATUSES.contains(&req.status.as_str()) {
        return Err(AppError::field("status", "invalid"));
    }
    let mut q = load_quote(&st, &ctx, id).await?;
    check_quote(seen, &q)?;
    if q.status == "converted" {
        return Err(AppError::conflict("conflict", "A converted quote cannot change"));
    }
    match req.status.as_str() {
        "sent" => {
            q.doc.sent_at.get_or_insert_with(now);
            freeze_customer(&st, &ctx, &mut q).await;
        }
        "accepted" => q.doc.accepted_at = Some(now()),
        "declined" => q.doc.declined_at = Some(now()),
        _ => {}
    }
    let accepted = req.status == "accepted" && q.status != "accepted";
    q.status = req.status;
    save_quote(&st, &ctx, &mut q, false).await?;
    ctx.audit(&st.db, "quote.status", json!({ "quote_id": id, "status": q.status })).await;
    if accepted {
        crate::rules::emit(&st, ctx.id, "quote", id, "accepted", &[], &[]).await;
    }
    Ok(Json(quote_json(&st, &ctx, &q).await?))
}

/// Marks an open quote converted and makes its invoice draft or (`order`) its sales order in the same write
/// over the version read: two clicks never make two documents, and nothing is left half done. Returns the
/// quote and the new document's id.
async fn take_quote(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    order: bool,
    req: &ConvertIn,
) -> AppResult<(Quote, Uuid)> {
    ctx.require(Role::Accountant)?;
    let mut q = load_quote(st, ctx, id).await?;
    check_quote(v::version(&req.updated_at)?, &q)?;
    if !["draft", "sent", "accepted"].contains(&q.status.as_str()) {
        return Err(AppError::conflict("conflict", "Only open quotes can be converted"));
    }
    let mut input = q.doc.input.clone();
    input.issue_date = invoices::today().to_string();
    input.due_date = None; // payment terms apply when the invoice is issued; an order's delivery date is new
    let supply = input.supply_date.as_deref().and_then(v::parse_date).unwrap_or_else(invoices::today);
    crate::fx::warm(st, ctx, &input.currency, [supply]).await;
    let mut tx = ctx.begin(&st.db).await?;
    let made = if order {
        crate::orders::insert_in(st, ctx, &mut tx, input, Some(q.id)).await?
    } else {
        invoices::insert_generated(st, ctx, &mut tx, input, Some(&q.doc.input.issue_date)).await?
    };
    crate::crm::hold_deal_of(&mut tx, ctx, id, req.another).await?;
    q.status = "converted".into();
    q.invoice_id = (!order).then_some(made);
    q.doc.converted_at = Some(now());
    let saved: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE quotes SET status = $3, invoice_id = $4, data = $5, \
         updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND updated_at = $6 AND status IN ('draft', 'sent', 'accepted') \
         RETURNING updated_at",
    )
    .bind(q.id)
    .bind(ctx.id)
    .bind(&q.status)
    .bind(q.invoice_id)
    .bind(seal_doc(&ctx.dek, "quotes", q.id, &q.doc))
    .bind(q.updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    q.updated_at = saved.ok_or_else(changed_quote)?;
    tx.commit().await?;
    crate::portal::touch(st, ctx, q.doc.input.customer_id).await;
    let target = if order { json!({ "sales_order_id": made }) } else { json!({ "invoice_id": made }) };
    let mut details = json!({ "quote_id": id });
    details.as_object_mut().expect("object").extend(target.as_object().expect("object").clone());
    ctx.audit(&st.db, "quote.converted", details.clone()).await;
    let mut data = json!({ "object": "quote", "id": id, "number": q.number, "status": "converted" });
    data.as_object_mut().expect("object").extend(target.as_object().expect("object").clone());
    crate::webhooks::emit(st, ctx.id, "quote.converted", data).await;
    Ok((q, made))
}

/// Turns a quote into an invoice draft (issue date today) and links the two.
pub async fn convert(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: &ConvertIn) -> AppResult<(Value, Stored)> {
    let (q, inv) = take_quote(st, ctx, id, false, req).await?;
    let inv = invoices::load(st, ctx, inv).await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv.id, "kind": inv.kind })).await;
    Ok((quote_json(st, ctx, &q).await?, inv))
}

/// Turns a quote into a draft sales order (docs/SALES-ORDERS.md); returns the quote and the order's id.
pub async fn convert_to_order(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: &ConvertIn) -> AppResult<(Value, Uuid)> {
    let (q, order) = take_quote(st, ctx, id, true, req).await?;
    crate::orders::created(st, ctx, order).await;
    Ok((quote_json(st, ctx, &q).await?, order))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ConvertIn {
    /// The user confirmed a further document for a deal that has an invoice or a sales order already
    /// (`crm::hold_deal_of`).
    pub another: bool,
    /// `updated_at` of the quote the page showed.
    pub updated_at: Option<String>,
}

async fn convert_quote_to_order(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(req): v::InputOr<ConvertIn>,
) -> AppResult<Json<Value>> {
    let (quote, order) = convert_to_order(&st, &ctx, id, &req).await?;
    Ok(Json(json!({ "quote": quote, "order_id": order })))
}

async fn convert_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(req): v::InputOr<ConvertIn>,
) -> AppResult<Json<Value>> {
    let (quote, inv) = convert(&st, &ctx, id, &req).await?;
    Ok(Json(json!({ "quote": quote, "invoice_id": inv.id })))
}

// ---------------------------------------------------------------------------
// Documents as the customer sees them
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DocKind {
    Invoice,
    Quote,
    /// A sales order (`orders.rs`).
    Order,
    /// A delivery note (`orders.rs`): no prices.
    Delivery,
}

impl DocKind {
    fn as_str(self) -> &'static str {
        match self {
            DocKind::Invoice => "invoice",
            DocKind::Quote => "quote",
            DocKind::Order => "sales_order",
            DocKind::Delivery => "delivery_note",
        }
    }
}

/// What sharing and emailing need from an issued invoice, a quote, an order or a delivery note.
pub(crate) struct DocView {
    pub(crate) kind: DocKind,
    pub(crate) id: Uuid,
    pub(crate) number: String,
    pub(crate) json: Value,
    pub(crate) seller: CompanyProfile,
    pub(crate) customer_email: Option<String>,
    pub(crate) currency: String,
    pub(crate) total: Decimal,
    /// Balance still due (invoices).
    pub(crate) balance: Option<Decimal>,
    /// Due date (invoices), valid-until date (quotes), deliver-by date (orders) or delivery date (notes).
    pub(crate) date: Option<String>,
    pub(crate) pay_url: Option<String>,
    pub(crate) xml: Option<String>,
    pub(crate) print: pdf::Doc,
    /// An invoice's credit note: it asks for nothing.
    pub(crate) credit: bool,
    /// `updated_at` of the document.
    pub(crate) version: OffsetDateTime,
    /// What a quote or an order says: it was sent only while it still says the same (`edited_while_sending`).
    pub(crate) terms: Value,
}

/// An edit saved while the letter was on its way: what left is not what is recorded, so nothing is marked as sent.
pub(crate) fn edited_while_sending() -> AppError {
    AppError::conflict(
        "edited_while_sending",
        "This document was edited while it was being sent: the letter has the version before the edit. Send it again",
    )
}

/// The supplier of a self-billed invoice in the seller's place (our brand colour: we produce the document).
fn supplier_as_seller(c: &customers::CustomerData, us: &CompanyProfile) -> CompanyProfile {
    CompanyProfile {
        legal_name: c.legal_name().to_string(),
        legal_name_ar: c.legal_name_ar.clone(),
        trn: c.trn.clone(),
        tin: c.tin.clone(),
        address: c.address.clone(),
        phone: c.phone.clone(),
        email: c.email.clone(),
        brand_color: us.brand_color.clone(),
        invoice_prefix: String::new(),
        credit_note_prefix: String::new(),
        ..Default::default()
    }
}

/// Us as the buyer of a self-billed invoice.
fn us_as_buyer(p: &CompanyProfile) -> Customer {
    Customer {
        id: Uuid::nil(),
        data: customers::CustomerData {
            kind: "business".into(),
            name: p.display_name().to_string(),
            legal_name: Some(p.legal_name.clone()),
            legal_name_ar: p.legal_name_ar.clone(),
            trn: p.trn.clone(),
            tin: p.tin.clone(),
            address: p.address.clone(),
            ..Default::default()
        },
        created_at: String::new(),
        updated_at: String::new(),
    }
}

/// The printable form of an invoice or credit note (drafts too, for the download button).
pub(crate) async fn invoice_print(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<pdf::Doc> {
    let totals = s.doc.totals();
    // An issued document prints what was frozen on issue; a draft, its fields as they are now.
    let fields = if s.issued() || s.kind == "self_billed" {
        s.doc.printed.clone()
    } else {
        let defs = crate::custom_fields::load(st, ctx).await?;
        crate::custom_fields::printed(st, ctx, &defs, "sales", &s.doc.input.custom_fields).await
    };
    let seller = match s.doc.seller.clone() {
        Some(p) => *p,
        None => ctx.profile(&st.db).await?,
    };
    let buyer = match (&s.doc.customer, s.doc.input.customer_id) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(c)) => customers::load(&st.db, ctx, c).await.ok(),
        _ => None,
    };
    let principal = match (&s.doc.principal, s.doc.input.principal_id) {
        (Some(p), _) => Some(Box::new(p.data.clone())),
        (None, Some(p)) => customers::load(&st.db, ctx, p).await.ok().map(|c| Box::new(c.data)),
        _ => None,
    };
    // A self-billed invoice is the supplier's tax invoice that we raise: the supplier heads it, we are billed.
    let (seller, buyer) = match (s.kind.as_str(), buyer) {
        ("self_billed", Some(supplier)) => (supplier_as_seller(&supplier.data, &seller), Some(us_as_buyer(&seller))),
        (_, buyer) => (seller, buyer),
    };
    Ok(pdf::Doc {
        principal,
        kind: s.kind.clone(),
        draft: !s.issued(),
        number: s.number.clone().unwrap_or_default(),
        type_code: s.doc.type_code.clone(),
        input: InvoiceInput {
            supply_date: s.doc.input.supply_date.clone().or_else(|| s.doc.supply_dropped.clone()),
            ..s.doc.input.clone()
        },
        seller,
        pay_url: s
            .doc
            .online_payment
            .as_ref()
            .filter(|o| totals.due > Decimal::ZERO && o.asks(totals.due))
            .map(|o| o.url.clone()),
        totals,
        uuid: s.doc.uuid,
        // A draft is shown as issuing it now would make it.
        simplified: if s.issued() {
            s.doc.b2c
        } else {
            buyer.as_ref().is_some_and(|c| crate::pint_ae::consumer(&s.doc.input, &c.data))
        },
        buyer,
        fields,
        proforma: false,
    })
}

fn quote_doc(q: &Quote, seller: CompanyProfile, buyer: Option<Customer>, fields: Vec<Attribute>) -> pdf::Doc {
    pdf::Doc {
        kind: "quote".into(),
        draft: false,
        number: q.number.clone(),
        type_code: None,
        input: q.doc.input.clone(),
        seller,
        buyer,
        totals: q.totals(),
        pay_url: None,
        uuid: None,
        simplified: false,
        principal: None,
        fields,
        proforma: false,
    }
}

async fn quote_print(st: &AppState, ctx: &CompanyCtx, q: &Quote) -> AppResult<pdf::Doc> {
    let buyer = match (&q.doc.customer, q.doc.input.customer_id) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(c)) => customers::load(&st.db, ctx, c).await.ok(),
        _ => None,
    };
    let defs = crate::custom_fields::load(st, ctx).await?;
    let fields = crate::custom_fields::printed(st, ctx, &defs, "sales", &q.doc.input.custom_fields).await;
    Ok(quote_doc(q, ctx.profile(&st.db).await?, buyer, fields))
}

/// Every quote that left draft, for the customer portal: its customer, id, row and printable form.
pub(crate) async fn portal_quotes(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Uuid, Value, pdf::Doc)>> {
    let (seller, customers, today) =
        (ctx.profile(&st.db).await?, invoices::customer_map(st, ctx).await?, invoices::today());
    let defs = crate::custom_fields::load(st, ctx).await?;
    let mut out = Vec::new();
    for q in load_quotes(st, ctx).await? {
        let Some(c) = q.doc.input.customer_id.filter(|_| q.status != "draft") else { continue };
        let row = json!({
            "id": q.id, "number": q.number, "status": q.state(today), "issue_date": q.doc.input.issue_date,
            "valid_until": q.doc.input.due_date, "currency": q.doc.input.currency, "total": q.totals().tax_inclusive,
            // The page sends it back with an answer: any save since makes the answer ask for a reload.
            "version": rfc3339(q.updated_at),
        });
        let buyer = q.doc.customer.clone().or_else(|| customers.get(&c).cloned());
        let fields = crate::custom_fields::printed(st, ctx, &defs, "sales", &q.doc.input.custom_fields).await;
        out.push((c, q.id, row, quote_doc(&q, seller.clone(), buyer, fields)));
    }
    Ok(out)
}

/// Writes the time of each answer a customer gave in the portal into the encrypted quote (the status
/// changed when they answered, without the key). Returns how many were applied.
pub(crate) async fn apply_portal_answers(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    let rows = sqlx::query(
        "SELECT id, quote_id, decision, created_at FROM portal_answers WHERE company_id = $1 AND applied_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut applied = 0;
    for r in &rows {
        let mut tx = ctx.begin(&st.db).await?;
        let claimed = sqlx::query("UPDATE portal_answers SET applied_at = now() WHERE id = $1 AND applied_at IS NULL")
            .bind(r.get::<Uuid, _>("id"))
            .execute(&mut *tx)
            .await?;
        if claimed.rows_affected() == 0 {
            continue; // applied by a concurrent run
        }
        // Read under the row lock and only the decision time written: a conversion meanwhile keeps its
        // status and invoice.
        let row = sqlx::query(
            "SELECT id, number, status, invoice_id, data, created_at, updated_at FROM quotes \
             WHERE id = $1 AND company_id = $2 FOR UPDATE",
        )
        .bind(r.get::<Uuid, _>("quote_id"))
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        let mut q = decode_quote(ctx, &row)?;
        let at = Some(rfc3339(r.get("created_at")));
        let accepted = r.get::<String, _>("decision") == "accepted";
        if accepted {
            q.doc.accepted_at = at;
        } else {
            q.doc.declined_at = at;
        }
        sqlx::query("UPDATE quotes SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
            .bind(q.id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "quotes", q.id, &q.doc))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if accepted {
            crate::rules::emit(st, ctx.id, "quote", q.id, "accepted", &[], &[]).await;
        }
        applied += 1;
    }
    Ok(applied)
}

/// Renders off the async workers: shaping a long document takes a while.
pub(crate) async fn render_pdf(doc: pdf::Doc) -> AppResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || pdf::render(&doc))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)
}

pub(crate) async fn pdf_response(doc: pdf::Doc) -> AppResult<Response> {
    let filename = crate::io::attachment(&doc.filename());
    let bytes = render_pdf(doc).await?;
    Ok(([(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, filename)], bytes)
        .into_response())
}

async fn invoice_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let s = invoices::load_any(&st, &ctx, id, false).await?;
    pdf_response(invoice_print(&st, &ctx, &s).await?).await
}

/// `?proforma=1`: a quote or order printed as a proforma invoice (B157).
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct PrintQuery {
    proforma: Option<String>,
    /// `updated_at` of the document whose link is made or refreshed.
    updated_at: Option<String>,
}

impl PrintQuery {
    pub(crate) fn proforma(&self) -> bool {
        matches!(self.proforma.as_deref(), Some("1" | "true"))
    }
}

async fn quote_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<PrintQuery>,
) -> AppResult<Response> {
    let proforma = q.proforma();
    let q = load_quote(&st, &ctx, id).await?;
    pdf_response(pdf::Doc { proforma, ..quote_print(&st, &ctx, &q).await? }).await
}

/// What a share link's page shows of a document (`InvoiceDocument.svelte`, `DeliveryDocument.svelte`): nothing else of it
/// leaves the company, so a field added to a document later stays inside until it is listed here.
const SHOWN: &[&str] = &[
    "adjustments",
    "advances",
    "b2c",
    "beneficiary",
    "certificate",
    "credit_note",
    "currency",
    "customer",
    "date",
    "debit_note",
    "deemed",
    "delivery",
    "deposit",
    "due_date",
    "einvoice",
    "exchange_rate",
    "fx_source",
    "issue_date",
    "kind",
    "lines",
    "notes",
    "number",
    "online_payment",
    "order_number",
    "principal",
    "printed",
    "proof",
    "purchase_order",
    "retention_events",
    "status",
    "supply_date",
    "terms",
    "totals",
    "transaction_flags",
    "type_code",
    "uuid",
    "write_offs",
];
const SHOWN_PARTY: &[&str] = &["name", "legal_name", "legal_name_ar", "trn", "tin", "address", "email", "phone"];
const SHOWN_LINE: &[&str] = &[
    "attributes",
    "components",
    "description",
    "discount_percent",
    "exemption_code",
    "gtin",
    "hs_code",
    "item_type",
    "lots",
    "name",
    "origin_country",
    "quantity",
    "rc_goods_type",
    "tax_category",
    "unit_code",
    "unit_price",
];

/// A document as its customer may see it (a share link's snapshot): what the page shows. Left out with everything else:
/// the contact's notes, credit limit and hold, credit checks and their reasons, reminder pauses, accounts and dimensions,
/// custom fields not printed, the payment provider's state and errors, refund handling, e-invoice messages, and a
/// margin-scheme sale's purchase prices and margin VAT (Executive Regulation Art. 29(7): the buyer is shown no VAT).
pub(crate) fn for_customer(mut json: Value) -> Value {
    fn keep(v: &mut Value, keys: &[&str]) {
        match v {
            Value::Object(o) => o.retain(|k, _| keys.contains(&k.as_str())),
            Value::Array(a) => a.iter_mut().for_each(|x| keep(x, keys)),
            _ => {}
        }
    }
    if json["supply_date"].is_null() && json["supply_dropped"].is_string() {
        json["supply_date"] = json["supply_dropped"].take();
    }
    keep(&mut json, SHOWN);
    let o = json.as_object_mut().expect("document is an object");
    for (field, keys) in [
        ("customer", SHOWN_PARTY),
        ("principal", SHOWN_PARTY),
        ("lines", SHOWN_LINE),
        ("write_offs", &["date", "amount"]),
        ("retention_events", &["date", "amount", "kind"]),
        ("online_payment", &["active", "url"]),
        ("einvoice", &["status"]),
    ] {
        if let Some(v) = o.get_mut(field) {
            keep(v, keys);
        }
    }
    if let Some(t) = o.get_mut("totals").and_then(Value::as_object_mut) {
        t.remove("margin_vat");
        t.remove("margin_vat_aed");
        for l in t.get_mut("lines").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut)
        {
            l.remove("margin_vat");
            l.remove("margin_vat_aed");
        }
    }
    json
}

/// The company as the page of its document shows it, `kind` a link's snapshot kind: never its owner's identity document,
/// Corporate Tax number, tax agent or settings, nor its bank where nothing is paid (a delivery note, a deemed supply).
fn seller_shown(kind: &str, doc: &Value, mut seller: Value) -> Value {
    let priced = kind != "delivery_note";
    let deemed = doc["transaction_flags"].as_str().is_some_and(|f| f.as_bytes().get(1) == Some(&b'1'));
    if let Some(o) = seller.as_object_mut() {
        o.retain(|k, _| match k.as_str() {
            "legal_name" | "legal_name_ar" | "trade_name" | "address" | "trn" | "phone" | "email" | "brand_color" => {
                true
            }
            "vat_registered" | "dirham_sign" | "amount_in_words" | "invoice_footer" => priced,
            "bank" => priced && !deemed,
            _ => false,
        });
    }
    seller
}

async fn load_doc(st: &AppState, ctx: &CompanyCtx, kind: DocKind, id: Uuid) -> AppResult<DocView> {
    match kind {
        DocKind::Invoice => {
            let s = invoices::load(st, ctx, id).await?;
            if !s.issued() {
                return Err(AppError::conflict("not_issued", "Issue the document before sending or sharing it"));
            }
            let t = s.doc.totals();
            let number = s.number.clone().unwrap_or_default();
            let print = invoice_print(st, ctx, &s).await?;
            Ok(DocView {
                kind,
                id,
                // Consumers, unelected exclusions and, before the go-live, any document can be issued without what
                // its XML needs.
                xml: if s.doc.b2c || s.doc.excluded().is_some() || crate::pint_ae::incomplete(&s.doc) {
                    None
                } else {
                    Some(crate::einvoices::xml(st, ctx, &s).await?)
                },
                number,
                json: {
                    let mut j = for_customer(s.to_json(None));
                    if print.pay_url.is_none() {
                        j["online_payment"] = Value::Null;
                    }
                    j
                },
                seller: print.seller.clone(),
                customer_email: s.doc.customer.as_ref().and_then(|c| c.data.email.clone()),
                currency: s.doc.input.currency.clone(),
                total: t.tax_inclusive,
                balance: (s.kind == "invoice").then_some(t.due),
                // When what is still asked for fell due: released retention from its release.
                date: s.doc.due_on(t.due, invoices::today()).map(|d| d.to_string()),
                pay_url: print.pay_url.clone(),
                print,
                credit: s.kind == "credit_note",
                version: s.updated_at,
                terms: Value::Null,
            })
        }
        DocKind::Quote => {
            let q = load_quote(st, ctx, id).await?;
            let print = quote_print(st, ctx, &q).await?;
            let customer = print.buyer.clone();
            Ok(DocView {
                kind,
                id,
                number: q.number.clone(),
                // What its PDF prints of the custom fields, as an issued invoice carries it (`printed`).
                json: {
                    let mut j = for_customer(q.to_json(customer.as_ref(), invoices::today()));
                    j["printed"] = json!(print.fields);
                    j
                },
                seller: print.seller.clone(),
                customer_email: customer.and_then(|c| c.data.email),
                currency: q.doc.input.currency.clone(),
                total: q.totals().tax_inclusive,
                balance: None,
                date: q.doc.input.due_date.clone(),
                pay_url: None,
                xml: None,
                print,
                credit: false,
                version: q.updated_at,
                terms: json!(q.doc.input),
            })
        }
        DocKind::Order | DocKind::Delivery => crate::orders::doc_view(st, ctx, kind, id).await,
    }
}

pub(crate) async fn company_logo(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<String>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT logo_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let Some(enc) = enc else { return Ok(None) };
    let bytes = crypto::decrypt(&ctx.dek, format!("companies-logo:{}", ctx.id).as_bytes(), &enc)?;
    let mime = if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return Ok(None);
    };
    Ok(Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&*bytes))))
}

// ---------------------------------------------------------------------------
// Share links
// ---------------------------------------------------------------------------

/// AES-256-GCM, output `ciphertext || tag`, exactly what WebCrypto's `decrypt` expects.
pub(crate) fn seal_share(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte key"));
    let mut buf = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), &mut buf)
        .expect("AES-GCM sealing of an in-memory buffer");
    buf
}

/// Reverses [`seal_share`]; `None` when it does not open.
fn open_share(key: &[u8; 32], nonce: &[u8], aad: &[u8], mut blob: Vec<u8>) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let n = key.open_in_place(nonce, Aad::from(aad), &mut blob).ok()?.len();
    blob.truncate(n);
    Some(zeroize::Zeroizing::new(blob))
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct ShareOut {
    id: Uuid,
    url: String,
    expires_at: String,
    views: i32,
    last_viewed_at: Option<String>,
    created_at: String,
}

fn share_url(st: &AppState, id: Uuid, key: &[u8; 32]) -> String {
    format!("{}/s/{id}#{}", st.cfg.public_url.trim_end_matches('/'), crypto::b64u(key))
}

/// The document's active link, with a fresh snapshot (same key, new nonce), or a new link. A quote's or order's
/// proforma invoice (B157) has its own (`doc_kind` `proforma`), so sending one never turns the other's link into it.
async fn ensure_share(st: &AppState, ctx: &CompanyCtx, doc: &DocView) -> AppResult<ShareOut> {
    Ok(snapshot_share(st, ctx, doc, true).await?.expect("made when there was none"))
}

/// The live links of a document that changed (a payment, a credit, a quote's new price) show what holds now, until they
/// expire as before. Never fails the change itself: a failed refresh is logged.
pub(crate) async fn refresh_share(st: &AppState, ctx: &CompanyCtx, kind: DocKind, id: Uuid) {
    // Boxed as `portal::touch`: every document save awaits this.
    let run = Box::pin(async {
        let live: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT doc_kind FROM shares WHERE company_id = $1 AND doc_id = $2 AND doc_kind IN ($3, 'proforma') \
             AND revoked_at IS NULL AND expires_at > now()",
        )
        .bind(ctx.id)
        .bind(id)
        .bind(kind.as_str())
        .fetch_all(&st.db)
        .await?;
        for shown in live {
            let mut doc = load_doc(st, ctx, kind, id).await?;
            doc.print.proforma = shown == "proforma";
            snapshot_share(st, ctx, &doc, false).await?;
        }
        AppResult::Ok(())
    });
    if let Err(e) = run.await {
        tracing::warn!("the link of document {id} was not refreshed: {e:?}");
    }
}

/// `ensure_share`; without `new` only the snapshot of a link there is, whose last day stays (`None`: no link).
async fn snapshot_share(st: &AppState, ctx: &CompanyCtx, doc: &DocView, new: bool) -> AppResult<Option<ShareOut>> {
    let kind = if doc.print.proforma { "proforma" } else { doc.kind.as_str() };
    let snapshot = json!({
        "v": 1, "kind": doc.kind.as_str(), "doc": doc.json,
        "seller": seller_shown(doc.kind.as_str(), &doc.json, json!(doc.seller)),
        "logo": company_logo(st, ctx).await?, "pay_url": doc.pay_url, "created_at": now(),
        "proforma": doc.print.proforma,
    });
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(&snapshot).expect("snapshot serialises"));
    let mut tx = ctx.begin(&st.db).await?;
    // A link made from the old customer's copy must commit before a change of customer revokes it.
    if doc.kind == DocKind::Quote {
        let version: Option<OffsetDateTime> =
            sqlx::query_scalar("SELECT updated_at FROM quotes WHERE company_id = $1 AND id = $2 FOR SHARE")
                .bind(ctx.id)
                .bind(doc.id)
                .fetch_optional(&mut *tx)
                .await?;
        if version != Some(doc.version) {
            return Err(changed_quote());
        }
    }
    let existing = sqlx::query(
        "SELECT id, key_enc FROM shares WHERE company_id = $1 AND doc_id = $2 AND doc_kind = $3 AND revoked_at IS NULL \
         AND expires_at > now() ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .bind(doc.id)
    .bind(kind)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_none() && !new {
        return Ok(None);
    }
    let nonce: [u8; 12] = crypto::random_bytes();
    let expires = OffsetDateTime::now_utc() + if new { Duration::days(SHARE_DAYS) } else { Duration::ZERO };
    let (id, key, row) = match existing {
        Some(r) => {
            let id: Uuid = r.get("id");
            let key =
                crypto::decrypt_key(&ctx.dek, format!("shares-key:{id}").as_bytes(), &r.get::<Vec<u8>, _>("key_enc"))?;
            let blob = seal_share(&key, &nonce, format!("share:{id}").as_bytes(), &plain);
            let row = sqlx::query(
                "UPDATE shares SET nonce = $2, blob = $3, expires_at = GREATEST(expires_at, $4), updated_at = now(), \
                 trim_snapshot = false \
                 WHERE id = $1 RETURNING expires_at, views, last_viewed_at, created_at",
            )
            .bind(id)
            .bind(nonce.as_slice())
            .bind(blob)
            .bind(expires)
            .fetch_one(&mut *tx)
            .await?;
            (id, key, row)
        }
        None => {
            let id = Uuid::new_v4();
            let key = crypto::random_key();
            let blob = seal_share(&key, &nonce, format!("share:{id}").as_bytes(), &plain);
            let row = sqlx::query(
                "INSERT INTO shares (id, company_id, doc_kind, doc_id, nonce, blob, key_enc, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING expires_at, views, last_viewed_at, created_at",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(kind)
            .bind(doc.id)
            .bind(nonce.as_slice())
            .bind(blob)
            .bind(crypto::encrypt(&ctx.dek, format!("shares-key:{id}").as_bytes(), key.as_ref()))
            .bind(expires)
            .fetch_one(&mut *tx)
            .await?;
            ctx.audit(&st.db, "share.created", json!({ "share_id": id, "doc_kind": kind, "doc_id": doc.id })).await;
            (id, key, row)
        }
    };
    tx.commit().await?;
    Ok(Some(ShareOut {
        id,
        url: share_url(st, id, &key),
        expires_at: rfc3339(row.get("expires_at")),
        views: row.get("views"),
        last_viewed_at: row.get::<Option<OffsetDateTime>, _>("last_viewed_at").map(rfc3339),
        created_at: rfc3339(row.get("created_at")),
    }))
}

/// Live links whose snapshot was made before it held only what its page shows (`for_customer`, `seller_shown`): the same
/// snapshot, the rest taken out, under the same key. Once per link; until then nobody gets it (`public_share`). One of a
/// quote that has another customer now ends.
async fn trim_shares(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM shares WHERE company_id = $1 AND trim_snapshot AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    // One at a time: each snapshot holds the company's logo.
    for id in ids {
        let row = sqlx::query("SELECT nonce, blob, key_enc, doc_id FROM shares WHERE id = $1 AND trim_snapshot")
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
        let Some(r) = row else { continue };
        let old: Vec<u8> = r.get("nonce");
        let aad = format!("share:{id}");
        let sealed = r.get::<Vec<u8>, _>("key_enc");
        let Ok(key) = crypto::decrypt_key(&ctx.dek, format!("shares-key:{id}").as_bytes(), &sealed) else {
            tracing::warn!("the key of share {id} does not open");
            continue;
        };
        let plain = open_share(&key, &old, aad.as_bytes(), r.get("blob"));
        let Some(mut snapshot) = plain.and_then(|p| serde_json::from_slice::<Value>(&p).ok()) else {
            tracing::warn!("share {id} does not open with its key");
            continue;
        };
        let kind = snapshot["kind"].as_str().unwrap_or_default().to_string();
        // A quote made out to another customer since: the link is the first one's, and would follow the quote from now on.
        if kind == "quote"
            && let Some(first) = snapshot["doc"]["customer_id"].as_str()
            && let Ok(q) = load_quote(st, ctx, r.get("doc_id")).await
            && q.doc.input.customer_id.is_some_and(|now| now.to_string() != first)
        {
            let mut tx = ctx.begin(&st.db).await?;
            sqlx::query("UPDATE shares SET revoked_at = now() WHERE id = $1").bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            continue;
        }
        snapshot["seller"] = seller_shown(&kind, &snapshot["doc"], snapshot["seller"].clone());
        if snapshot["doc"].is_object() {
            snapshot["doc"] = for_customer(snapshot["doc"].take());
        }
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(&snapshot).expect("snapshot serialises"));
        let nonce: [u8; 12] = crypto::random_bytes();
        let mut tx = ctx.begin(&st.db).await?;
        // Refreshed meanwhile, it has another nonce and nothing left to take out.
        sqlx::query("UPDATE shares SET nonce = $2, blob = $3, trim_snapshot = false WHERE id = $1 AND nonce = $4")
            .bind(id)
            .bind(nonce.as_slice())
            .bind(seal_share(&key, &nonce, aad.as_bytes(), &plain))
            .bind(old)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// A new link to a snapshot that is no sales document (a payslip, `kind`), with a key of its own: the link's URL.
pub(crate) async fn new_share(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: &str,
    doc_id: Uuid,
    snapshot: &serde_json::Value,
) -> AppResult<String> {
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(snapshot).expect("snapshot serialises"));
    let (id, key, nonce) = (Uuid::new_v4(), crypto::random_key(), crypto::random_bytes::<12>());
    let blob = seal_share(&key, &nonce, format!("share:{id}").as_bytes(), &plain);
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO shares (id, company_id, doc_kind, doc_id, nonce, blob, key_enc, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(kind)
    .bind(doc_id)
    .bind(nonce.as_slice())
    .bind(blob)
    .bind(crypto::encrypt(&ctx.dek, format!("shares-key:{id}").as_bytes(), key.as_ref()))
    .bind(OffsetDateTime::now_utc() + Duration::days(SHARE_DAYS))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(share_url(st, id, &key))
}

/// The document's live link, or (`proforma`) its proforma invoice's.
async fn current_share(st: &AppState, ctx: &CompanyCtx, doc_id: Uuid, proforma: bool) -> AppResult<Option<ShareOut>> {
    let Some(r) = sqlx::query(
        "SELECT id, key_enc, expires_at, views, last_viewed_at, created_at FROM shares WHERE company_id = $1 \
         AND doc_id = $2 AND (doc_kind = 'proforma') = $3 AND revoked_at IS NULL AND expires_at > now() \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .bind(doc_id)
    .bind(proforma)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = r.get("id");
    let key = crypto::decrypt_key(&ctx.dek, format!("shares-key:{id}").as_bytes(), &r.get::<Vec<u8>, _>("key_enc"))?;
    Ok(Some(ShareOut {
        id,
        url: share_url(st, id, &key),
        expires_at: rfc3339(r.get("expires_at")),
        views: r.get("views"),
        last_viewed_at: r.get::<Option<OffsetDateTime>, _>("last_viewed_at").map(rfc3339),
        created_at: rfc3339(r.get("created_at")),
    }))
}

/// `POST …/share` (`?proforma=1` on a quote or order: its proforma invoice's link, B157).
pub(crate) async fn share(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: DocKind,
    id: Uuid,
    q: &PrintQuery,
) -> AppResult<Json<ShareOut>> {
    ctx.require(Role::Accountant)?;
    if q.proforma() && ![DocKind::Quote, DocKind::Order].contains(&kind) {
        return Err(AppError::field("proforma", "invalid"));
    }
    let mut doc = load_doc(st, ctx, kind, id).await?;
    v::check_seen(v::version(&q.updated_at)?, doc.version)?;
    doc.print.proforma = q.proforma();
    Ok(Json(ensure_share(st, ctx, &doc).await?))
}

async fn share_invoice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PrintQuery>,
) -> AppResult<Json<ShareOut>> {
    share(&st, &ctx, DocKind::Invoice, id, &q).await
}

async fn share_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PrintQuery>,
) -> AppResult<Json<ShareOut>> {
    share(&st, &ctx, DocKind::Quote, id, &q).await
}

async fn revoke_share(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let done =
        sqlx::query("UPDATE shares SET revoked_at = now() WHERE id = $1 AND company_id = $2 AND revoked_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .execute(&st.db)
            .await?
            .rows_affected();
    if done == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "share.revoked", json!({ "share_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Public: the encrypted snapshot behind a share link. Without the key from the URL fragment it is
/// unreadable, so this needs no authentication.
async fn public_share(State(st): State<AppState>, meta: ReqMeta, Path(id): Path<Uuid>) -> AppResult<Response> {
    st.guard.hit(&format!("share:{}", meta.network()), 120, 3600).await?;
    let r =
        sqlx::query("SELECT doc_kind, nonce, blob, expires_at, revoked_at, trim_snapshot FROM shares WHERE id = $1")
            .bind(id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    let expires: OffsetDateTime = r.get("expires_at");
    if r.get::<Option<OffsetDateTime>, _>("revoked_at").is_some() || expires <= OffsetDateTime::now_utc() {
        return Err(AppError::new(StatusCode::GONE, "share_gone", "This link has expired or was revoked"));
    }
    // Its snapshot may hold more than the page shows; only the company's key can take that out (`trim_shares`).
    if r.get("trim_snapshot") {
        let message = "This link is being updated. Try again later or ask the sender to share the document again";
        return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "share_updating", message));
    }
    sqlx::query("UPDATE shares SET views = views + 1, last_viewed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    let body = json!({
        "kind": r.get::<String, _>("doc_kind"),
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")),
        "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
        "expires_at": rfc3339(expires),
    });
    Ok((
        [(header::CACHE_CONTROL, "no-store"), (header::HeaderName::from_static("x-robots-tag"), "noindex")],
        Json(body),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Email to customers
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct SendReq {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Option<String>,
    pub message: Option<String>,
    /// "en", "ar" or "both" (default).
    pub language: Option<String>,
    /// Attach the PINT AE XML of an issued invoice (default true).
    pub attach_xml: Option<bool>,
    /// A quote or order sent as a proforma invoice (B157).
    pub proforma: bool,
    /// `updated_at` of the document the page showed.
    pub updated_at: Option<String>,
}

impl SendReq {
    pub(crate) fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if self.to.len() + self.cc.len() > MAX_RECIPIENTS {
            e.add("to", "too_long");
        }
        for (field, list) in [("to", &self.to), ("cc", &self.cc)] {
            for (i, a) in list.iter().enumerate() {
                if !v::is_email(a) {
                    e.add(format!("{field}.{i}"), "invalid_email");
                }
            }
        }
        e.opt_text("subject", &self.subject, 200);
        e.opt_text("message", &self.message, 4000);
        if self.language.as_deref().is_some_and(|l| !["en", "ar", "both"].contains(&l)) {
            e.add("language", "invalid");
        }
        e.finish()
    }
}

/// One send to a customer (`sales_emails.data`): an email, or a WhatsApp link opened by a member (`to` its phone).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub(crate) struct EmailLog {
    pub(crate) to: Vec<String>,
    pub(crate) cc: Vec<String>,
    pub(crate) subject: String,
    /// "manual", "recurring", "reminder" (per invoice), "dunning" (the letter to the customer), "statement" or
    /// "whatsapp".
    pub(crate) origin: String,
    pub(crate) ok: bool,
    pub(crate) error: Option<String>,
    pub(crate) by: Option<String>,
    pub(crate) share_id: Option<Uuid>,
    pub(crate) attachments: Vec<String>,
    pub(crate) at: String,
}

/// What a customer email says, in English and Arabic.
struct Facts<'a> {
    kind: DocKind,
    company: &'a str,
    number: &'a str,
    currency: &'a str,
    total: Decimal,
    balance: Option<Decimal>,
    date: Option<String>,
    url: &'a str,
    pay_url: Option<&'a str>,
    xml: bool,
    pdf: bool,
    proforma: bool,
    credit: bool,
}

/// `1234567.8` → `1,234,567.80`.
pub(crate) fn grouped(d: Decimal) -> String {
    grouped_at(calc::round2(d), 2)
}

/// Unit prices (Executive Regulation Art. 59(1)(h)) can be smaller than a fils.
/// Show all supported significant decimal places while amounts remain at two.
pub(crate) fn unit_price(d: Decimal) -> String {
    grouped_at(d, d.normalize().scale().clamp(2, 4) as usize)
}

fn grouped_at(d: Decimal, places: usize) -> String {
    let s = format!("{:.*}", places, d.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{out}.{frac}", if d.is_sign_negative() && !d.is_zero() { "-" } else { "" })
}

fn human_date(s: &str) -> String {
    v::parse_date(s)
        .and_then(|d| d.format(time::macros::format_description!("[day padding:none] [month repr:short] [year]")).ok())
        .unwrap_or_else(|| s.to_string())
}

fn compose(f: &Facts, lang: &str, message: Option<&str>) -> (String, String) {
    let (c, n, cur) = (f.company, f.number, f.currency);
    let total = format!("{cur} {}", grouped(f.total));
    let date = f.date.as_deref().map(human_date);
    let balance = f.balance.map(|b| format!("{cur} {}", grouped(b)));

    let subject_en = match f.kind {
        _ if f.proforma => format!("Proforma invoice {n} from {c}"),
        DocKind::Quote => format!("Quotation {n} from {c}"),
        DocKind::Order => format!("Sales order {n} from {c}"),
        DocKind::Delivery => format!("Delivery note {n} from {c}"),
        DocKind::Invoice if f.credit => format!("Credit note {n} from {c}"),
        DocKind::Invoice => format!("Invoice {n} from {c}"),
    };
    let subject_ar = match f.kind {
        _ if f.proforma => format!("فاتورة أولية {n} من {c}"),
        DocKind::Quote => format!("عرض سعر {n} من {c}"),
        DocKind::Order => format!("أمر البيع {n} من {c}"),
        DocKind::Delivery => format!("إشعار التسليم {n} من {c}"),
        DocKind::Invoice if f.credit => format!("إشعار دائن {n} من {c}"),
        DocKind::Invoice => format!("فاتورة {n} من {c}"),
    };

    let mut en = Vec::new();
    let mut ar = Vec::new();
    match f.kind {
        _ if f.proforma => {
            en.push(format!("{c} has sent you proforma invoice {n} for {total}."));
            ar.push(format!("{c} أرسلت إليك فاتورة أولية {n} بقيمة {total}."));
            en.push("It is not a tax invoice.".into());
            ar.push("هذه ليست فاتورة ضريبية.".into());
        }
        DocKind::Quote => {
            en.push(format!("{c} has sent you quotation {n} for {total}."));
            ar.push(format!("أرسلت إليكم {c} عرض السعر {n} بمبلغ {total}."));
            if let Some(d) = &date {
                en.push(format!("It is valid until {d}."));
                ar.push(format!("العرض صالح حتى {d}."));
            }
        }
        DocKind::Order => {
            en.push(format!("{c} confirms your order {n} for {total}."));
            ar.push(format!("تؤكد {c} طلبكم {n} بمبلغ {total}."));
            if let Some(d) = &date {
                en.push(format!("Delivery is planned by {d}."));
                ar.push(format!("التسليم مخطط بحلول {d}."));
            }
        }
        DocKind::Delivery => {
            let d = date.clone().unwrap_or_default();
            en.push(format!("{c} has sent you delivery note {n} for the goods delivered on {d}."));
            ar.push(format!("أرسلت إليكم {c} إشعار التسليم {n} للبضائع المسلّمة في {d}."));
            en.push("It is not a tax invoice; the tax invoice follows.".into());
            ar.push("هذا الإشعار ليس فاتورة ضريبية؛ ستصلكم الفاتورة الضريبية لاحقًا.".into());
        }
        DocKind::Invoice if f.credit => {
            en.push(format!("{c} has issued you credit note {n} for {total}."));
            ar.push(format!("أصدرت لكم {c} الإشعار الدائن {n} بمبلغ {total}."));
            en.push("The amount is credited to your account: this document asks for no payment.".into());
            ar.push("المبلغ مقيَّد لصالحكم في حسابكم: لا يتطلب هذا المستند أي سداد.".into());
        }
        DocKind::Invoice => {
            en.push(format!("{c} has sent you invoice {n} for {total}."));
            ar.push(format!("أرسلت إليكم {c} الفاتورة {n} بمبلغ {total}."));
            if let Some(d) = &date {
                en.push(format!("It is due on {d}."));
                ar.push(format!("تاريخ الاستحقاق: {d}."));
            }
            if let (Some(b), Some(raw)) = (&balance, f.balance) {
                if raw > Decimal::ZERO && raw < f.total {
                    en.push(format!("Balance due: {b}."));
                    ar.push(format!("الرصيد المستحق: {b}."));
                }
            }
        }
    }
    en.push(format!("\nView, print or download: {}", f.url));
    ar.push(format!("\nللعرض أو الطباعة أو التنزيل: {}", f.url));
    if let Some(p) = f.pay_url {
        en.push(format!("Pay online: {p}"));
        ar.push(format!("الدفع عبر الإنترنت: {p}"));
    }
    if f.pdf {
        en.push("A PDF copy is attached.".into());
        ar.push("نسخة PDF مرفقة.".into());
    }
    if f.xml {
        en.push("The e-invoice (PINT AE XML) is attached.".into());
        ar.push("الفاتورة الإلكترونية (PINT AE XML) مرفقة.".into());
    }
    let lead = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let sign = format!("\n\n{c}");
    let en = format!("{lead}{}{sign}", en.join("\n"));
    let ar = format!("{lead}{}{sign}", ar.join("\n"));
    match lang {
        "en" => (subject_en, en),
        "ar" => (subject_ar, ar),
        _ => (format!("{subject_en} / {subject_ar}"), format!("{en}\n\n———\n\n{ar}")),
    }
}

/// Builds and sends one customer email; SMTP failures come back in the log (`ok: false`), not as
/// errors, so callers always record what happened. The last value: whether the document still says what was sent.
async fn deliver(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: DocKind,
    id: Uuid,
    req: &SendReq,
    origin: &str,
) -> AppResult<(EmailLog, Option<Uuid>, bool)> {
    req.validate()?;
    if req.proforma && ![DocKind::Quote, DocKind::Order].contains(&kind) {
        return Err(AppError::field("proforma", "invalid"));
    }
    let mailer = crate::smtp::mailer(st, ctx).await?.ok_or_else(email_off)?;
    let mut doc = load_doc(st, ctx, kind, id).await?;
    v::check_seen(v::version(&req.updated_at)?, doc.version)?;
    doc.print.proforma = req.proforma;
    let to = if req.to.is_empty() { doc.customer_email.clone().into_iter().collect() } else { req.to.clone() };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let link = ensure_share(st, ctx, &doc).await?;
    let xml = doc.xml.as_ref().filter(|_| req.attach_xml.unwrap_or(true));
    let facts = Facts {
        kind,
        company: doc.seller.display_name(),
        number: &doc.number,
        currency: &doc.currency,
        total: doc.total,
        balance: doc.balance,
        date: doc.date.clone(),
        url: &link.url,
        pay_url: doc.pay_url.as_deref(),
        xml: xml.is_some(),
        pdf: true,
        proforma: req.proforma,
        credit: doc.credit,
    };
    let (subject, body) = compose(&facts, req.language.as_deref().unwrap_or("both"), req.message.as_deref());
    let subject = req.subject.clone().unwrap_or(subject);
    let mut attachments: Vec<(String, String, Vec<u8>)> =
        vec![(doc.print.filename(), "application/pdf".into(), render_pdf(doc.print.clone()).await?)];
    if let Some(x) = xml {
        let name = format!("{}.xml", doc.number.replace(['"', '\\', '/'], ""));
        attachments.push((name, "application/xml".into(), x.clone().into_bytes()));
    }
    let out = Outgoing {
        to: to.clone(),
        cc: req.cc.clone(),
        reply_to: doc.seller.email.clone().or_else(|| Some(ctx.auth.email.clone())),
        from_name: Some(doc.seller.display_name().to_string()),
        subject: subject.clone(),
        body,
        attachments: attachments.clone(),
    };
    let sent = mailer.send_full(&out).await;
    if let Err(e) = &sent {
        tracing::warn!("customer email for {} {id} failed: {e}", kind.as_str());
    }
    let mut current = true;
    if sent.is_ok() && kind == DocKind::Order {
        current = crate::orders::mark_sent(st, ctx, id, &doc.terms).await?;
    }
    if sent.is_ok() && kind == DocKind::Quote {
        let mut q = load_quote(st, ctx, id).await?;
        current = json!(q.doc.input) == doc.terms;
        if current {
            if q.status == "draft" {
                q.status = "sent".into();
            }
            q.doc.sent_at.get_or_insert_with(now);
            if q.doc.customer.is_none() {
                q.doc.customer.clone_from(&doc.print.buyer); // as the letter names it
            }
            save_quote(st, ctx, &mut q, false).await?;
        }
    }
    ctx.audit(
        &st.db,
        "sales.email",
        json!({ "doc_kind": kind.as_str(), "doc_id": id, "origin": origin, "ok": sent.is_ok(), "recipients": to.len() + req.cc.len() }),
    )
    .await;
    let log = EmailLog {
        to,
        cc: req.cc.clone(),
        subject,
        origin: origin.into(),
        ok: sent.is_ok(),
        error: sent.err(),
        by: Some(ctx.auth.name.clone()),
        share_id: Some(link.id),
        attachments: attachments.into_iter().map(|a| a.0).collect(),
        at: now(),
    };
    Ok((log, buyer(&doc), current))
}

/// The customer a document is for (its timeline), none for a deleted one.
fn buyer(doc: &DocView) -> Option<Uuid> {
    doc.print.buyer.as_ref().map(|c| c.id).filter(|id| !id.is_nil())
}

/// Logs a send about a document (`doc_kind` "invoice", "quote", …) or a customer ("customer": statements, dunning
/// letters), with the customer it went to (its timeline). With `stage` it is a claim: `None` when that stage of that
/// document was logged before (`sales_emails_stage_idx`), so two runs at once send it once.
pub(crate) async fn insert_log(
    st: &AppState,
    ctx: &CompanyCtx,
    doc_kind: &str,
    doc_id: Uuid,
    customer: Option<Uuid>,
    stage: Option<&str>,
    log: &EmailLog,
) -> AppResult<Option<Uuid>> {
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let done = sqlx::query(
        "INSERT INTO sales_emails (id, company_id, doc_kind, doc_id, stage, data, customer_id) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(doc_kind)
    .bind(doc_id)
    .bind(stage)
    .bind(seal_doc(&ctx.dek, "sales_emails", id, log))
    .bind(customer)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok((done == 1).then_some(id))
}

pub(crate) async fn update_log(st: &AppState, ctx: &CompanyCtx, id: Uuid, log: &EmailLog) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE sales_emails SET data = $2 WHERE id = $1")
        .bind(id)
        .bind(seal_doc(&ctx.dek, "sales_emails", id, log))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Sends a document on request and records it; an SMTP failure becomes a 424 after logging.
pub async fn send_document(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: DocKind,
    id: Uuid,
    req: &SendReq,
) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    let (log, customer, current) = deliver(st, ctx, kind, id, req, "manual").await?;
    insert_log(st, ctx, kind.as_str(), id, customer, None, &log).await?;
    if let Some(e) = &log.error {
        return Err(crate::mail::not_sent(e));
    }
    if !current {
        return Err(edited_while_sending());
    }
    Ok(json!(log))
}

async fn email_invoice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    Ok(Json(send_document(&st, &ctx, DocKind::Invoice, id, &req).await?))
}

async fn email_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    Ok(Json(send_document(&st, &ctx, DocKind::Quote, id, &req).await?))
}

/// Share link, email history and origin of one document, for its sidebar card.
pub(crate) async fn card(st: &AppState, ctx: &CompanyCtx, kind: DocKind, id: Uuid) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT id, stage, data FROM sales_emails WHERE company_id = $1 AND doc_id = $2 ORDER BY created_at DESC LIMIT 50",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let mut emails = Vec::new();
    for r in rows {
        let lid: Uuid = r.get("id");
        let mut log =
            serde_json::to_value(open_doc::<EmailLog>(&ctx.dek, "sales_emails", lid, &r.get::<Vec<u8>, _>("data"))?)
                .expect("log serialises");
        log["stage"] = json!(r.get::<Option<String>, _>("stage"));
        emails.push(log);
    }
    let origin = if kind == DocKind::Invoice {
        let quote = sqlx::query("SELECT id, number FROM quotes WHERE company_id = $1 AND invoice_id = $2")
            .bind(ctx.id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?
            .map(|r| json!({ "quote": { "id": r.get::<Uuid, _>("id"), "number": r.get::<String, _>("number") } }));
        let recurring = sqlx::query(
            "SELECT r.id, r.data, rr.run_date FROM recurring_runs rr JOIN recurring r ON r.id = rr.recurring_id \
             WHERE r.company_id = $1 AND rr.invoice_id = $2",
        )
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&st.db)
        .await?;
        match (quote, recurring) {
            (Some(q), _) => Some(q),
            (None, Some(r)) => {
                let rid: Uuid = r.get("id");
                let data: RecurringData = open_doc(&ctx.dek, "recurring", rid, &r.get::<Vec<u8>, _>("data"))?;
                Some(
                    json!({ "recurring": { "id": rid, "name": data.name, "run_date": r.get::<Date, _>("run_date").to_string() } }),
                )
            }
            _ => None,
        }
    } else {
        None
    };
    let proforma = match kind {
        DocKind::Quote | DocKind::Order => current_share(st, ctx, id, true).await?,
        _ => None,
    };
    Ok(Json(json!({
        "share": current_share(st, ctx, id, false).await?,
        "proforma_share": proforma,
        "emails": emails,
        "origin": origin,
        "email_enabled": crate::smtp::enabled(st, ctx.id).await?,
    })))
}

async fn invoice_card(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    invoices::load(&st, &ctx, id).await?; // 404 for other companies' ids
    card(&st, &ctx, DocKind::Invoice, id).await
}

async fn quote_card(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    load_quote(&st, &ctx, id).await?;
    card(&st, &ctx, DocKind::Quote, id).await
}

// ---------------------------------------------------------------------------
// Recurring invoices
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct RecurringData {
    /// Version returned with a schedule for its next edit. Kept outside the sealed template.
    #[serde(skip_serializing)]
    pub updated_at: Option<String>,
    pub name: String,
    /// Lines, customer and currency; issue and due dates are set per run.
    pub template: InvoiceInput,
    pub frequency: String,
    pub interval: u32,
    pub start_date: String,
    pub end_date: Option<String>,
    pub max_runs: Option<u32>,
    /// Days to pay; the company's payment terms when empty.
    pub due_days: Option<u32>,
    pub auto_issue: bool,
    pub auto_send: bool,
    /// Recipients when sending; the customer's email when empty.
    pub send_to: Vec<String>,
    pub message: Option<String>,
    pub last_error: Option<String>,
    /// Who set it up as it is now (the server's to write): what it makes waits for approval as this member's own document
    /// would (`on_behalf`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maker: Option<Uuid>,
    /// A recurring bill (`recurring.kind` "bill", B090): the purchase each run records, dated on the run, covering its
    /// period, due on the supplier's terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bill: Option<ExpenseData>,
    /// Bills: booked as they are made (approvals apply), else expected until the supplier's invoice confirms or
    /// replaces them (`expenses` approval "expected": out of the books).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub book: bool,
    /// A recurring journal (`recurring.kind` "journal"): the entry each run posts, dated on the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<JournalData>,
    /// Journals: reversed on the first day of the next month (an accrual).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reverse: bool,
    /// A subscription (B154, `subscriptions.rs`): its plan and the log of its monthly recurring revenue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<crate::subscriptions::Subscription>,
}

impl RecurringData {
    /// First day without service. The schedule's end date limits run dates, so the final run still
    /// covers its full period. Cancellation can cut the service short.
    pub(crate) fn service_end(&self) -> Option<Date> {
        let start = v::parse_date(&self.start_date)?;
        let by_count = self.max_runs.and_then(|n| run_date(start, &self.frequency, self.interval, n));
        let by_date =
            self.end_date.as_deref().and_then(v::parse_date).and_then(|date| period_end(self, date)?.next_day());
        [self.cancellation(), by_count, by_date].into_iter().flatten().min()
    }
}

/// What a schedule makes: `recurring.kind`, plaintext so each area lists its own.
pub const KINDS: [&str; 3] = ["invoice", "bill", "journal"];

impl Default for RecurringData {
    fn default() -> Self {
        Self {
            updated_at: None,
            name: String::new(),
            template: InvoiceInput::default(),
            frequency: "monthly".into(),
            interval: 1,
            start_date: String::new(),
            end_date: None,
            max_runs: None,
            due_days: None,
            auto_issue: false,
            auto_send: false,
            send_to: Vec::new(),
            message: None,
            last_error: None,
            maker: None,
            bill: None,
            book: false,
            journal: None,
            reverse: false,
            subscription: None,
        }
    }
}

/// Calendar date `months` after `d`, clamped to the month's last day (31 Jan + 1 month = 28/29 Feb).
pub(crate) fn add_months(d: Date, months: u32) -> Option<Date> {
    let total = d.year() * 12 + (u8::from(d.month()) as i32 - 1) + months as i32;
    let month = Month::try_from((total.rem_euclid(12) + 1) as u8).ok()?;
    let year = total.div_euclid(12);
    Date::from_calendar_date(year, month, d.day().min(time::util::days_in_month(month, year))).ok()
}

/// The `n`-th scheduled date, counted from the start so months never drift (31st stays the 31st).
fn run_date(start: Date, frequency: &str, interval: u32, n: u32) -> Option<Date> {
    let step = interval.max(1).checked_mul(n)?;
    match frequency {
        "weekly" => start.checked_add(Duration::weeks(step as i64)),
        "monthly" => add_months(start, step),
        "quarterly" => add_months(start, step.checked_mul(3)?),
        "yearly" => add_months(start, step.checked_mul(12)?),
        _ => None,
    }
}

impl RecurringData {
    fn cancellation(&self) -> Option<Date> {
        self.subscription.as_ref()?.cancelled_on.as_deref().and_then(v::parse_date)
    }

    fn allows_run(&self, date: Date) -> bool {
        self.end_date.as_deref().and_then(v::parse_date).is_none_or(|end| date <= end)
            && self.cancellation().is_none_or(|end| date < end)
    }
}

/// First scheduled date after `after` (or the start), unless the schedule has ended.
fn next_after(d: &RecurringData, after: Option<Date>, runs_done: u32) -> Option<Date> {
    if d.max_runs.is_some_and(|m| runs_done >= m) {
        return None;
    }
    let start = v::parse_date(&d.start_date)?;
    (0..10_000)
        .map_while(|n| run_date(start, &d.frequency, d.interval, n))
        .find(|r| after.is_none_or(|a| *r > a))
        .filter(|r| d.allows_run(*r))
}

/// The last day of the period the run of `date` covers: the day before the next scheduled date (end or not).
fn period_end(d: &RecurringData, date: Date) -> Option<Date> {
    let start = v::parse_date(&d.start_date)?;
    (0..10_000)
        .map_while(|n| run_date(start, &d.frequency, d.interval, n))
        .find(|r| *r > date)
        .map(|n| n - Duration::DAY)
}

/// A schedule's billing frequency in PINT AE's FreqBilling codes (IBT-008); none when no code fits.
fn frequency_code(frequency: &str, interval: u32) -> Option<&'static str> {
    Some(match (frequency, interval.max(1)) {
        ("weekly", 1) => "WKY",
        ("monthly", 1) => "MTH",
        ("monthly", 3) | ("quarterly", 1) => "QTR",
        ("monthly", 6) | ("quarterly", 2) => "HYR",
        ("monthly", 12) | ("yearly", 1) => "YRL",
        _ => return None,
    })
}

/// The first day of the month after `d` (an accrual's reversal).
fn next_month(d: Date) -> Option<Date> {
    add_months(d.replace_day(1).ok()?, 1)
}

fn upcoming(d: &RecurringData, next: Option<Date>, runs_done: u32, count: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = next;
    let mut done = runs_done;
    while let Some(date) = at {
        if out.len() == count {
            break;
        }
        out.push(date.to_string());
        done += 1;
        at = next_after(d, Some(date), done);
    }
    out
}

/// A summary tax invoice covers one calendar month (Executive Regulation Art. 59(6)): its run's.
fn summary_month(input: &mut InvoiceInput, day: Date) {
    if input.flag(crate::pint_ae::FLAG_SUMMARY) && !input.flag(crate::pint_ae::FLAG_CONTINUOUS) {
        let (first, last) = crate::payroll::month_bounds(day);
        (input.period_start, input.period_end) = (Some(first.to_string()), Some(last.to_string()));
    }
}

/// Whether a run of a continuous supply's schedule bills a period of more than one calendar month, which a summary tax
/// invoice cannot cover (Executive Regulation Art. 59(6)). A monthly schedule shows it in its first run, a weekly one
/// within ten.
fn crosses_months(d: &RecurringData) -> bool {
    let runs = upcoming(d, next_after(d, None, 0), 0, 12);
    runs.iter()
        .filter_map(|r| v::parse_date(r))
        .any(|from| period_end(d, from).is_none_or(|to| (to.year(), to.month()) != (from.year(), from.month())))
}

async fn checked_recurring(
    st: &AppState,
    ctx: &CompanyCtx,
    mut d: RecurringData,
    kind: &str,
) -> AppResult<RecurringData> {
    if kind != "invoice" {
        (d.auto_issue, d.auto_send, d.send_to, d.message, d.due_days) = (false, false, Vec::new(), None, None);
    }
    // A schedule that issues or emails on its own is critical, as in MCP (`registry::effective_access`).
    if d.auto_issue || d.auto_send {
        crate::integrations::require_full_scope(&ctx.auth)?;
    }
    let mut e = Errors::default();
    e.text("name", &d.name, 0, 120);
    if !FREQUENCIES.contains(&d.frequency.as_str()) {
        e.add("frequency", "invalid");
    }
    if !(1..=52).contains(&d.interval) {
        e.add("interval", "out_of_range");
    }
    let start = v::parse_date(&d.start_date);
    if start.is_none() {
        e.add("start_date", if d.start_date.is_empty() { "required" } else { "invalid_date" });
    }
    match (d.end_date.as_deref().map(v::parse_date), start) {
        (Some(None), _) => e.add("end_date", "invalid_date"),
        (Some(Some(end)), Some(s)) if end < s => e.add("end_date", "out_of_range"),
        _ => {}
    }
    if d.max_runs.is_some_and(|m| !(1..=1000).contains(&m)) {
        e.add("max_runs", "out_of_range");
    }
    if d.due_days.is_some_and(|x| x > 365) {
        e.add("due_days", "out_of_range");
    }
    if d.auto_send && !d.auto_issue {
        e.add("auto_send", "requires_auto_issue");
    }
    if d.send_to.len() > MAX_RECIPIENTS {
        e.add("send_to", "too_long");
    }
    for (i, a) in d.send_to.iter().enumerate() {
        if !v::is_email(a) {
            e.add(format!("send_to.{i}"), "invalid_email");
        }
    }
    e.opt_text("message", &d.message, 4000);
    if let Some(sub) = d.subscription.as_mut().filter(|_| kind == "invoice") {
        sub.plan = sub.plan.trim().to_string();
        e.text("subscription.plan", &sub.plan, 1, 100);
    }
    e.finish()?;
    d.last_error = None;
    d.maker = Some(ctx.auth.user_id);
    if kind != "invoice" {
        d.subscription = None;
    }
    match kind {
        "bill" => return checked_bill(st, ctx, d).await,
        "journal" => return checked_journal(st, ctx, d).await,
        _ => (d.bill, d.book, d.journal, d.reverse) = (None, false, None, false),
    }
    // The template follows the invoice rules, dated at the first run.
    d.template.kind = "invoice".into();
    d.template.credit_note = None;
    d.template.issue_date = d.start_date.clone();
    d.template.due_date = None;
    d.template.supply_date = d.template.flag(crate::pint_ae::FLAG_SUMMARY).then(|| d.start_date.clone());
    d.template.stock_release_date = None;
    if let Some(d) = d.template.delivery.as_mut() {
        d.date = None;
    }
    // A continuous supply's runs state the period each bills (`run_once`, B106): the template's is its first run's.
    if let Some(start) = v::parse_date(&d.start_date).filter(|_| d.template.flag(crate::pint_ae::FLAG_CONTINUOUS)) {
        d.template.period_start = Some(start.to_string());
        d.template.period_end = period_end(&d, start).map(|e| e.to_string());
    }
    if let Some(start) = v::parse_date(&d.start_date) {
        summary_month(&mut d.template, start);
    }
    if d.template.flag(crate::pint_ae::FLAG_SUMMARY)
        && d.template.flag(crate::pint_ae::FLAG_CONTINUOUS)
        && crosses_months(&d)
    {
        return Err(AppError::field("frequency", "not_same_month"));
    }
    // The exclusion of an import (MD 243/2025 Art. 4(1)(i)) rests on each consignment's own clearance (`run_once`).
    if d.auto_issue && d.template.einvoice_excluded.as_deref() == Some("import_agent") {
        return Err(AppError::field("auto_issue", "customs_per_supply"));
    }
    invoices::normalize(&mut d.template);
    invoices::validate(&d.template)?;
    // The invoices it makes carry the template's custom fields: checked as an invoice's.
    invoices::sales_fields(st, ctx, None, &mut d.template).await?;
    let customer = customers::of_document(&st.db, ctx, d.template.customer_id.unwrap()).await?;
    if d.name.trim().is_empty() {
        d.name = customer.data.name;
    }
    Ok(d)
}

/// A recurring bill's purchase follows the purchase rules, dated at the first run; what each bill gets of its own
/// (its date, period, due date, the supplier's invoice number, payments) is set per run.
async fn checked_bill(st: &AppState, ctx: &CompanyCtx, mut d: RecurringData) -> AppResult<RecurringData> {
    let mut b = d.bill.take().ok_or_else(|| AppError::field("bill", "required"))?;
    (b.date, b.document_number, b.received_on, b.vat_date) = (d.start_date.clone(), None, None, None);
    (b.service_start, b.service_end, b.due_date, b.paid_at, b.paid_account) = (None, None, None, None, None);
    (b.payments, b.reversal, b.corrects, b.corrects_version, b.supply_check) = (None, None, None, None, None);
    (b.bad_debt_notice, b.supplier_id, b.capitalize, b.useful_life_months) = (None, None, false, None);
    b.rate_unchecked = false;
    b.normalize();
    if b.credit_note || b.category == "supplier_advance" {
        return Err(AppError::field("bill.category", "invalid"));
    }
    b.validate().map_err(|e| prefixed(e, "bill."))?;
    crate::ledger::check_accounts(st, ctx, &mut b, None).await.map_err(|e| prefixed(e, "bill."))?;
    crate::custom_fields::check(st, ctx, "expense", None, &mut b.custom_fields).await?;
    if d.name.trim().is_empty() {
        d.name = b.supplier_name.clone();
    }
    (d.template, d.journal, d.reverse) = (InvoiceInput::default(), None, false);
    d.bill = Some(b);
    Ok(d)
}

/// A recurring journal follows the rules of a manual one (no VAT accounts), dated at the first run.
async fn checked_journal(st: &AppState, ctx: &CompanyCtx, mut d: RecurringData) -> AppResult<RecurringData> {
    let mut j = d.journal.take().ok_or_else(|| AppError::field("journal", "required"))?;
    (j.date, j.reverses, j.auto_reversal) = (d.start_date.clone(), None, false);
    j.memo = j.memo.trim().to_string();
    let chart = crate::ledger::Chart::load(st, ctx).await?;
    j.validate(&chart).map_err(|e| prefixed(e, "journal."))?;
    j.refuse_vat_accounts().map_err(|e| prefixed(e, "journal."))?;
    j.check_dims(st, ctx).await.map_err(|e| prefixed(e, "journal."))?;
    if d.name.trim().is_empty() {
        d.name = j.memo.clone();
    }
    (d.template, d.bill, d.book) = (InvoiceInput::default(), None, false);
    d.journal = Some(j);
    Ok(d)
}

/// Field errors of a nested template under its field (`bill.net_amount`).
fn prefixed(e: AppError, prefix: &str) -> AppError {
    match e {
        AppError::Validation(fields) => {
            AppError::Validation(fields.into_iter().map(|(f, c)| (format!("{prefix}{f}"), c)).collect())
        }
        e => e,
    }
}

async fn runs_done(st: &AppState, rid: Uuid) -> AppResult<u32> {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM recurring_runs WHERE recurring_id = $1")
        .bind(rid)
        .fetch_one(&st.db)
        .await?;
    Ok(n as u32)
}

pub(crate) struct RecurringRow {
    id: Uuid,
    kind: String,
    pub(crate) next_run: Option<Date>,
    paused: bool,
    pub(crate) data: RecurringData,
    created_at: OffsetDateTime,
    pub(crate) updated_at: OffsetDateTime,
}

/// Serialize changes with run_once, including changes to just one field of the sealed template. The row is read
/// under the lock, so a change computed from it cannot miss a run that claimed the period.
pub(crate) async fn lock_recurring(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    kind: &str,
) -> AppResult<RecurringRow> {
    let row = sqlx::query(
        "SELECT id, kind, next_run, paused, data, created_at, updated_at FROM recurring \
         WHERE company_id=$1 AND id=$2 AND kind=$3 FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(kind)
    .fetch_optional(tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    recurring_row(ctx, &row)
}

/// The rate of what schedule `id` makes on `day` (`None`: its next run), fetched before the schedule is locked
/// (`fx::warm`).
pub(crate) async fn warm_recurring(st: &AppState, ctx: &CompanyCtx, id: Uuid, day: Option<Date>) -> AppResult<()> {
    let row: Option<(Option<Date>, Vec<u8>)> =
        sqlx::query_as("SELECT next_run, data FROM recurring WHERE company_id = $1 AND id = $2 AND NOT paused")
            .bind(ctx.id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    if let Some((next, data)) = row {
        let d: RecurringData = open_doc(&ctx.dek, "recurring", id, &data)?;
        let currency = d.bill.as_ref().map_or(&d.template.currency, |b| &b.currency);
        crate::fx::warm(st, ctx, currency, day.or(next.filter(|n| *n <= invoices::today()))).await;
    }
    Ok(())
}

/// An invoice schedule checked as `PUT /recurring/:id` checks it.
pub(crate) async fn checked_invoice_schedule(
    st: &AppState,
    ctx: &CompanyCtx,
    d: RecurringData,
) -> AppResult<RecurringData> {
    checked_recurring(st, ctx, d, "invoice").await
}

/// The period of the run that `date` falls in: from that run's date to the day before the next one.
pub(crate) fn period_of(d: &RecurringData, date: Date) -> Option<(Date, Date)> {
    let start = v::parse_date(&d.start_date)?;
    let run =
        (0..10_000).map_while(|n| run_date(start, &d.frequency, d.interval, n)).take_while(|r| *r <= date).last()?;
    Some((run, period_end(d, run)?))
}

impl RecurringRow {
    /// A price change keeps the next date. Cancellation can also end the schedule.
    pub(crate) async fn save_subscription(
        &self,
        tx: &mut sqlx::PgConnection,
        ctx: &CompanyCtx,
        data: &RecurringData,
    ) -> AppResult<()> {
        let next = self.next_run.filter(|d| data.allows_run(*d));
        crate::revisions::track(&mut *tx, ctx, "recurring", self.id, data).await?;
        sqlx::query(
            "UPDATE recurring SET next_run = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2",
        )
        .bind(self.id)
        .bind(ctx.id)
        .bind(next)
        .bind(seal_doc(&ctx.dek, "recurring", self.id, data))
        .execute(tx)
        .await?;
        Ok(())
    }
}

/// The next date of schedule `id` once it is as `data` says.
async fn next_run(tx: &mut sqlx::PgConnection, id: Uuid, data: &RecurringData) -> AppResult<Option<Date>> {
    let (last, count): (Option<Date>, i64) =
        sqlx::query_as("SELECT max(run_date), count(*) FROM recurring_runs WHERE recurring_id = $1")
            .bind(id)
            .fetch_one(tx)
            .await?;
    Ok(next_after(data, last, count as u32))
}

/// Save the locked schedule, its revision and any proration draft in the same transaction.
pub(crate) async fn save_recurring_data(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    kind: &str,
    data: &RecurringData,
) -> AppResult<()> {
    let next = next_run(tx, id, data).await?;
    let history = match kind {
        "bill" => "recurring_bills",
        "journal" => "recurring_journals",
        _ => "recurring",
    };
    crate::revisions::track(tx, ctx, history, id, data).await?;
    sqlx::query("UPDATE recurring SET next_run = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(next)
        .bind(seal_doc(&ctx.dek, "recurring", id, data))
        .execute(tx)
        .await?;
    Ok(())
}

pub(crate) async fn recurring_json(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    recurring_detail(st, ctx, id, "invoice").await
}

/// VAT Executive Regulation Art. 60(1)(g). Identify the supply by the
/// scheduled period, even when a late invoice has a different issue date. One credited and re-issued is its last
/// issued copy.
pub(crate) async fn period_invoice(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    start: Date,
) -> AppResult<Option<Uuid>> {
    let made: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.invoice_id FROM recurring_runs r JOIN invoices i ON i.id = r.invoice_id \
         WHERE r.recurring_id = $1 AND i.company_id = $2 AND r.run_date = $3 \
         AND i.status IN ('draft', 'issued') AND i.deleted_at IS NULL FOR UPDATE OF i",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(made) = made else { return Ok(None) };
    Ok(Some(crate::einvoices::last_issued(&invoices::load_kinds(tx, ctx, false).await?, made)))
}

/// The log used for reporting includes the end of a fixed term, without recording a cancellation
/// in the stored plan or erasing history there when the term is edited.
pub(crate) struct PlanReport {
    pub id: Uuid,
    pub name: String,
    pub plan: crate::subscriptions::Subscription,
    pub ends: Option<Date>,
}

pub(crate) async fn subscriptions(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<PlanReport>> {
    Ok(load_recurring(st, ctx, None, "invoice")
        .await?
        .into_iter()
        .filter_map(|r| {
            let ends = r.data.service_end();
            let mut plan = r.data.subscription?;
            if let Some(end) = ends {
                plan.changes
                    .retain(|c| v::parse_date(&c.date).is_some_and(|d| d < end || (d == end && c.mrr.is_zero())));
                plan.record(end, Decimal::ZERO, None, None);
            }
            Some(PlanReport { id: r.id, name: r.data.name, plan, ends })
        })
        .collect())
}

/// The customer portal's list of a company's subscriptions: per customer, the plan, the amount and how often, the next
/// run, and the first day without service.
pub(crate) async fn portal_subscriptions(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Value)>> {
    let today = invoices::today();
    Ok(load_recurring(st, ctx, None, "invoice")
        .await?
        .into_iter()
        .filter_map(|r| {
            let s = r.data.subscription.as_ref()?;
            let ends = r.data.service_end();
            if ends.is_some_and(|d| d <= today) {
                return None;
            }
            let t = &r.data.template;
            let fx = if t.currency == "AED" { Decimal::ONE } else { t.exchange_rate.unwrap_or(Decimal::ONE) };
            let total = calc::compute_doc(&t.lines, &t.adjustments, &[], fx).tax_inclusive;
            let row = json!({ "plan": s.plan, "currency": t.currency, "amount": total, "frequency": r.data.frequency,
                              "interval": r.data.interval, "next_run": r.next_run.filter(|_| !r.paused).map(|d| d.to_string()),
                              "ends": ends.map(|d| d.to_string()) });
            Some((t.customer_id?, row))
        })
        .collect())
}

async fn load_recurring(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>, kind: &str) -> AppResult<Vec<RecurringRow>> {
    let rows = sqlx::query(
        "SELECT id, kind, next_run, paused, data, created_at, updated_at FROM recurring WHERE company_id = $1 \
         AND ($2::uuid IS NULL OR id = $2) AND kind = $3 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(kind)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| recurring_row(ctx, r)).collect()
}

fn recurring_row(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<RecurringRow> {
    let id: Uuid = r.get("id");
    let mut data: RecurringData = open_doc(&ctx.dek, "recurring", id, &r.get::<Vec<u8>, _>("data"))?;
    data.template.discount_before_retention(); // as each run makes its invoice, whenever the template was saved
    Ok(RecurringRow {
        id,
        kind: r.get("kind"),
        next_run: r.get::<Option<Date>, _>("next_run").filter(|d| data.allows_run(*d)),
        paused: r.get("paused"),
        data,
        updated_at: r.get("updated_at"),
        created_at: r.get("created_at"),
    })
}

/// What recurring invoices and bills will bring in or pay out up to `to`, for the cash-flow forecast (B152): each run
/// of a schedule not paused, from its next one, with its total in AED (an invoice's paid on its terms after the run, a
/// bill's on the run's day; signed: money in positive), the schedule's name and, in AED, whose it is (contact and name).
#[allow(clippy::type_complexity)]
pub(crate) async fn forecast(
    st: &AppState,
    ctx: &CompanyCtx,
    to: Date,
    terms: u32,
) -> AppResult<Vec<(Date, Decimal, String, Option<(Option<Uuid>, String)>)>> {
    let mut out = Vec::new();
    let names: HashMap<Uuid, String> =
        customers::load_all(&st.db, ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect();
    for kind in ["invoice", "bill"] {
        for r in load_recurring(st, ctx, None, kind).await?.into_iter().filter(|r| !r.paused) {
            let done = runs_done(st, r.id).await?;
            let (amount, days, party) = match (&r.data.bill, kind) {
                (Some(b), "bill") => {
                    let party = (b.currency == "AED").then(|| (b.supplier_id, b.supplier_name.clone()));
                    (-calc::round2(b.totals().total_aed), 0, party)
                }
                (_, "invoice") => {
                    let t = &r.data.template;
                    let fx = if t.currency == "AED" { Decimal::ONE } else { t.exchange_rate.unwrap_or(Decimal::ONE) };
                    let totals = calc::compute_doc(&t.lines, &t.adjustments, &[], fx);
                    let name = t.customer_id.and_then(|c| names.get(&c)).cloned().unwrap_or_default();
                    let party = (t.currency == "AED").then_some((t.customer_id, name));
                    (totals.tax_inclusive_aed, r.data.due_days.unwrap_or(terms), party)
                }
                _ => continue,
            };
            for date in upcoming(&r.data, r.next_run, done, 60).iter().filter_map(|d| v::parse_date(d)) {
                if date > to {
                    break;
                }
                let amount = match &r.data.subscription {
                    Some(sub) if !sub.adjustments_on(date).is_empty() => {
                        let t = &r.data.template;
                        let mut adjustments = t.adjustments.clone();
                        adjustments.extend_from_slice(sub.adjustments_on(date));
                        calc::compute_doc(&t.lines, &adjustments, &[], t.exchange_rate.unwrap_or(Decimal::ONE))
                            .tax_inclusive_aed
                    }
                    _ => amount,
                };
                out.push((date + Duration::days(days.into()), amount, r.data.name.clone(), party.clone()));
            }
        }
    }
    Ok(out)
}

/// A schedule as listed. `customer_name` is the invoices' customer; a bill's supplier is `supplier_name`, a journal's
/// memo `memo`; `total` is a run's amount in `currency` (a journal's debits, AED).
fn recurring_summary(r: &RecurringRow, customer: &str, runs: u32) -> Value {
    let (total, currency) = match (&r.data.bill, &r.data.journal) {
        (Some(b), _) => (b.net_amount + b.vat_amount, b.currency.clone()),
        (_, Some(j)) => (j.lines.iter().map(|l| l.debit).sum(), "AED".to_string()),
        _ => {
            let fx = if r.data.template.currency == "AED" {
                Decimal::ONE
            } else {
                r.data.template.exchange_rate.unwrap_or(Decimal::ONE)
            };
            (
                calc::compute_doc(&r.data.template.lines, &r.data.template.adjustments, &[], fx).tax_inclusive,
                r.data.template.currency.clone(),
            )
        }
    };
    json!({
        "id": r.id, "kind": r.kind, "name": r.data.name, "customer_name": customer, "frequency": r.data.frequency,
        "interval": r.data.interval, "next_run": r.next_run.map(|d| d.to_string()), "paused": r.paused, "runs": runs,
        "currency": currency, "total": total, "auto_issue": r.data.auto_issue, "auto_send": r.data.auto_send,
        "supplier_name": r.data.bill.as_ref().map(|b| &b.supplier_name), "book": r.data.book,
        "memo": r.data.journal.as_ref().map(|j| &j.memo), "reverse": r.data.reverse,
        "last_error": r.data.last_error, "created_at": rfc3339(r.created_at), "updated_at": rfc3339(r.updated_at),
    })
}

/// What a run made, for the schedule's history: an invoice's number and status, a bill's supplier invoice number
/// and state (`expected`, `pending`, `rejected`, `booked`; `deleted` once gone, replaced by the supplier's
/// e-invoice), a journal's (`posted`, `pending`, `rejected`).
async fn run_document(st: &AppState, ctx: &CompanyCtx, kind: &str, id: Uuid) -> AppResult<(Option<String>, String)> {
    Ok(match kind {
        "bill" => match crate::expenses::load_one(st, ctx, id).await {
            Ok(e) => (e.data.document_number.clone(), e.approval.unwrap_or_else(|| "booked".into())),
            Err(_) => (None, "deleted".into()),
        },
        "journal" => {
            let state = crate::approvals::latest(st, ctx, &["journal"]).await?.remove(&id).map(|r| r.status);
            (
                None,
                match state.as_deref() {
                    Some("pending" | "rejected") => state.unwrap(),
                    _ => "posted".into(),
                },
            )
        }
        _ => match invoices::load(st, ctx, id).await {
            Ok(s) => (s.number, s.status),
            Err(_) => (None, "deleted".into()),
        },
    })
}

async fn recurring_detail(st: &AppState, ctx: &CompanyCtx, id: Uuid, kind: &str) -> AppResult<Value> {
    let r = load_recurring(st, ctx, Some(id), kind).await?.pop().ok_or_else(AppError::not_found)?;
    let rows = sqlx::query(
        "SELECT run_date, invoice_id, created_at FROM recurring_runs WHERE recurring_id = $1 ORDER BY run_date DESC LIMIT 100",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let mut history = Vec::new();
    for row in &rows {
        let doc: Option<Uuid> = row.get("invoice_id");
        let (number, status) = match doc {
            Some(d) => {
                let (n, s) = run_document(st, ctx, kind, d).await?;
                (n, Some(s))
            }
            None => (None, None),
        };
        history.push(json!({
            "run_date": row.get::<Date, _>("run_date").to_string(), "invoice_id": doc, "document_id": doc,
            "number": number, "status": status, "created_at": rfc3339(row.get("created_at")),
        }));
    }
    let runs = rows.len() as u32;
    let customer = match r.data.template.customer_id.filter(|_| kind == "invoice") {
        Some(c) => customers::load(&st.db, ctx, c).await.map(|c| c.data.name).unwrap_or_default(),
        None => String::new(),
    };
    let mut out = recurring_summary(&r, &customer, runs);
    out["template"] = json!(r.data.template);
    for k in ["start_date", "end_date", "max_runs", "due_days", "send_to", "message", "bill", "journal"] {
        out[k] = serde_json::to_value(&r.data).expect("serialises")[k].clone();
    }
    out["upcoming"] = json!(upcoming(&r.data, r.next_run, runs, 5));
    out["history"] = json!(history);
    if let Some(s) = &r.data.subscription {
        out["subscription"] = json!(s);
        let ends = r.data.service_end();
        let today = invoices::today();
        out["ends"] = json!(ends.map(|d| d.to_string()));
        out["mrr"] = json!(if ends.is_some_and(|d| d <= today) { Decimal::ZERO } else { s.mrr_on(today) });
    }
    Ok(out)
}

async fn list_kind(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<Value>> {
    let customers = if kind == "invoice" { invoices::customer_map(st, ctx).await? } else { HashMap::new() };
    let mut out = Vec::new();
    for r in load_recurring(st, ctx, None, kind).await? {
        let name =
            r.data.template.customer_id.and_then(|c| customers.get(&c)).map(|c| c.data.name.as_str()).unwrap_or("");
        out.push(recurring_summary(&r, name, runs_done(st, r.id).await?));
    }
    Ok(out)
}

async fn list_recurring(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(list_kind(&st, &ctx, "invoice").await?))
}

pub async fn insert_recurring(st: &AppState, ctx: &CompanyCtx, data: RecurringData) -> AppResult<Value> {
    insert_kind(st, ctx, data, "invoice").await
}

/// A new schedule of `kind` (`KINDS`).
pub async fn insert_kind(st: &AppState, ctx: &CompanyCtx, data: RecurringData, kind: &str) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let mut data = checked_recurring(st, ctx, data, kind).await?;
    // A subscription's log starts with the schedule (new MRR); what a request says of it is the app's to keep.
    if let Some(sub) = data.subscription.as_mut() {
        let start = v::parse_date(&data.start_date).unwrap_or_else(invoices::today);
        let mrr =
            crate::subscriptions::monthly(crate::subscriptions::net(&data.template).1, &data.frequency, data.interval);
        *sub = crate::subscriptions::Subscription { plan: std::mem::take(&mut sub.plan), ..Default::default() };
        sub.record(start, mrr, None, None);
    }
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO recurring (id, company_id, next_run, data, kind) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(ctx.id)
        .bind(next_after(&data, None, 0))
        .bind(seal_doc(&ctx.dek, "recurring", id, &data))
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recurring.created", json!({ "recurring_id": id, "kind": kind })).await;
    recurring_detail(st, ctx, id, kind).await
}

async fn create_recurring(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(data): Input<RecurringData>,
) -> AppResult<Response> {
    Ok((StatusCode::CREATED, Json(insert_recurring(&st, &ctx, data).await?)).into_response())
}

async fn read_recurring(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(recurring_detail(&st, &ctx, id, "invoice").await?))
}

fn pending_start() -> AppError {
    AppError::conflict(
        "pending_start",
        "A plan change waits for the next invoice: change the start or how often it bills once that invoice is made",
    )
}

async fn update_kind(st: &AppState, ctx: &CompanyCtx, id: Uuid, data: RecurringData, kind: &str) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let before = lock_recurring(&mut tx, ctx, id, kind).await?;
    let mut data = data;
    if before.data.subscription.is_none() {
        v::check_seen(v::version(&data.updated_at)?, before.updated_at)?;
    }
    if before.data.subscription.is_some() {
        if data.updated_at.as_deref() != Some(&rfc3339(before.updated_at)) {
            return Err(AppError::conflict("recurring_changed", "Reload the changed schedule before saving"));
        }
        if data.subscription.is_none() {
            return Err(AppError::field("subscription", "required"));
        }
        if let Some(last) = before.data.cancellation().and_then(Date::previous_day)
            && data.end_date.as_deref().is_none_or(|s| v::parse_date(s).is_some_and(|end| end > last))
        {
            data.end_date = Some(last.to_string());
        }
    }
    let mut data = checked_recurring(st, ctx, data, kind).await?;
    // The difference a plan change left for the next invoice is an amount of that invoice's currency and period.
    let currency = data.template.currency != before.data.template.currency;
    let period = (&data.frequency, data.interval) != (&before.data.frequency, before.data.interval);
    if let Some(sub) = &before.data.subscription
        && sub.waits(before.next_run)
    {
        if currency {
            return Err(AppError::conflict(
                "pending_currency",
                format!(
                    "A plan change waits in {} for the next invoice: change the currency once that invoice is made",
                    before.data.template.currency
                ),
            ));
        }
        if before.next_run.is_some() && (period || data.start_date != before.data.start_date) {
            return Err(pending_start());
        }
    }
    // Nor does a price announced for a later day come on an earlier one: the next invoice bills the new prices whole.
    // The invoice a difference waits for bills the days before the change apart, also taken up again after the schedule ended,
    // unless the edit drops the difference (below).
    if let Some(sub) = before.data.subscription.as_ref()
        && let Some(day) = sub.announced()
        && let Some(next) = next_run(&mut tx, id, &data).await?
        && next < day
        && before.next_run.is_none_or(|b| next < b)
        && (currency || period || sub.adjustments_on(next).is_empty())
    {
        return Err(pending_start());
    }
    // A subscription's log is the app's: kept, and a new price recorded from today (`/change` prorates).
    if let Some(sub) = data.subscription.as_mut() {
        let mrr =
            crate::subscriptions::monthly(crate::subscriptions::net(&data.template).1, &data.frequency, data.interval);
        let today = invoices::today();
        *sub = crate::subscriptions::Subscription {
            plan: std::mem::take(&mut sub.plan),
            ..before.data.subscription.clone().unwrap_or_default()
        };
        // Left from a period that was skipped: an earlier start would bill it in the new currency or for another period.
        if currency || period {
            (sub.pending, sub.pending_on) = (Vec::new(), None);
        }
        if sub.cancelled_on.is_none() {
            let from = v::parse_date(&data.start_date).filter(|s| *s > today).unwrap_or(today);
            sub.record(from, mrr, None, None);
        }
    }
    save_recurring_data(&mut tx, ctx, id, kind, &data).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recurring.updated", json!({ "recurring_id": id })).await;
    recurring_detail(st, ctx, id, kind).await
}

async fn update_recurring(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(data): Input<RecurringData>,
) -> AppResult<Json<Value>> {
    Ok(Json(update_kind(&st, &ctx, id, data, "invoice").await?))
}

#[derive(Deserialize)]
struct PauseIn {
    paused: bool,
}

/// `card`: the input a person confirmed, naming the version its card showed (`agent::as_shown`).
async fn pause_kind(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    paused: bool,
    kind: &str,
    card: &Value,
    seen: Option<OffsetDateTime>,
) -> AppResult<Value> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let r = lock_recurring(&mut tx, ctx, id, kind).await?;
    crate::agent::as_shown(card, r.updated_at)?;
    v::check_seen(seen, r.updated_at)?;
    let mut data = r.data;
    if !paused {
        // Resuming a schedule that issues or sends on its own is as critical as switching that on.
        if data.auto_issue || data.auto_send {
            crate::integrations::require_full_scope(&ctx.auth)?;
        }
        data.last_error = None;
    }
    sqlx::query("UPDATE recurring SET paused = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(paused)
        .bind(seal_doc(&ctx.dek, "recurring", id, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, if paused { "recurring.paused" } else { "recurring.resumed" }, json!({ "recurring_id": id }))
        .await;
    recurring_detail(st, ctx, id, kind).await
}

async fn pause_recurring(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Edit(req, seen): v::Edit<PauseIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(pause_kind(&st, &ctx, id, req.paused, "invoice", &Value::Null, seen).await?))
}

/// Deletes the schedule only; what it made stays.
async fn delete_kind(st: &AppState, ctx: &CompanyCtx, id: Uuid, kind: &str, shown: &v::Shown) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let mut tx = ctx.begin(&st.db).await?;
    let before = lock_recurring(&mut tx, ctx, id, kind).await?;
    v::check_seen(v::version(&shown.updated_at)?, before.updated_at)?;
    sqlx::query("DELETE FROM recurring WHERE id = $1").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "recurring.deleted", json!({ "recurring_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_recurring(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    delete_kind(&st, &ctx, id, "invoice", &shown).await
}

// Recurring bills (Purchases, `/recurring-bills`) and journals (Accounting, `/ledger/recurring-journals`): the
// invoice schedules' handlers for kind `KINDS[K]`.

async fn list_k<const K: usize>(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    Ok(Json(list_kind(&st, &ctx, KINDS[K]).await?))
}

async fn create_k<const K: usize>(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(d): Input<Value>,
) -> AppResult<Response> {
    let d = schedule_in(&d)?;
    Ok((StatusCode::CREATED, Json(insert_kind(&st, &ctx, d, KINDS[K]).await?)).into_response())
}

/// A schedule from a request, its bill's VAT and recovery worked out where it names none, as for a purchase
/// (`ExpenseData::asked`).
fn schedule_in(asked: &Value) -> AppResult<RecurringData> {
    let invalid = |e: serde_json::Error| AppError::bad_request(format!("Invalid request: {e}"));
    let mut d: RecurringData = serde_json::from_value(asked.clone()).map_err(invalid)?;
    if d.bill.is_some() {
        d.bill = Some(ExpenseData::asked(&asked["bill"]).map_err(invalid)?);
    }
    Ok(d)
}

async fn read_k<const K: usize>(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(recurring_detail(&st, &ctx, id, KINDS[K]).await?))
}

async fn update_k<const K: usize>(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(d): Input<Value>,
) -> AppResult<Json<Value>> {
    Ok(Json(update_kind(&st, &ctx, id, schedule_in(&d)?, KINDS[K]).await?))
}

async fn delete_k<const K: usize>(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    delete_kind(&st, &ctx, id, KINDS[K], &shown).await
}

async fn pause_k<const K: usize>(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::Edit(req, seen): v::Edit<PauseIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(pause_kind(&st, &ctx, id, req.paused, KINDS[K], &Value::Null, seen).await?))
}

pub fn schedule_routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/recurring-bills", get(list_k::<1>).post(create_k::<1>))
        .route("/api/companies/{cid}/recurring-bills/{id}", get(read_k::<1>).put(update_k::<1>).delete(delete_k::<1>))
        .route("/api/companies/{cid}/recurring-bills/{id}/pause", post(pause_k::<1>))
        .route("/api/companies/{cid}/ledger/recurring-journals", get(list_k::<2>).post(create_k::<2>))
        .route(
            "/api/companies/{cid}/ledger/recurring-journals/{id}",
            get(read_k::<2>).put(update_k::<2>).delete(delete_k::<2>),
        )
        .route("/api/companies/{cid}/ledger/recurring-journals/{id}/pause", post(pause_k::<2>))
}

fn describe(e: &AppError) -> String {
    match e {
        AppError::Validation(fields) => {
            format!(
                "Invalid template: {}",
                fields.iter().map(|(f, c)| format!("{f} {c}")).collect::<Vec<_>>().join(", ")
            )
        }
        AppError::Api { message, .. } => message.clone(),
        AppError::Internal(_) => "internal error".into(),
    }
}

enum RunOutcome {
    /// Nothing due (or another caller holds the schedule).
    Idle,
    /// The date was already done; move on.
    Skipped,
    Created {
        invoice: Uuid,
        issued: bool,
        /// With the run's date: `run_done` follows once it was tried.
        send: Option<(Date, SendReq)>,
    },
    Failed,
}

/// Issue and delivery finish after the run commits. Merge the error into the current plan.
async fn recurring_error(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    message: String,
    pause: bool,
    skip: Option<Date>,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    let Some((sealed, mut next)) = sqlx::query_as::<_, (Vec<u8>, Option<Date>)>(
        "SELECT data, next_run FROM recurring WHERE company_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    let mut current: RecurringData = open_doc(&ctx.dek, "recurring", id, &sealed)?;
    current.last_error = Some(message);
    if skip.is_some() && next == skip {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM recurring_runs WHERE recurring_id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        next = next_after(&current, skip, count as u32);
    }
    sqlx::query(
        "UPDATE recurring SET next_run = $2, paused = paused OR $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1",
    )
    .bind(id)
    .bind(next)
    .bind(pause)
    .bind(seal_doc(&ctx.dek, "recurring", id, &current))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The due date of a schedule's invoice of `day`: its own days, else the customer's payment terms, else the company's.
async fn due_day(st: &AppState, ctx: &CompanyCtx, data: &RecurringData, terms: u32, day: Date) -> Date {
    let customer = match (data.due_days, data.template.customer_id) {
        (None, Some(c)) => crate::customers::load(&st.db, ctx, c).await.ok().and_then(|c| c.data.payment_terms),
        _ => None,
    };
    customer.map_or(day + Duration::days(data.due_days.unwrap_or(terms).into()), |t| t.due(day))
}

/// `ctx` for what a schedule makes: the approval rules see its maker, with the role they have now, whoever opened the
/// company. A schedule saved before it kept its maker, or whose maker is no longer a member, counts as an accountant's.
async fn on_behalf(st: &AppState, ctx: &CompanyCtx, data: &RecurringData) -> AppResult<CompanyCtx> {
    let maker: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT u.id, m.role FROM users u LEFT JOIN memberships m ON m.user_id = u.id AND m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) WHERE u.id = $2",
    )
    .bind(ctx.id)
    .bind(data.maker)
    .fetch_optional(&st.db)
    .await?;
    let (id, role) = maker.unwrap_or((ctx.auth.user_id, None));
    let role = role.as_deref().and_then(Role::parse).unwrap_or(Role::Accountant);
    Ok(CompanyCtx { behalf: Some((id, role)), ..ctx.clone() })
}

/// Creates the next due invoice of one schedule. The run is claimed (row lock + unique run date)
/// in the transaction that creates the draft, so concurrent callers never bill a customer twice.
async fn run_once(st: &AppState, ctx: &CompanyCtx, rid: Uuid, today: Date, terms: u32) -> AppResult<RunOutcome> {
    warm_recurring(st, ctx, rid, None).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let Some(row) = sqlx::query(
        "SELECT kind, next_run, paused, data FROM recurring WHERE id = $1 AND company_id = $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(rid)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(RunOutcome::Idle);
    };
    let next: Option<Date> = row.get("next_run");
    let Some(date) = next.filter(|d| *d <= today && !row.get::<bool, _>("paused")) else {
        return Ok(RunOutcome::Idle);
    };
    let mut data: RecurringData = open_doc(&ctx.dek, "recurring", rid, &row.get::<Vec<u8>, _>("data"))?;
    // Older edits could leave the persisted next date beyond a cancellation.
    if !data.allows_run(date) {
        sqlx::query("UPDATE recurring SET next_run = NULL, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1")
            .bind(rid).execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(RunOutcome::Idle);
    }
    let claimed =
        sqlx::query("INSERT INTO recurring_runs (recurring_id, run_date) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(rid)
            .bind(date)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM recurring_runs WHERE recurring_id = $1")
        .bind(rid)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE recurring SET next_run = $2, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1")
        .bind(rid)
        .bind(next_after(&data, Some(date), runs as u32))
        .execute(&mut *tx)
        .await?;
    if !claimed {
        tx.commit().await?;
        return Ok(RunOutcome::Skipped);
    }

    // What it makes commits with the claim and the next date: an error, crash or dropped request before the commit
    // leaves this date due, never claimed without its document. A bill or journal into a closed period fails here.
    let kind: String = row.get("kind");
    let due = due_day(st, ctx, &data, terms, date).await;
    let by = on_behalf(st, ctx, &data).await?;
    let made = match kind.as_str() {
        "bill" => run_bill(st, &by, &mut tx, &data, date).await.map(|e| (e.id, Some(e), false)),
        "journal" => run_journal(st, &by, &mut tx, &data, date).await.map(|(id, pending)| (id, None, pending)),
        _ => {
            let mut input = data.template.clone();
            if let Some(sub) = &data.subscription {
                input.adjustments.extend_from_slice(sub.adjustments_on(date));
            }
            input.issue_date = date.to_string();
            if input.flag(crate::pint_ae::FLAG_SUMMARY) {
                input.supply_date = Some(date.to_string());
                summary_month(&mut input, date);
            }
            // Facts of one supply never repeat: a scrap buyer's declarations, a customs declaration and clearance, a
            // tax-free tag.
            (input.rc_declared_on, input.customs_declaration, input.tax_free_tag) = (None, None, None);
            (input.customs_cleared_on, input.customs_value_aed) = (None, None);
            if input.einvoice_excluded.as_deref() == Some("import_agent") {
                input.exclusion_evidence = None; // the draft waits for this consignment's own
            }
            input.issue_date_reason = None; // why one document kept another date
            input.due_date = Some(due.to_string());
            // A continuous supply's invoice states the period it bills and how often (IBT-008, B106).
            if input.flag(crate::pint_ae::FLAG_CONTINUOUS) {
                input.period_start = Some(date.to_string());
                input.period_end = period_end(&data, date).map(|d| d.to_string());
                // The schedule's code, else what the template chose (OTH, its notes saying how often).
                input.billing_frequency =
                    frequency_code(&data.frequency, data.interval).map(String::from).or(input.billing_frequency.take());
            }
            async {
                let id = invoices::insert_generated(st, ctx, &mut tx, input, None).await?;
                crate::review::consider_in(&mut tx, ctx, "invoice", id, Some("rule")).await?;
                Ok((id, None, false))
            }
            .await
        }
    };
    let (doc, bill, pending) = match made {
        Ok(x) => x,
        Err(e) => {
            let _ = tx.rollback().await; // releases the date and the row lock
            // Pause with the reason, so a fix + resume retries it. A date in a closed period (a filed return, closed
            // books) never opens for it: it is skipped, so resuming goes on with the next date.
            let skip = matches!(&e, AppError::Api { code: "period_locked", .. }).then_some(date);
            recurring_error(st, ctx, rid, format!("{date}: {}", describe(&e)), true, skip).await?;
            ctx.audit(&st.db, "recurring.failed", json!({ "recurring_id": rid, "run_date": date.to_string() })).await;
            return Ok(RunOutcome::Failed);
        }
    };
    if let Some(sub) = &mut data.subscription
        && !sub.adjustments_on(date).is_empty()
    {
        sub.pending.clear();
        sub.pending_on = None;
        sqlx::query("UPDATE recurring SET data = $2 WHERE id = $1")
            .bind(rid)
            .bind(seal_doc(&ctx.dek, "recurring", rid, &data))
            .execute(&mut *tx)
            .await?;
    }
    // Issuing and sending follow in their own transactions: until they were tried, the next visit takes the run up again as
    // it was going to be, whatever the schedule says by then (`cut_off`).
    let plan = (kind == "invoice" && data.auto_issue).then(|| {
        let template = InvoiceInput { customer_id: data.template.customer_id, ..Default::default() };
        let plan = RecurringData { template, subscription: None, ..data.clone() };
        seal_doc(&ctx.dek, "recurring_runs", doc, &plan)
    });
    let version: Option<OffsetDateTime> = sqlx::query_scalar(
        "UPDATE recurring_runs SET invoice_id = $3, plan_enc = $4, \
         issuing = (SELECT updated_at FROM invoices WHERE id = $3 AND $4::bytea IS NOT NULL) \
         WHERE recurring_id = $1 AND run_date = $2 RETURNING issuing",
    )
    .bind(rid)
    .bind(date)
    .bind(doc)
    .bind(plan)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let made = json!({ "recurring_id": rid, "document_id": doc, "kind": kind, "run_date": date.to_string() });
    match kind.as_str() {
        "bill" => {
            if let Some(e) = &bill {
                crate::expenses::inserted(st, &by, e).await;
                if e.data.rate_unchecked && data.book {
                    let message = format!(
                        "{date}: no Central Bank rate for {} was found. Check the exchange rate of the expected bill and \
                         confirm it",
                        e.data.currency
                    );
                    recurring_error(st, ctx, rid, message, false, None).await?;
                }
            }
            ctx.audit(&st.db, "recurring.document_created", made).await;
            return Ok(RunOutcome::Created { invoice: doc, issued: false, send: None });
        }
        "journal" => {
            if pending {
                let j = data.journal.as_ref().expect("checked");
                let amount = j.lines.iter().map(|l| l.debit).sum();
                crate::approvals::notify_submitted(st, &by, "journal", &j.memo, amount).await;
            }
            ctx.audit(&st.db, "recurring.document_created", made).await;
            return Ok(RunOutcome::Created { invoice: doc, issued: false, send: None });
        }
        _ => {}
    }
    let inv = doc;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": inv, "kind": data.template.kind })).await;
    ctx.audit(
        &st.db,
        "recurring.invoice_created",
        json!({ "recurring_id": rid, "invoice_id": inv, "run_date": date.to_string() }),
    )
    .await;
    let Some(version) = version else { return Ok(RunOutcome::Created { invoice: inv, issued: false, send: None }) };
    issue_run(st, ctx, rid, &data, (inv, date, version), today, terms).await
}

/// The invoice a run made, the run's date, and the version of the draft it left.
type MadeRun = (Uuid, Date, OffsetDateTime);

/// The runs of a schedule (not paused) cut off before they were issued, each with what it was going to do. One that no longer
/// fits is left to a person, and the schedule says so: its draft or the schedule's automatic steps changed since, or the
/// invoice is issued and may not have been sent. A draft in the trash or with an approval request is somebody's already.
async fn cut_off(st: &AppState, ctx: &CompanyCtx, rid: Uuid) -> AppResult<Vec<(RecurringData, MadeRun)>> {
    let rows = sqlx::query(
        "SELECT i.id, rr.run_date, rr.issuing, rr.plan_enc, r.data, i.status, i.updated_at = rr.issuing AS untouched, \
         (i.deleted_at IS NOT NULL OR EXISTS \
          (SELECT 1 FROM approval_requests a WHERE a.company_id = $2 AND a.record_id = i.id)) AS taken \
         FROM recurring_runs rr JOIN recurring r ON r.id = rr.recurring_id JOIN invoices i ON i.id = rr.invoice_id \
         WHERE r.id = $1 AND r.company_id = $2 AND NOT r.paused AND rr.issuing IS NOT NULL ORDER BY rr.run_date",
    )
    .bind(rid)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let (inv, date): (Uuid, Date) = (r.get("id"), r.get("run_date"));
        let now: RecurringData = open_doc(&ctx.dek, "recurring", rid, &r.get::<Vec<u8>, _>("data"))?;
        let plan: Option<RecurringData> = r
            .get::<Option<Vec<u8>>, _>("plan_enc")
            .map(|p| open_doc(&ctx.dek, "recurring_runs", inv, &p))
            .transpose()?;
        let left = match plan {
            _ if r.get("taken") => None,
            Some(p) if r.get::<String, _>("status") != "draft" => p
                .auto_send
                .then_some("the run was interrupted after its invoice was issued. Check whether the customer got it"),
            None if r.get::<String, _>("status") != "draft" => None,
            Some(p) if r.get("untouched") && now.auto_issue && (now.auto_send || !p.auto_send) => {
                out.push((p, (inv, date, r.get("issuing"))));
                continue;
            }
            _ => Some(
                "the run was interrupted, and what it was going to do is not known or no longer fits its draft invoice or \
                 the schedule. Check the draft, issue it and send it",
            ),
        };
        if let Some(message) = left {
            recurring_error(st, ctx, rid, format!("{date}: {message}"), false, None).await?;
        }
        run_done(st, rid, date).await?;
    }
    Ok(out)
}

/// An invoice planned for `date` and issued late, on `today`: its own day stays the date of supply (Decree-Law Art. 25).
/// A continuous supply is taxed on the earliest of its invoice, the due date that names and a payment (Art. 26(1)): today,
/// as what the customer paid before has a tax invoice of its own, deducted here.
/// Returns the date of supply its exchange rate is of.
fn dated_today(i: &mut InvoiceInput, date: Date, today: Date, due: Date) -> String {
    let rated_on = i.supply_date.as_ref().unwrap_or(&i.issue_date).clone();
    if i.flag(crate::pint_ae::FLAG_CONTINUOUS) {
        i.supply_date = i.flag(crate::pint_ae::FLAG_SUMMARY).then(|| today.to_string()); // a summary invoice states it
    } else if i.supply_date.is_none() {
        i.supply_date = Some(date.to_string());
    }
    (i.issue_date, i.due_date) = (today.to_string(), Some(due.to_string()));
    rated_on
}

/// Tries to issue the draft of the run of `date`. A rate nobody checked never goes to a customer by itself: that draft
/// waits, the schedule goes on.
async fn try_issue(
    st: &AppState,
    ctx: &CompanyCtx,
    rid: Uuid,
    date: Date,
    draft: &invoices::Stored,
    version: OffsetDateTime,
) -> AppResult<bool> {
    if draft.doc.rate_unchecked {
        let message = format!(
            "{date}: no Central Bank rate for {} was found. Check the exchange rate of the draft invoice and issue it",
            draft.doc.input.currency
        );
        recurring_error(st, ctx, rid, message, false, None).await?;
        return Ok(false);
    }
    let request = invoices::IssueIn { updated_at: Some(rfc3339(version)), ..Default::default() };
    Box::pin(invoices::issue_or_submit(st, ctx, draft.id, request)).await.map(|s| s.issued())
}

/// The run was tried, whatever came of it: what is left to do is a person's from here on.
async fn run_done(st: &AppState, rid: Uuid, date: Date) -> AppResult<()> {
    sqlx::query("UPDATE recurring_runs SET issuing = NULL, plan_enc = NULL WHERE recurring_id = $1 AND run_date = $2")
        .bind(rid)
        .bind(date)
        .execute(&st.db)
        .await?;
    Ok(())
}

/// Issues the draft a run made, as `data` said when it was made and only the version it left.
async fn issue_run(
    st: &AppState,
    ctx: &CompanyCtx,
    rid: Uuid,
    data: &RecurringData,
    (inv, date, version): MadeRun,
    today: Date,
    terms: u32,
) -> AppResult<RunOutcome> {
    // The company's approval rules apply to a run as to the member who set the schedule up: the draft then waits.
    let ctx = &on_behalf(st, ctx, data).await?;
    // The draft's own mark: its schedule may name another currency by now.
    let mut draft = invoices::load(st, ctx, inv).await?;
    let mut attempt = try_issue(st, ctx, rid, date, &draft, version).await;
    // An e-invoice is dated the day it is issued (`invoices::issue_in_series`): a run made late after the go-live is
    // issued today (`dated_today`), due by the terms from today, at the rate of its date of supply (Decree-Law Art. 69).
    if let Err(AppError::Validation(f)) = &attempt
        && f.iter().any(|(field, code)| field == "issue_date" && *code == "must_be_today")
        && date < today
    {
        let due = due_day(st, ctx, data, terms, today).await;
        let rated_on = dated_today(&mut draft.doc.input, date, today, due);
        (draft.doc.fx_source, draft.doc.rate_unchecked) =
            invoices::generated_rate(st, ctx, &mut draft.doc.input, Some(&rated_on)).await?;
        let mut tx = ctx.begin(&st.db).await?;
        invoices::save_in(&mut tx, ctx, &mut [&mut draft]).await?;
        sqlx::query("UPDATE recurring_runs SET issuing = $3 WHERE recurring_id = $1 AND run_date = $2")
            .bind(rid)
            .bind(date)
            .bind(draft.updated_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        attempt = try_issue(st, ctx, rid, date, &draft, draft.updated_at).await;
    }
    if let Err(e) = &attempt {
        // The draft stays (linked to this run); pause so someone fixes and issues it.
        recurring_error(st, ctx, rid, format!("{date}: issuing failed: {}", describe(e)), true, None).await?;
        if let AppError::Api { code: "credit_limit_exceeded" | "credit_hold", .. } = e {
            credit_blocked(st, ctx, &data.name, rid, date).await;
        }
    }
    let send = (matches!(attempt, Ok(true)) && data.auto_send)
        .then(|| (date, SendReq { to: data.send_to.clone(), message: data.message.clone(), ..Default::default() }));
    if send.is_none() {
        run_done(st, rid, date).await?;
    }
    let Ok(issued) = attempt else { return Ok(RunOutcome::Failed) };
    Ok(RunOutcome::Created { invoice: inv, issued, send })
}

/// A recurring bill's purchase for the run of `date`, dated on it, covering its period up to the next run, due on the
/// supplier's terms: expected until the supplier's invoice confirms or replaces it, or booked when the schedule says
/// so (expense approvals apply; a closed period refuses it).
async fn run_bill(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    d: &RecurringData,
    date: Date,
) -> AppResult<crate::expenses::StoredExpense> {
    let mut b = d.bill.clone().ok_or_else(|| AppError::field("bill", "required"))?;
    b.date = date.to_string();
    b.supply_date = None; // The template's supply date belongs to the original bill.
    (b.service_start, b.service_end) = (Some(date.to_string()), period_end(d, date).map(|e| e.to_string()));
    b.normalize();
    let typed = b.exchange_rate;
    b.generated_rate(st, ctx, typed).await?;
    b.due_date = Some(crate::suppliers::due_date(st, ctx, &b).await?);
    let day = b.validate()?;
    if d.book && !crate::filings::purchase_registration(st, ctx).await?(day) {
        b.recover_nothing();
    }
    crate::ledger::check_accounts(st, ctx, &mut b, None).await?;
    let approval = if d.book && !b.rate_unchecked {
        crate::expenses::ensure_open(st, ctx, &b, None).await?;
        crate::purchasing::approval_needed(st, ctx, &b).await?.then(|| "pending".to_string())
    } else {
        Some("expected".to_string())
    };
    b.due_by_terms = approval.as_deref() == Some("expected");
    let e = crate::expenses::insert_row(&mut *tx, ctx, b, day, None, approval, Some(ctx.maker().0)).await?;
    crate::review::consider_in(tx, ctx, "expense", e.id, Some("rule")).await?;
    Ok(e)
}

/// A recurring journal for the run of `date`, with its reversal on the first day of the next month when it is an
/// accrual; it waits for approval when journals need it (`ledger::insert_journal_in`).
async fn run_journal(
    st: &AppState,
    ctx: &CompanyCtx,
    tx: &mut sqlx::PgConnection,
    d: &RecurringData,
    date: Date,
) -> AppResult<(Uuid, bool)> {
    let mut j = d.journal.clone().ok_or_else(|| AppError::field("journal", "required"))?;
    j.date = date.to_string();
    let reversal = match d.reverse {
        true => Some(JournalData {
            date: next_month(date).ok_or_else(|| AppError::field("start_date", "out_of_range"))?.to_string(),
            reference: j.reference.clone(),
            memo: format!("Reversal: {}", j.memo).chars().take(300).collect(),
            lines: j
                .lines
                .iter()
                .map(|l| crate::ledger::JournalLine { debit: l.credit, credit: l.debit, ..l.clone() })
                .collect(),
            ..Default::default()
        }),
        false => None,
    };
    let run = crate::ledger::insert_journal_in(st, ctx, tx, &j, reversal.as_ref()).await?;
    crate::review::consider_in(tx, ctx, "journal", run.0, Some("rule")).await?;
    Ok(run)
}

/// Tells the owners and admins that a recurring invoice was held back by its customer's credit limit or hold (its
/// draft kept, the schedule paused), instead of leaving it to be noticed in the list.
async fn credit_blocked(st: &AppState, ctx: &CompanyCtx, name: &str, rid: Uuid, date: Date) {
    let to: Vec<String> = match sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.role IN ('owner', 'admin')",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await
    {
        Ok(to) if !to.is_empty() => to,
        _ => return,
    };
    let link = format!("{}/c/{}/recurring/{rid}", st.cfg.public_url.trim_end_matches('/'), ctx.id);
    let subject = format!("Recurring invoice held: credit limit / الفواتير المتكررة المعلقة: الحد الائتماني ({name})");
    let body = format!(
        "The recurring invoice \"{name}\" of {date} was not issued: it would take the customer past its credit limit, \
         or the customer is on credit hold. The draft is kept and the schedule is paused. Review it here:\n{link}\n\n\
         لم يتم إصدار الفاتورة المتكررة \"{name}\" الخاصة بـ {date}: لأن ذلك سيؤدي إلى تجاوز العميل لحد الائتمان المسموح به، أو لأن حساب العميل موقوف مؤقتًا. يتم الاحتفاظ بالمسودة ويتم إيقاف الجدول مؤقتًا. راجعها هنا:\n{link}{}",
        crate::mail::FOOTER
    );
    crate::mail::send_later_with(crate::smtp::mailer(st, ctx).await.ok().flatten(), to, subject, body);
}

async fn run_recurring(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let today = invoices::today();
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM recurring r WHERE company_id = $1 AND NOT paused AND (next_run <= $2 \
         OR EXISTS (SELECT 1 FROM recurring_runs x WHERE x.recurring_id = r.id AND x.issuing IS NOT NULL))",
    )
    .bind(ctx.id)
    .bind(today)
    .fetch_all(&st.db)
    .await?;
    let mut done = Done::default();
    if !due.is_empty() {
        let terms = ctx.profile(&st.db).await?.payment_terms_days;
        for rid in due {
            // Held by another visit: that one is making its invoices, none of them was cut off.
            let Some(lease) = crate::try_lock(&st.db, &format!("recurring:{rid}")).await? else { continue };
            let run = run_schedule(st, ctx, rid, today, terms, &mut done).await;
            lease.release().await;
            run?;
        }
    }
    Ok(json!({ "created": done.created, "issued": done.issued, "sent": done.sent, "failed": done.failed }))
}

#[derive(Default)]
struct Done {
    created: u32,
    issued: u32,
    sent: u32,
    failed: u32,
}

/// Issues what an earlier visit of one schedule was cut off from issuing, then makes the runs due.
async fn run_schedule(
    st: &AppState,
    ctx: &CompanyCtx,
    rid: Uuid,
    today: Date,
    terms: u32,
    done: &mut Done,
) -> AppResult<()> {
    let cut = cut_off(st, ctx, rid).await?;
    for n in 0..cut.len() + CATCH_UP_LIMIT {
        let resume = cut.get(n);
        let outcome = match resume {
            Some((plan, run)) => issue_run(st, ctx, rid, plan, *run, today, terms).await?,
            None => run_once(st, ctx, rid, today, terms).await?,
        };
        match outcome {
            RunOutcome::Idle => break,
            RunOutcome::Skipped => {}
            RunOutcome::Failed => {
                done.failed += 1;
                break;
            }
            RunOutcome::Created { invoice, issued, send } => {
                done.created += u32::from(resume.is_none());
                done.issued += u32::from(issued);
                let Some((date, req)) = send else { continue };
                let outcome = match deliver(st, ctx, DocKind::Invoice, invoice, &req, "recurring").await {
                    Ok((log, customer, _)) => {
                        insert_log(st, ctx, "invoice", invoice, customer, None, &log).await?;
                        log.error
                    }
                    Err(e) => Some(describe(&e)),
                };
                run_done(st, rid, date).await?;
                match outcome {
                    None => done.sent += 1,
                    Some(err) => {
                        done.failed += 1;
                        // Keep running; just tell the owner why this invoice was not emailed.
                        let error = format!("Invoice created but not emailed: {err}");
                        recurring_error(st, ctx, rid, error, false, None).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Payment reminders (dunning)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Reminders {
    pub enabled: bool,
    /// Days after the due date of settings saved before levels: each is a level with the standard text. Saved settings
    /// list the levels after the due date here too.
    pub offsets: Vec<u32>,
    /// Put first in every reminder.
    pub message: Option<String>,
    /// The levels (docs/SALES.md "Payment reminders"), by days from the due date.
    pub levels: Vec<Level>,
}

impl Default for Reminders {
    fn default() -> Self {
        Self { enabled: false, offsets: vec![3, 14, 30], message: None, levels: Vec::new() }
    }
}

/// One dunning level: reached `days` after an invoice's due date (negative: before it, a reminder that a payment
/// falls due; 0 on the day).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Level {
    pub days: i32,
    /// Instead of the standard subject.
    pub subject: Option<String>,
    /// Put first in the English and the Arabic part (after `Reminders::message`).
    pub message_en: Option<String>,
    pub message_ar: Option<String>,
    /// Attach the customer's open items (a statement as at the day of the reminder).
    pub attach_statement: bool,
    /// Escalation: the customer goes on credit hold when this level goes out (docs/STATEMENTS.md "Credit control").
    pub hold: bool,
}

/// A level's claim in the log of an invoice: `overdue_14` (as reminders were always logged), `before_3`, `before_0`.
fn stage(days: i32) -> String {
    if days > 0 { format!("overdue_{days}") } else { format!("before_{}", -days) }
}

/// An open invoice, the level it reached and the day what is open fell due (`InvoiceDoc::due_on`).
type Reached<'a> = (&'a Stored, &'a Level, Date);

/// Its claim of the level: released retention has a due date of its own, so the levels sent for the invoice itself do not
/// silence it.
fn claim((s, l, due): &Reached) -> String {
    let own = s.doc.input.due_date.as_deref().and_then(v::parse_date) == Some(*due);
    if own { stage(l.days) } else { format!("{}:{due}", stage(l.days)) }
}

impl Reminders {
    /// The levels in force, by days (settings saved before levels: their offsets).
    pub fn levels(&self) -> Vec<Level> {
        let mut out: Vec<Level> = if self.levels.is_empty() {
            self.offsets
                .iter()
                .map(|d| Level { days: i32::try_from(*d).unwrap_or(i32::MAX), ..Default::default() })
                .collect()
        } else {
            self.levels.clone()
        };
        out.sort_by_key(|l| l.days);
        out.dedup_by_key(|l| l.days);
        out
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SalesSettings {
    pub reminders: Reminders,
    /// Monthly statements to customers (docs/STATEMENTS.md).
    pub statements: crate::statements::StatementRun,
    /// Credit limits checked on issue and confirmation (docs/STATEMENTS.md "Credit control").
    pub credit: crate::statements::CreditControl,
}

/// The company's sales settings (defaults when never saved).
pub(crate) async fn settings_of(st: &AppState, ctx: &CompanyCtx) -> AppResult<SalesSettings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM sales_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    Ok(match data {
        Some(d) => open_doc(&ctx.dek, "sales_settings", ctx.id, &d)?,
        None => SalesSettings::default(),
    })
}

async fn settings_json(st: &AppState, ctx: &CompanyCtx, s: &SalesSettings) -> AppResult<Value> {
    let mut reminders = json!(s.reminders);
    reminders["levels"] = json!(s.reminders.levels());
    Ok(json!({ "reminders": reminders, "statements": s.statements, "credit": s.credit,
               "email_enabled": crate::smtp::enabled(st, ctx.id).await? }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let s = settings_of(&st, &ctx).await?;
    Ok(Json(settings_json(&st, &ctx, &s).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<SalesSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    let levels = s.reminders.levels();
    if levels.len() > 6 {
        e.add("reminders.levels", "too_long");
    }
    for (i, l) in levels.iter().enumerate() {
        if !(-30..=365).contains(&l.days) {
            e.add(format!("reminders.levels.{i}.days"), "out_of_range");
        }
        e.opt_text(&format!("reminders.levels.{i}.subject"), &l.subject, 200);
        e.opt_text(&format!("reminders.levels.{i}.message_en"), &l.message_en, 2000);
        e.opt_text(&format!("reminders.levels.{i}.message_ar"), &l.message_ar, 2000);
    }
    if s.reminders.enabled && levels.is_empty() {
        e.add("reminders.levels", "required");
    }
    e.opt_text("reminders.message", &s.reminders.message, 2000);
    s.statements.validate(&mut e);
    if !["off", "warn", "block"].contains(&s.credit.mode.as_str()) {
        e.add("credit.mode", "invalid");
    }
    e.finish()?;
    s.reminders.offsets = levels.iter().filter_map(|l| u32::try_from(l.days).ok().filter(|d| *d > 0)).collect();
    s.reminders.levels = levels;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO sales_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "sales_settings", ctx.id, &s))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "sales.settings_updated",
        json!({ "reminders": s.reminders.enabled, "statements": s.statements.enabled, "credit": s.credit.mode }),
    )
    .await;
    Ok(Json(settings_json(&st, &ctx, &s).await?))
}

/// An invoice a reminder letter lists.
struct Reminded {
    number: String,
    currency: String,
    total: Decimal,
    balance: Decimal,
    due: String,
    /// Days after the due date (negative: before it).
    days: i64,
    url: String,
    pay_url: Option<String>,
}

/// `n` of something in Arabic: the noun's form for one, for two, from 3 to 10 and from 11.
fn counted_ar(n: i64, [one, two, few, many]: [&str; 4]) -> String {
    match (n, n % 100) {
        (1, _) => one.into(),
        (2, _) => two.into(),
        (_, 3..=10) => format!("{n} {few}"),
        _ => format!("{n} {many}"),
    }
}
const INVOICES_AR: [&str; 4] = ["فاتورة واحدة", "فاتورتين", "فواتير", "فاتورة"];

fn when(r: &Reminded) -> (String, String) {
    let n = r.days.abs();
    let days = if n == 1 { "1 day".into() } else { format!("{n} days") };
    let days_ar = counted_ar(n, ["يوم واحد", "يومين", "أيام", "يومًا"]);
    match r.days {
        1.. => (format!("{days} ago"), format!("منذ {days_ar}")),
        0 => ("today".into(), "اليوم".into()),
        _ => (format!("in {days}"), format!("بعد {days_ar}")),
    }
}

/// What one reminder letter says, in English and Arabic: one invoice as reminders always said it, several as a list with
/// what is due per currency. `more`: the currency and balance of invoices it counts without listing them. `credits`: what
/// the customer is owed per currency, not applied to an invoice yet. `lead`: the general and the level's message, per
/// language.
#[allow(clippy::too_many_arguments)]
fn letter(
    company: &str,
    list: &[Reminded],
    more: &[(String, Decimal)],
    credits: &BTreeMap<String, Decimal>,
    lead: (String, String),
    subject: Option<&str>,
    statement: bool,
    lang: &str,
) -> (String, String) {
    let c = company;
    let (mut en, mut ar) = (Vec::new(), Vec::new());
    let (subject_en, subject_ar);
    let credit: Vec<String> = credits.iter().map(|(currency, x)| format!("{currency} {}", grouped(*x))).collect();
    if let ([r], []) = (list, more) {
        let (n, total, b, d) = (
            &r.number,
            format!("{} {}", r.currency, grouped(r.total)),
            format!("{} {}", r.currency, grouped(r.balance)),
            human_date(&r.due),
        );
        let (w_en, w_ar) = when(r);
        if r.days > 0 {
            subject_en = format!("Reminder: invoice {n} from {c} is overdue");
            subject_ar = format!("تذكير: الفاتورة {n} من {c} متأخرة السداد");
            en.push(format!("This is a friendly reminder that invoice {n} for {total} was due on {d} ({w_en}). The balance due is {b}."));
            ar.push(format!(
                "هذا تذكير ودي بأن الفاتورة {n} بمبلغ {total} استحقت في {d} ({w_ar}). الرصيد المستحق هو {b}."
            ));
        } else {
            subject_en = format!("Reminder: invoice {n} from {c} is due on {d}");
            subject_ar = format!("تذكير: الفاتورة {n} الصادرة عن {c} مستحقة الدفع في {d}");
            en.push(format!("This is a friendly reminder that invoice {n} for {total} is due on {d} ({w_en}). The balance due is {b}."));
            ar.push(format!(
                "هذا تذكير ودي بأن الفاتورة {n} بمبلغ {total} تستحق في {d} ({w_ar}). الرصيد المستحق هو {b}."
            ));
        }
        if !credit.is_empty() {
            en.push(format!("Credit on your account not used yet: {}.", credit.join("; ")));
            ar.push(format!("رصيد دائن في حسابكم لم يُستخدم بعد: {}.", credit.join("؛ ")));
        }
        en.push("If you have already paid, please ignore this message.".into());
        ar.push("إذا كنتم قد سددتم المبلغ، يرجى تجاهل هذه الرسالة.".into());
        en.push(format!("\nView, print or download: {}", r.url));
        ar.push(format!("\nللعرض أو الطباعة أو التنزيل: {}", r.url));
        if let Some(p) = &r.pay_url {
            en.push(format!("Pay online: {p}"));
            ar.push(format!("الدفع عبر الإنترنت: {p}"));
        }
        en.push("A PDF copy is attached.".into());
        ar.push("نسخة PDF مرفقة.".into());
    } else {
        let k = list.len() + more.len();
        subject_en = format!("Payment reminder: {k} invoices from {c}");
        let invoices_ar = counted_ar(k as i64, INVOICES_AR);
        subject_ar = format!("تذكير بالدفع: {invoices_ar} من {c}");
        en.push(format!("This is a friendly reminder about {k} invoices on your account with {c}:"));
        ar.push(format!("هذا تذكير ودي بشأن {invoices_ar} على حسابكم لدى {c}:"));
        let mut due: BTreeMap<&str, Decimal> = BTreeMap::new();
        for r in list {
            let (w_en, w_ar) = when(r);
            let (d, b) = (human_date(&r.due), format!("{} {}", r.currency, grouped(r.balance)));
            en.push(format!("• {}: {b} due on {d} ({w_en}) {}", r.number, r.url));
            ar.push(format!("• {}: {b} مستحق في {d} ({w_ar}) {}", r.number, r.url));
            *due.entry(&r.currency).or_default() += r.balance;
        }
        if !more.is_empty() {
            en.push(format!("… and {} more, listed on your statement.", more.len()));
            let rest = counted_ar(more.len() as i64, INVOICES_AR);
            ar.push(format!("… إضافةً إلى {rest} غيرها مدرجة في كشف حسابكم."));
            for (currency, balance) in more {
                *due.entry(currency).or_default() += *balance;
            }
        }
        let total: Vec<String> = due.iter().map(|(cur, x)| format!("{cur} {}", grouped(*x))).collect();
        en.push(format!("\nTotal due: {}.", total.join("; ")));
        ar.push(format!("\nالمبلغ الإجمالي المستحق: {}.", total.join("؛ ")));
        if !credit.is_empty() {
            en.push(format!("Credit on your account not used yet: {}.", credit.join("; ")));
            ar.push(format!("رصيد دائن في حسابكم لم يُستخدم بعد: {}.", credit.join("؛ ")));
        }
        en.push("If you have already paid, please ignore this message. PDF copies are attached.".into());
        ar.push("إذا كنتم قد سددتم المبلغ، يرجى تجاهل هذه الرسالة. نسخ PDF مرفقة.".into());
    }
    if statement {
        en.push("Your statement of open items is attached.".into());
        ar.push("مرفق كشف حسابكم بالبنود المفتوحة.".into());
    }
    let with = |lead: &str, body: Vec<String>| {
        let lead = if lead.is_empty() { String::new() } else { format!("{lead}\n\n") };
        format!("{lead}{}\n\n{c}", body.join("\n"))
    };
    let (en, ar) = (with(&lead.0, en), with(&lead.1, ar));
    let (subject_en, subject_ar) = match subject {
        Some(s) => (s.to_string(), s.to_string()),
        None => (subject_en, subject_ar),
    };
    match lang {
        "en" => (subject_en, en),
        "ar" => (subject_ar, ar),
        _ if subject.is_some() => (subject_en, format!("{en}\n\n———\n\n{ar}")),
        _ => (format!("{subject_en} / {subject_ar}"), format!("{en}\n\n———\n\n{ar}")),
    }
}

/// The reminders a customer gets now, as one letter: `list` every open invoice that reached a level (invoice, the level
/// it reached), `new` those whose level was not sent yet. Claims the letter (`dunning:{day}` on the customer: two runs
/// at once send it once) and each new level, sends, logs the outcome on all of them. `None`: another run sent it.
#[allow(clippy::too_many_arguments)]
async fn remind(
    st: &AppState,
    ctx: &CompanyCtx,
    mailer: Option<&crate::mail::Mailer>,
    c: &Customer,
    email: &str,
    template: Option<crate::messengers::Template>,
    list: &[Reached<'_>],
    new: &[Reached<'_>],
    credits: &BTreeMap<String, Decimal>,
    general: Option<&str>,
) -> AppResult<Option<bool>> {
    let today = invoices::today();
    let level = new.iter().map(|x| x.1).max_by_key(|l| l.days).expect("something new");
    let pending = EmailLog {
        to: vec![email.to_string()],
        origin: if template.is_some() { "whatsapp" } else { "dunning" }.into(),
        at: now(),
        ..Default::default()
    };
    let Some(letter_id) =
        insert_log(st, ctx, "customer", c.id, Some(c.id), Some(&format!("dunning:{today}")), &pending).await?
    else {
        return Ok(None);
    };
    let invoice_log = EmailLog { origin: "reminder".into(), ..pending.clone() };
    let mut claims = Vec::new();
    for x in new {
        if let Some(id) = insert_log(st, ctx, "invoice", x.0.id, Some(c.id), Some(&claim(x)), &invoice_log).await? {
            claims.push(id);
        }
    }
    if claims.is_empty() {
        // A run of the day before took these levels meanwhile (two runs across midnight): nothing new to send.
        sqlx::query("DELETE FROM sales_emails WHERE id = $1 AND company_id = $2")
            .bind(letter_id)
            .bind(ctx.id)
            .execute(&st.db)
            .await?;
        return Ok(None);
    }
    // Shares, PDFs and the text; at most 20 invoices in one letter (the oldest due first), the others counted in it and
    // listed on the statement, attached then whatever the level says.
    let mut shown: Vec<&Reached> = list.iter().collect();
    shown.sort_by(|a, b| (a.2, &a.0.number).cmp(&(b.2, &b.0.number)));
    let more: Vec<(String, Decimal)> =
        shown.iter().skip(20).map(|(s, ..)| (s.doc.input.currency.clone(), s.doc.totals().due)).collect();
    let statement = level.attach_statement || !more.is_empty();
    let (mut reminded, mut attachments) = (Vec::new(), Vec::new());
    let mut company = String::new();
    let mut reply = None;
    let built: AppResult<()> = async {
        for (s, _, due) in shown.iter().take(20) {
            let doc = load_doc(st, ctx, DocKind::Invoice, s.id).await?;
            if template.is_some() {
                company = doc.seller.display_name().to_owned();
                attachments.push((doc.print.filename(), "application/pdf".into(), render_pdf(doc.print).await?));
                continue;
            }
            let link = ensure_share(st, ctx, &doc).await?;
            (company, reply) = (doc.seller.display_name().to_string(), doc.seller.email.clone());
            if attachments.len() < 10 {
                attachments.push((
                    doc.print.filename(),
                    "application/pdf".to_string(),
                    render_pdf(doc.print.clone()).await?,
                ));
            }
            reminded.push(Reminded {
                number: doc.number.clone(),
                currency: doc.currency.clone(),
                total: doc.total,
                balance: doc.balance.unwrap_or(doc.total),
                due: due.to_string(),
                days: (today - *due).whole_days(),
                url: link.url,
                pay_url: doc.pay_url.clone(),
            });
        }
        if statement {
            let pay = crate::virtual_accounts::pay_to(st, ctx).await?;
            let s = crate::statements::customer_statement(
                &invoices::load_all(st, ctx).await?,
                c,
                today,
                today,
                pay.get(&c.id),
            );
            let pdf = crate::statements::pdf(&company, &s, "open").await?;
            attachments.push((format!("Statement-{today}.pdf"), "application/pdf".to_string(), pdf));
        }
        Ok(())
    }
    .await;
    let lead = |m: &Option<String>| [general, m.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("\n\n");
    let sent = match built {
        Err(e) => Err(describe(&e)),
        Ok(()) if let Some(t) = template => {
            let pdfs = attachments.iter_mut().map(|(name, _, bytes)| (name.clone(), std::mem::take(bytes))).collect();
            t.send(st, ctx, c.id, letter_id, &company, pdfs)
                .await
                .map(|_| "Payment reminder".into())
                .map_err(|_| "WhatsApp delivery failed".to_owned())
        }
        Ok(()) => {
            let (subject, body) = letter(
                &company,
                &reminded,
                &more,
                credits,
                (lead(&level.message_en), lead(&level.message_ar)),
                level.subject.as_deref(),
                statement,
                "both",
            );
            let out = Outgoing {
                to: vec![email.to_string()],
                cc: Vec::new(),
                reply_to: reply.or_else(|| Some(ctx.auth.email.clone())),
                from_name: Some(company.clone()),
                subject,
                body,
                attachments: attachments.clone(),
            };
            mailer.ok_or_else(email_off)?.send_full(&out).await.map(|_| out.subject)
        }
    };
    if let Err(e) = &sent {
        tracing::warn!("payment reminder to customer {} failed: {e}", c.id);
    }
    let log = EmailLog {
        subject: sent.as_ref().cloned().unwrap_or_default(),
        ok: sent.is_ok(),
        error: sent.as_ref().err().cloned(),
        attachments: attachments.into_iter().map(|a| a.0).collect(),
        ..pending
    };
    update_log(st, ctx, letter_id, &log).await?;
    for id in claims {
        update_log(st, ctx, id, &EmailLog { origin: "reminder".into(), ..log.clone() }).await?;
    }
    ctx.audit(
        &st.db,
        "sales.reminder",
        json!({ "customer_id": c.id, "level": level.days, "invoices": list.len(), "ok": log.ok }),
    )
    .await;
    if log.ok && level.hold && !c.data.credit_hold {
        customers::set_credit_hold(st, ctx, c.id, true).await?;
    }
    Ok(Some(log.ok))
}

/// Emails customers about invoices due and overdue (docs/SALES.md "Payment reminders"): each open invoice reaches the
/// latest level its days from the due date allow (no burst of three letters for an invoice found 40 days late); a
/// level is sent once per invoice; a customer gets one letter at the highest level any of its invoices just reached,
/// listing every invoice that reached a level. Paused customers and invoices get nothing.
async fn run_reminders(st: &AppState, ctx: &CompanyCtx, settings: &Reminders) -> AppResult<Value> {
    let levels = settings.levels();
    if !settings.enabled || levels.is_empty() {
        return Ok(json!({ "sent": 0, "failed": 0 }));
    }
    let mailer = crate::smtp::mailer(st, ctx).await?;
    let today = invoices::today();
    let all = invoices::load_all(st, ctx).await?;
    let mut by: BTreeMap<Uuid, Vec<Reached>> = BTreeMap::new();
    for s in all.iter().filter(|s| s.kind == "invoice" && s.issued()) {
        let open = s.doc.totals().due;
        let (Some(due), Some(customer)) = (s.doc.due_on(open, today), s.doc.input.customer_id) else {
            continue;
        };
        if open <= Decimal::ZERO || s.doc.dunning_pause.as_ref().is_some_and(|p| p.active(today)) {
            continue;
        }
        let days = (today - due).whole_days();
        if let Some(level) = levels.iter().rev().find(|l| days >= i64::from(l.days)) {
            by.entry(customer).or_default().push((s, level, due));
        }
    }
    if by.is_empty() {
        return Ok(json!({ "sent": 0, "failed": 0 }));
    }
    let done: std::collections::HashSet<(Uuid, String)> = sqlx::query_as(
        "SELECT doc_id, stage FROM sales_emails WHERE company_id = $1 AND doc_kind = 'invoice' AND stage IS NOT NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    let customers = invoices::customer_map(st, ctx).await?;
    let (mut sent, mut failed) = (0, 0);
    for (id, list) in by {
        let Some(c) = customers.get(&id) else { continue }; // deleted: nobody to write to
        if c.data.dunning_pause.as_ref().is_some_and(|p| p.active(today)) {
            continue;
        }
        let frozen = list.iter().find_map(|(s, ..)| s.doc.customer.as_ref().and_then(|c| c.data.email.clone()));
        let template = crate::messengers::template(st, ctx, c, "reminder").await?;
        let Some(email) =
            template.as_ref().map(|t| t.phone.clone()).or_else(|| mailer.as_ref().and(c.data.email.clone().or(frozen)))
        else {
            continue;
        };
        let new: Vec<Reached> = list.iter().copied().filter(|x| !done.contains(&(x.0.id, claim(x)))).collect();
        if new.is_empty() {
            continue;
        }
        // Credit notes, overpayments and advances as on the statement of open items.
        let mut credits: BTreeMap<String, Decimal> = BTreeMap::new();
        for s in all.iter().filter(|s| s.doc.input.customer_id == Some(id)) {
            if let Some(i) = crate::statements::invoice_item(s, today, false, &[30]).filter(|i| i.open < Decimal::ZERO)
            {
                *credits.entry(i.currency).or_default() -= i.open;
            }
        }
        let general = settings.message.as_deref();
        match remind(st, ctx, mailer.as_deref(), c, &email, template, &list, &new, &credits, general).await? {
            Some(true) => sent += 1,
            Some(false) => failed += 1,
            None => {}
        }
    }
    Ok(json!({ "sent": sent, "failed": failed }))
}

/// Due work for this company: recurring invoices first (so new invoices can be emailed), then payment reminders and
/// monthly statements.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let settings = settings_of(st, ctx).await?;
    trim_shares(st, ctx).await?;
    // Safe on several instances at once: each recurring run, reminder and statement is claimed by a row insert.
    let recurring = run_recurring(st, ctx).await?;
    crate::payments::retire_stale_links(st, ctx).await?;
    let reminders = run_reminders(st, ctx, &settings.reminders).await?;
    let statements = crate::statements::automate(st, ctx, &settings.statements).await.unwrap_or_else(|e| {
        tracing::warn!("monthly statements not sent: {e:?}");
        json!({ "error": "statements" })
    });
    Ok(json!({ "recurring": recurring, "reminders": reminders, "statements": statements }))
}

// ---------------------------------------------------------------------------
// WhatsApp and reminder pauses
// ---------------------------------------------------------------------------

/// "Send on WhatsApp" (docs/SALES.md "WhatsApp"): the document's customer link (made or refreshed) and the customer's
/// phone, for the `wa.me` link the member's browser opens with a short bilingual text (`web/src/lib/sales.ts`). Nothing
/// is sent from the server; the send is logged with the document's emails and on the customer's timeline.
pub(crate) async fn whatsapp(
    st: &AppState,
    ctx: &CompanyCtx,
    kind: DocKind,
    id: Uuid,
    shown: &v::Shown,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    let doc = load_doc(st, ctx, kind, id).await?;
    v::check_seen(v::version(&shown.updated_at)?, doc.version)?;
    let link = ensure_share(st, ctx, &doc).await?;
    let phone = doc.print.buyer.as_ref().and_then(|c| c.data.phone.clone());
    let log = EmailLog {
        to: phone.clone().into_iter().collect(),
        origin: "whatsapp".into(),
        ok: true,
        by: Some(ctx.auth.name.clone()),
        share_id: Some(link.id),
        at: now(),
        ..Default::default()
    };
    insert_log(st, ctx, kind.as_str(), id, buyer(&doc), None, &log).await?;
    ctx.audit(&st.db, "sales.whatsapp", json!({ "doc_kind": kind.as_str(), "doc_id": id })).await;
    // One amount: what is still due on an invoice, else the total (a credit note's asks for nothing: `kind`); a delivery
    // note has none.
    let amount = (kind != DocKind::Delivery).then(|| doc.balance.unwrap_or(doc.total));
    let shown = if doc.credit { "credit_note" } else { kind.as_str() };
    Ok(Json(json!({
        "kind": shown, "url": link.url, "phone": phone, "number": doc.number, "company": doc.seller.display_name(),
        "currency": doc.currency, "amount": amount, "date": doc.date, "pay_url": doc.pay_url,
    })))
}

async fn whatsapp_invoice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    whatsapp(&st, &ctx, DocKind::Invoice, id, &shown).await
}

async fn whatsapp_quote(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    whatsapp(&st, &ctx, DocKind::Quote, id, &shown).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RemindersIn {
    /// None (or `null`): reminders go out again.
    pause: Option<customers::DunningPause>,
}

/// Pauses or resumes payment reminders for one issued invoice (a dispute, a promise to pay).
async fn pause_reminders(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RemindersIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    if let Some(p) = &req.pause {
        p.validate(&mut e, "pause.");
    }
    e.finish()?;
    let mut s = invoices::load(&st, &ctx, id).await?;
    if !s.issued() || s.kind != "invoice" {
        return Err(AppError::conflict("not_issued", "Only issued invoices get payment reminders"));
    }
    s.doc.dunning_pause = req.pause;
    invoices::save(&st, &ctx, &mut s).await?;
    ctx.audit(&st.db, "invoice.reminders_paused", json!({ "invoice_id": id, "paused": s.doc.dunning_pause.is_some() }))
        .await;
    Ok(Json(s.to_json(None)))
}

// ---------------------------------------------------------------------------
// Tools for the assistant and MCP
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub(crate) fn lines_schema() -> Value {
    json!({ "type": "array", "items": crate::agent::line_schema() })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_quotes",
        description: "List quotes (estimates) with number, status (draft, sent, accepted, declined, expired, converted), customer and total.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "status": { "type": "string" } }), &[]),
    },
    Tool {
        name: "create_quote",
        description: "Create a draft quote for a customer (find the customer id with search_customers). Quotes are not tax documents.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "customer_id": { "type": "string" },
                    "lines": lines_schema(),
                    "valid_until": { "type": "string", "description": "YYYY-MM-DD, default in 30 days" },
                    "currency": { "type": "string" },
                    "exchange_rate": { "type": "string" },
                    "notes": { "type": "string" },
                    "terms": { "type": "string" }
                }),
                &["customer_id", "lines"],
            )
        },
    },
    Tool {
        name: "convert_quote_to_invoice",
        description: "Turn a quote into an invoice draft dated today (by quote id or number, e.g. QUO-00003).",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "quote": { "type": "string" }, "another": { "type": "boolean", "description": "true only after the user confirmed a further document for a sale that has an invoice or a sales order already" } }),
                &["quote"],
            )
        },
    },
    Tool {
        name: "send_invoice_email",
        description: "Email an issued invoice to the customer with a secure view-and-pay link and the e-invoice XML attached.",
        access: Access::Critical,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "invoice": { "type": "string", "description": "id or number, e.g. INV-00004" },
                    "to": { "type": "array", "items": { "type": "string" }, "description": "default: the customer's email" },
                    "message": { "type": "string" }
                }),
                &["invoice"],
            )
        },
    },
    Tool {
        name: "send_quote_email",
        description: "Email a quote to the customer with a secure view link; marks it as sent.",
        access: Access::Critical,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "quote": { "type": "string" },
                    "to": { "type": "array", "items": { "type": "string" } },
                    "message": { "type": "string" }
                }),
                &["quote"],
            )
        },
    },
    Tool {
        name: "list_recurring",
        description: "List recurring invoice schedules: customer, frequency, next run date, paused, totals.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "create_recurring_invoice",
        description: "Schedule an invoice that repeats (weekly, monthly, quarterly, yearly). Runs are created when the app is opened. \
                      auto_issue issues each invoice; auto_send (needs auto_issue) emails it to the customer.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({
                    "customer_id": { "type": "string" },
                    "lines": lines_schema(),
                    "frequency": { "type": "string", "enum": FREQUENCIES },
                    "interval": { "type": "integer", "description": "every N periods, default 1" },
                    "start_date": { "type": "string", "description": "first invoice date YYYY-MM-DD, default today" },
                    "end_date": { "type": "string" },
                    "max_runs": { "type": "integer" },
                    "auto_issue": { "type": "boolean" },
                    "auto_send": { "type": "boolean" },
                    "name": { "type": "string" },
                    "currency": { "type": "string" }
                }),
                &["customer_id", "lines", "frequency"],
            )
        },
    },
    Tool {
        name: "pause_recurring",
        description: "Pause or resume a recurring invoice schedule by id.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(json!({ "recurring": { "type": "string" }, "paused": { "type": "boolean" } }), &["recurring", "paused"])
        },
    },
];

pub(crate) fn text(input: &Value, key: &str) -> Option<String> {
    match &input[key] {
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn strings(input: &Value, key: &str) -> Vec<String> {
    match &input[key] {
        Value::String(s) => s.split([',', ';']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).collect(),
        _ => Vec::new(),
    }
}

/// The card of `send_quote_email`: the quote, every address (written into the input) and the text.
pub(crate) async fn describe_quote_email(st: &AppState, ctx: &CompanyCtx, input: &mut Value) -> AppResult<String> {
    let q = find_quote(st, ctx, &text(input, "quote").unwrap_or_default()).await?;
    input["quote"] = json!(q.id);
    input["updated_at"] = json!(rfc3339(q.updated_at));
    let buyer = quote_print(st, ctx, &q).await?.buyer;
    let to = crate::agent::recipients(input, buyer.and_then(|c| c.data.email));
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let customers = invoices::customer_map(st, ctx).await?;
    let (currency, total) = (&q.doc.input.currency, q.totals().tax_inclusive);
    let letter = crate::agent::letter(&to, text(input, "message"));
    Ok(format!("Send quote email: {}, {currency} {total}, {},{letter}", q.number, q.customer_name(&customers)))
}

fn cadence(frequency: &str, interval: u64) -> String {
    let unit = match frequency {
        "weekly" => "week",
        "quarterly" => "quarter",
        "yearly" => "year",
        _ => "month",
    };
    match interval {
        0 | 1 => format!("every {unit}"),
        n => format!("every {n} {unit}s"),
    }
}

/// What an invoice says in words, for the card of a schedule that sends it unattended.
fn wording(t: &InvoiceInput) -> String {
    let lines: Vec<&str> = t.lines.iter().map(|l| l.description.as_str()).filter(|d| !d.is_empty()).collect();
    let part = |what: &str, v: Option<&str>| v.map(|v| format!(" {what}: \"{v}\".")).unwrap_or_default();
    let lines = (!lines.is_empty()).then(|| lines.join("; "));
    part("Lines", lines.as_deref()) + &part("Notes", t.notes.as_deref()) + &part("Terms", t.terms.as_deref())
}

/// The card of resuming a schedule: what it will do from now on, unattended.
pub(crate) async fn describe_resume(st: &AppState, ctx: &CompanyCtx, input: &mut Value) -> AppResult<String> {
    let id =
        text(input, "recurring").and_then(|x| x.parse().ok()).ok_or_else(|| AppError::field("recurring", "invalid"))?;
    let r = load_recurring(st, ctx, Some(id), "invoice").await?.pop().ok_or_else(AppError::not_found)?;
    input["updated_at"] = json!(rfc3339(r.updated_at));
    let customers = invoices::customer_map(st, ctx).await?;
    let (d, t) = (&r.data, &r.data.template);
    let customer = t.customer_id.and_then(|c| customers.get(&c));
    let to = match customer.and_then(|c| c.data.email.clone()) {
        email if d.send_to.is_empty() => email.unwrap_or_else(|| "[no address]".into()),
        _ => d.send_to.join(", "),
    };
    let total = &recurring_summary(&r, "", 0)["total"];
    let next = r.next_run.map(|d| format!(", next {d}")).unwrap_or_default();
    let message = d.message.as_ref().filter(|_| d.auto_send).map(|m| format!(" Message: \"{m}\".")).unwrap_or_default();
    Ok(format!(
        "Resume recurring invoice \"{}\": {}, {}{next}, {} {} each, VAT included. Auto-issue: {}. Auto-send by email: {}.{}{message}",
        d.name,
        customer.map_or("[unknown customer]", |c| c.data.name.as_str()),
        cadence(&d.frequency, d.interval.into()),
        t.currency,
        total.as_str().unwrap_or("[amount unknown]"),
        if d.auto_issue { "yes" } else { "no" },
        if d.auto_send { format!("yes, to {to}") } else { "no".into() },
        wording(t),
    ))
}

/// The confirmation card for a schedule that issues or emails invoices on its own: the customer, the
/// cadence, the amount and exactly what runs unattended, read from the input the tool will get (the
/// chat text around the button is the model's and proves nothing).
pub(crate) async fn describe_recurring(st: &AppState, ctx: &CompanyCtx, input: &Value) -> String {
    let (customer, email) = match text(input, "customer_id").and_then(|c| c.parse().ok()) {
        Some(id) => customers::load(&st.db, ctx, id)
            .await
            .map_or_else(|_| ("[unknown customer]".into(), None), |c| (c.data.name, c.data.email)),
        None => ("[no customer]".into(), None),
    };
    let email = email.filter(|e| !e.is_empty()).unwrap_or_else(|| "no address on file".into());
    let every =
        cadence(text(input, "frequency").as_deref().unwrap_or_default(), input["interval"].as_u64().unwrap_or(1));
    let start = text(input, "start_date").unwrap_or_else(|| invoices::today().to_string());
    let until = match (text(input, "end_date"), input["max_runs"].as_u64()) {
        (Some(end), None) => format!(" until {end}"),
        (Some(end), Some(n)) => format!(" until {end}, at most {n} invoices"),
        (None, Some(n)) => format!(", {n} invoices"),
        (None, None) => String::new(),
    };
    let (amount, words) = match input_from_tool(st, ctx, input).await {
        Ok(t) => {
            let total = calc::compute(&t.lines, &[], Decimal::ONE).tax_inclusive;
            (format!("{} {total} each, VAT included", t.currency), wording(&t))
        }
        Err(_) => ("[amount unknown]".into(), String::new()),
    };
    let yes = |k: &str| if input[k] == true { "yes" } else { "no" };
    format!(
        "Create recurring invoice: {customer}, {every} from {start}{until}, {amount}. Auto-issue: {}. Auto-send by email to the customer ({email}): {}.{words}",
        yes("auto_issue"),
        yes("auto_send")
    )
}

/// Invoice input from a model's loose JSON: defaults for unit, VAT and item type, numbers as decimals.
pub(crate) async fn input_from_tool(st: &AppState, ctx: &CompanyCtx, input: &Value) -> AppResult<InvoiceInput> {
    let currency = text(input, "currency").unwrap_or_else(|| "AED".into()).to_ascii_uppercase();
    let lines = Box::pin(crate::agent::tool_lines(st, ctx, &input["lines"], &[], true, &currency)).await?.0;
    let draft = InvoiceInput {
        customer_id: crate::agent::tool_id(input, "customer_id", "customer_id")?,
        issue_date: invoices::today().to_string(),
        currency,
        exchange_rate: crate::agent::tool_decimal(input, "exchange_rate", "exchange_rate")?,
        notes: text(input, "notes"),
        terms: text(input, "terms"),
        lines,
        ..Default::default()
    };
    let mut saved = draft.clone();
    invoices::normalize(&mut saved);
    crate::agent::taken(&json!({ "exchange_rate": input["exchange_rate"] }), &saved)?;
    crate::agent::lines_taken(&input["lines"], &saved)?;
    Ok(draft)
}

async fn find_quote(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Quote> {
    if let Ok(id) = key.parse::<Uuid>() {
        return load_quote(st, ctx, id).await;
    }
    load_quotes(st, ctx)
        .await?
        .into_iter()
        .find(|q| q.number.eq_ignore_ascii_case(key.trim()))
        .ok_or_else(AppError::not_found)
}

async fn find_invoice_id(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Uuid> {
    if let Ok(id) = key.parse::<Uuid>() {
        return Ok(id);
    }
    invoices::load_all(st, ctx)
        .await?
        .into_iter()
        .find(|s| s.number.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(key.trim())))
        .map(|s| s.id)
        .ok_or_else(AppError::not_found)
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let base = format!("/c/{}", ctx.id);
    let card =
        |summary: String, link: String| Some(ChatAction { tool: name.into(), ok: true, summary, link: Some(link) });
    let result: AppResult<ToolOutput> = async {
        let today = invoices::today();
        match name {
            "list_quotes" => {
                let customers = invoices::customer_map(st, ctx).await?;
                let status = text(input, "status");
                let list: Vec<Value> = load_quotes(st, ctx)
                    .await?
                    .iter()
                    .map(|q| q.summary(q.customer_name(&customers), today))
                    .filter(|x| status.as_deref().is_none_or(|s| x["status"] == s))
                    .take(50)
                    .collect();
                Ok((json!({ "quotes": list }), None))
            }
            "create_quote" => {
                let mut inv = input_from_tool(st, ctx, input).await?;
                inv.due_date = Some(text(input, "valid_until").unwrap_or_else(|| (today + Duration::days(30)).to_string()));
                let q = insert_quote(st, ctx, inv).await?;
                let summary = format!("Quote {} · {} {}", q["number"].as_str().unwrap_or(""), q["currency"].as_str().unwrap_or(""),
                    q["totals"]["tax_inclusive"].as_str().unwrap_or(""));
                let link = format!("{base}/quotes/{}", q["id"].as_str().unwrap_or(""));
                Ok((json!({ "created": { "id": q["id"], "number": q["number"], "total": q["totals"]["tax_inclusive"] } }), card(summary, link)))
            }
            "convert_quote_to_invoice" => {
                let q = find_quote(st, ctx, &text(input, "quote").unwrap_or_default()).await?;
                let (_, inv) = convert(st, ctx, q.id, &ConvertIn { another: input["another"] == json!(true), updated_at: None }).await?;
                Ok((
                    json!({ "invoice_draft": { "id": inv.id, "from_quote": q.number } }),
                    card(format!("Invoice draft from quote {}", q.number), format!("{base}/invoices/{}", inv.id)),
                ))
            }
            "send_invoice_email" | "send_quote_email" => {
                let (kind, id, path) = if name == "send_invoice_email" {
                    let id = find_invoice_id(st, ctx, &text(input, "invoice").unwrap_or_default()).await?;
                    (DocKind::Invoice, id, "invoices")
                } else {
                    let q = find_quote(st, ctx, &text(input, "quote").unwrap_or_default()).await?;
                    crate::agent::as_shown(input, q.updated_at)?;
                    (DocKind::Quote, q.id, "quotes")
                };
                let req = SendReq { to: strings(input, "to"), message: text(input, "message"), ..Default::default() };
                let log = send_document(st, ctx, kind, id, &req).await?;
                let to = log["to"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                Ok((json!({ "sent": true, "to": log["to"] }), card(format!("Emailed to {to}"), format!("{base}/{path}/{id}"))))
            }
            "list_recurring" => {
                let customers = invoices::customer_map(st, ctx).await?;
                let mut list = Vec::new();
                for r in load_recurring(st, ctx, None, "invoice").await? {
                    let n = r.data.template.customer_id.and_then(|c| customers.get(&c)).map(|c| c.data.name.as_str()).unwrap_or("");
                    list.push(recurring_summary(&r, n, runs_done(st, r.id).await?));
                }
                Ok((json!({ "recurring": list }), None))
            }
            "create_recurring_invoice" => {
                let template = input_from_tool(st, ctx, input).await?;
                let data = RecurringData {
                    name: text(input, "name").unwrap_or_default(),
                    start_date: text(input, "start_date").unwrap_or_else(|| today.to_string()),
                    template,
                    frequency: text(input, "frequency").unwrap_or_else(|| "monthly".into()),
                    interval: input["interval"].as_u64().map_or(1, |i| u32::try_from(i).unwrap_or(u32::MAX)),
                    end_date: text(input, "end_date"),
                    max_runs: input["max_runs"].as_u64().map(|i| u32::try_from(i).unwrap_or(u32::MAX)),
                    auto_issue: input["auto_issue"] == true,
                    auto_send: input["auto_send"] == true,
                    ..Default::default()
                };
                let r = insert_recurring(st, ctx, data).await?;
                let summary = format!("Recurring {} invoice for {} from {}", r["frequency"].as_str().unwrap_or(""),
                    r["customer_name"].as_str().unwrap_or(""), r["next_run"].as_str().unwrap_or("-"));
                Ok((json!({ "created": { "id": r["id"], "next_run": r["next_run"], "upcoming": r["upcoming"] } }),
                    card(summary, format!("{base}/recurring/{}", r["id"].as_str().unwrap_or("")))))
            }
            "pause_recurring" => {
                let id: Uuid = text(input, "recurring").and_then(|x| x.parse().ok()).ok_or_else(|| AppError::field("recurring", "invalid"))?;
                let paused = input["paused"] != false;
                let r = pause_kind(st, ctx, id, paused, "invoice", input, None).await?;
                let summary = format!("{} {}", if paused { "Paused" } else { "Resumed" }, r["name"].as_str().unwrap_or(""));
                Ok((json!({ "paused": paused, "next_run": r["next_run"] }), card(summary, format!("{base}/recurring/{id}"))))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn customers_see_printed_fields_only() {
        let doc = json!({ "custom_fields": { "internal": "x" }, "printed": [{ "name": "PO", "value": "1" }],
            "customer": { "name": "Oasis", "custom_fields": { "tier": "Gold" } },
            "lines": [{ "description": "Desk", "attributes": [{ "name": "Colour", "value": "Red" }] }] });
        let shown = for_customer(doc);
        assert!(shown.get("custom_fields").is_none() && shown["customer"].get("custom_fields").is_none());
        assert_eq!(
            (shown["printed"][0]["value"].as_str(), shown["lines"][0]["attributes"][0]["value"].as_str()),
            (Some("1"), Some("Red"))
        );
        assert_eq!(for_customer(shown.clone()), shown, "a snapshot already trimmed stays as it is");
    }

    #[test]
    fn a_customers_copy_states_the_date_of_supply() {
        let sale = json!({"issue_date":"2026-07-21","supply_dropped":"2026-06-28"});
        assert_eq!(for_customer(sale), json!({"issue_date":"2026-07-21","supply_date":"2026-06-28"}));
    }

    #[test]
    fn customers_never_see_credit_control_or_internal_reasons() {
        let doc = json!({ "number": "INV-7", "status": "issued", "due_date": "2026-11-01",
            "credit_check": { "limit": "1050", "reason": "secret" }, "prior_credit_checks": [{ "reason": "secret" }],
            "dunning_pause": { "reason": "secret" }, "bad_debts": [{ "aed": "1" }], "export_evidence": { "note": "secret" },
            "payments": [{ "account": "1010", "payout": { "fee": "secret" } }], "retention_account": "1105",
            "write_offs": [{ "date": "2026-12-01", "amount": "10", "reason": "secret", "account": "6950" }],
            "retention_events": [{ "kind": "write_off", "date": "2026-12-01", "amount": "5", "reason": "secret", "account": "6950" }],
            "customer": { "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003", "address": { "city": "Dubai" },
                "credit_limit": "1050", "credit_hold": true, "dunning_pause": { "reason": "secret" }, "notes": "secret",
                "cdd": { "id_number": "secret" }, "reseller_evidence": "secret", "price_list_id": "x" },
            "principal": { "name": "Palm", "credit_limit": "9" },
            "lines": [{ "description": "Desk", "unit_price": "100", "account": "4010", "dims": { "branch": "secret" },
                "margin_cost": "60", "purchase_price": "60" }],
            "totals": { "due": "100.00", "margin_vat": "2.00", "lines": [{ "net": "100.00", "margin_vat": "2.00" }] } });
        assert_eq!(
            for_customer(doc),
            json!({ "number": "INV-7", "status": "issued", "due_date": "2026-11-01",
                "write_offs": [{ "date": "2026-12-01", "amount": "10" }],
                "retention_events": [{ "kind": "write_off", "date": "2026-12-01", "amount": "5" }],
                "customer": { "name": "Oasis", "legal_name": "Oasis LLC", "trn": "100765432100003", "address": { "city": "Dubai" } },
                "principal": { "name": "Palm" },
                "lines": [{ "description": "Desk", "unit_price": "100" }],
                "totals": { "due": "100.00", "lines": [{ "net": "100.00" }] } })
        );
    }

    /// The page of a link shows the seller's name, contacts and how to pay it: nothing else of its profile is in the link.
    #[test]
    fn customers_never_see_the_rest_of_the_company_profile() {
        let x = || Some("secret".to_string());
        let profile = crate::company::CompanyProfile {
            legal_name: "Falcon Trading".into(),
            legal_name_ar: Some("فالكون".into()),
            trade_name: Some("Falcon".into()),
            legal_id_type: "PAS".into(),
            legal_id: "secret".into(),
            legal_id_authority: x(),
            passport_country: x(),
            licence_expiry: x(),
            vat_registered: true,
            vat_expected_on: x(),
            trn: Some("100123456700003".into()),
            tin: x(),
            ct_trn: x(),
            lei: x(),
            duns: x(),
            phone: Some("+97141234567".into()),
            email: Some("billing@falcon.ae".into()),
            website: x(),
            invoice_prefix: "secret".into(),
            bank: Some(crate::company::Bank { iban: Some("AE07".into()), ..Default::default() }),
            invoice_footer: Some("Thank you".into()),
            brand_color: Some("#0e7c66".into()),
            tax_agency_name: x(),
            tan: x(),
            tax_agent_name: x(),
            taan: x(),
            designated_zone: x(),
            dirham_sign: true,
            amount_in_words: true,
            ..Default::default()
        };
        let shown = |kind: &str, flags: &str| {
            let seller = seller_shown(kind, &json!({ "transaction_flags": flags }), json!(profile));
            assert!(!seller.to_string().contains("secret"), "{kind}: {seller}");
            assert_eq!(seller["trn"], "100123456700003");
            seller.as_object().unwrap().keys().cloned().collect::<Vec<_>>()
        };
        let contacts = ["address", "brand_color", "email", "legal_name", "legal_name_ar", "phone", "trade_name", "trn"];
        let priced = ["amount_in_words", "dirham_sign", "invoice_footer", "vat_registered"];
        let sorted = |mut keys: Vec<String>| {
            keys.sort();
            keys
        };
        let of = |sets: &[&[&str]]| sorted(sets.concat().iter().map(|k| k.to_string()).collect());
        for kind in ["invoice", "quote", "sales_order"] {
            assert_eq!(sorted(shown(kind, "00000000")), of(&[&contacts, &priced, &["bank"]]), "{kind}");
        }
        assert_eq!(sorted(shown("invoice", "01000000")), of(&[&contacts, &priced]), "nobody pays a deemed supply");
        assert_eq!(sorted(shown("delivery_note", "")), of(&[&contacts]));
    }

    fn schedule(freq: &str, start: &str) -> RecurringData {
        RecurringData { frequency: freq.into(), start_date: start.into(), ..Default::default() }
    }

    #[test]
    fn billing_frequency_codes_follow_the_schedule() {
        let codes: Vec<Option<&str>> = [
            ("weekly", 1),
            ("monthly", 0),
            ("monthly", 3),
            ("quarterly", 1),
            ("monthly", 6),
            ("quarterly", 2),
            ("monthly", 12),
            ("yearly", 1),
            ("weekly", 2),
            ("monthly", 2),
            ("yearly", 2),
        ]
        .into_iter()
        .map(|(f, n)| frequency_code(f, n))
        .collect();
        let want = ["WKY", "MTH", "QTR", "QTR", "HYR", "HYR", "YRL", "YRL"].map(Some);
        assert_eq!(codes, [&want[..], &[None, None, None]].concat(), "no code fits every other second period");
    }

    #[test]
    fn schedules_count_from_the_start_and_clamp_month_ends() {
        let d = schedule("monthly", "2026-01-31");
        let dates = upcoming(&d, next_after(&d, None, 0), 0, 4);
        assert_eq!(dates, ["2026-01-31", "2026-02-28", "2026-03-31", "2026-04-30"]);
        let q = RecurringData { interval: 2, ..schedule("quarterly", "2026-11-15") };
        assert_eq!(upcoming(&q, next_after(&q, None, 0), 0, 2), ["2026-11-15", "2027-05-15"]);
        let w = schedule("weekly", "2026-12-28");
        assert_eq!(next_after(&w, Some(date!(2026 - 12 - 28)), 1), Some(date!(2027 - 01 - 04)));
        let y = schedule("yearly", "2024-02-29");
        assert_eq!(next_after(&y, Some(date!(2024 - 02 - 29)), 1), Some(date!(2025 - 02 - 28)));
    }

    /// Planned for 30 September 2027 and issued on 1 October, due on the 31st: a continuous supply is October's, an
    /// ordinary one September's (Decree-Law Arts. 25, 26(1)).
    #[test]
    fn a_late_run_of_a_continuous_supply_is_taxed_on_its_invoice() {
        use time::macros::date;
        // EUR 10,000 with 4.00 for 30 September and 4.10 for 1 October: 41,000 and 2,050 of VAT, or 40,000 and 2,000.
        let taxed = |flags: &str| {
            let mut i = InvoiceInput {
                currency: "EUR".into(),
                exchange_rate: Some(Decimal::from(4)),
                lines: vec![crate::invoices::Line {
                    quantity: Decimal::ONE,
                    unit_price: Decimal::from(10_000),
                    tax_category: "S".into(),
                    ..Default::default()
                }],
                issue_date: "2027-09-30".into(),
                supply_date: flags.starts_with("0001").then(|| "2027-09-30".into()),
                transaction_flags: flags.into(),
                ..Default::default()
            };
            let rated_on = dated_today(&mut i, date!(2027 - 09 - 30), date!(2027 - 10 - 01), date!(2027 - 10 - 31));
            i.reset_rate(Some(&rated_on));
            let fx = i.exchange_rate.unwrap_or(Decimal::new(410, 2));
            let t = calc::compute_doc(&i.lines, &[], &[], fx);
            assert_eq!((i.issue_date.as_str(), i.due_date.as_deref()), ("2027-10-01", Some("2027-10-31")));
            (i.supply_date.unwrap_or(i.issue_date), (t.tax_exclusive * fx).normalize(), t.tax_total_aed.normalize())
        };
        let october = ("2027-10-01".to_string(), Decimal::from(41_000), Decimal::from(2_050));
        assert_eq!(taxed("00001000"), october);
        assert_eq!(taxed("00011000"), october, "a summary invoice of one");
        assert_eq!(taxed("00000000"), ("2027-09-30".to_string(), Decimal::from(40_000), Decimal::from(2_000)));
    }

    /// A continuous supply billed by summary invoices: each run's period is within one calendar month, or the schedule
    /// would stop at the first that is not.
    #[test]
    fn a_continuous_summary_schedule_stays_within_months() {
        let runs = |freq: &str, start: &str, max_runs: Option<u32>| {
            crosses_months(&RecurringData { max_runs, ..schedule(freq, start) })
        };
        assert!(runs("weekly", "2026-12-24", None), "31 December to 6 January");
        assert!(!runs("weekly", "2026-12-24", Some(1)), "24 to 30 December only");
        assert!(runs("weekly", "2027-02-01", None), "February 2027 is four weeks, March is not");
        assert!(!runs("weekly", "2027-02-01", Some(8)), "the last ends on 28 March");
        assert!(runs("weekly", "2028-02-01", Some(5)), "29 February to 6 March");
        assert!(!runs("weekly", "2028-02-01", Some(4)));
        assert!(!runs("monthly", "2027-01-01", None));
        assert!(runs("monthly", "2027-01-15", None) && runs("quarterly", "2027-01-01", None));
    }

    #[test]
    fn schedules_end_by_date_or_count() {
        let d = RecurringData { end_date: Some("2026-03-15".into()), ..schedule("monthly", "2026-01-15") };
        assert_eq!(upcoming(&d, next_after(&d, None, 0), 0, 10), ["2026-01-15", "2026-02-15", "2026-03-15"]);
        let c = RecurringData { max_runs: Some(2), ..schedule("monthly", "2026-01-15") };
        assert_eq!(next_after(&c, Some(date!(2026 - 02 - 15)), 2), None);
        assert_eq!(upcoming(&c, next_after(&c, None, 0), 0, 10).len(), 2);
    }

    #[test]
    fn levels_from_offsets_and_their_claims() {
        let old = Reminders { offsets: vec![14, 3], ..Default::default() };
        assert_eq!(old.levels().iter().map(|l| l.days).collect::<Vec<_>>(), [3, 14], "saved before levels");
        let l = |days| Level { days, ..Default::default() };
        let r = Reminders { levels: vec![l(30), l(-3), l(7), l(7)], ..Default::default() };
        assert_eq!(r.levels().iter().map(|l| l.days).collect::<Vec<_>>(), [-3, 7, 30]);
        assert_eq!((stage(14), stage(0), stage(-3)), ("overdue_14".into(), "before_0".into(), "before_3".into()));
    }

    #[test]
    fn one_letter_lists_every_invoice_due() {
        let r = |n: &str, days: i64| Reminded {
            number: n.into(),
            currency: "AED".into(),
            total: Decimal::new(105000, 2),
            balance: Decimal::new(50000, 2),
            due: "2026-11-01".into(),
            days,
            url: format!("https://x/s/{n}"),
            pay_url: Some("https://pay".into()),
        };
        let none = BTreeMap::new();
        let thanks = ("Thank you".into(), "شكرًا".into());
        let (subject, body) = letter("Falcon", &[r("INV-7", 14)], &[], &none, thanks, None, false, "both");
        assert!(subject.starts_with("Reminder: invoice INV-7") && subject.contains("تذكير"));
        assert!(body.starts_with("Thank you") && body.contains("AED 500.00") && body.contains("1 Nov 2026"));
        assert!(
            body.contains("(14 days ago)")
                && body.contains("(منذ 14 يومًا)")
                && body.contains("Pay online: https://pay")
        );
        let credits = BTreeMap::from([("AED".to_string(), Decimal::new(42000, 2))]);
        let (subject, body) =
            letter("Falcon", &[r("INV-8", -3)], &[], &credits, (String::new(), String::new()), None, false, "en");
        assert!(subject.contains("is due on 1 Nov 2026") && body.contains("(in 3 days)") && !body.contains("منذ"));
        assert!(
            body.contains("The balance due is AED 500.00.\nCredit on your account not used yet: AED 420.00."),
            "{body}"
        );
        let times = [1, 2, 5, -11].map(|d| when(&r("INV-9", d)));
        assert_eq!(times.each_ref().map(|t| t.0.as_str()), ["1 day ago", "2 days ago", "5 days ago", "in 11 days"]);
        assert_eq!(times.each_ref().map(|t| t.1.as_str()), ["منذ يوم واحد", "منذ يومين", "منذ 5 أيام", "بعد 11 يومًا"]);
        let (subject, body) = letter(
            "Falcon",
            &[r("INV-1", 35), r("INV-2", 10)],
            &[],
            &credits,
            (String::new(), String::new()),
            Some("Final notice"),
            true,
            "both",
        );
        assert_eq!(subject, "Final notice");
        assert!(body.contains("about 2 invoices") && body.contains("INV-1") && body.contains("https://x/s/INV-2"));
        assert!(body.contains("Total due: AED 1,000.00") && body.contains("statement of open items is attached"));
        assert!(body.contains("not used yet: AED 420.00.") && body.contains("بشأن فاتورتين على حسابكم"), "{body}");
        // 21 invoices of 500: 20 listed, the last one counted and added.
        let listed: Vec<Reminded> = (1..=20).map(|n| r(&format!("INV-{n}"), 30)).collect();
        let more = [("AED".to_string(), Decimal::new(50000, 2))];
        let (subject, body) = letter("Falcon", &listed, &more, &none, (String::new(), String::new()), None, true, "en");
        assert!(subject.contains("21 invoices") && body.contains("about 21 invoices") && body.contains("and 1 more"));
        assert!(body.contains("Total due: AED 10,500.00"), "{body}");
    }

    #[test]
    fn a_summary_schedule_states_the_month_of_each_run() {
        let mut i = InvoiceInput { transaction_flags: "00010000".into(), ..Default::default() };
        summary_month(&mut i, date!(2027 - 02 - 28));
        assert_eq!((i.period_start.as_deref(), i.period_end.as_deref()), (Some("2027-02-01"), Some("2027-02-28")));
        let mut plain = InvoiceInput::default();
        summary_month(&mut plain, date!(2027 - 02 - 28));
        assert_eq!(plain.period_start, None);
    }

    #[test]
    fn share_ciphertext_opens_with_the_link_key_only() {
        use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
        let (key, nonce) = ([7u8; 32], [9u8; 12]);
        let blob = seal_share(&key, &nonce, b"share:x", b"{\"number\":\"INV-1\"}");
        let open = |k: [u8; 32], aad: &[u8]| {
            let mut buf = blob.clone();
            LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &k).unwrap())
                .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut buf)
                .map(|p| p.to_vec())
        };
        assert_eq!(open(key, b"share:x").unwrap(), b"{\"number\":\"INV-1\"}");
        assert!(open([8u8; 32], b"share:x").is_err());
        assert!(open(key, b"share:y").is_err(), "a snapshot cannot be moved to another link");
    }

    #[test]
    fn emails_are_bilingual_and_money_is_grouped() {
        assert_eq!(grouped(Decimal::new(123456789, 2)), "1,234,567.89");
        assert_eq!(grouped(Decimal::new(-5, 1)), "-0.50");
        let f = Facts {
            kind: DocKind::Invoice,
            company: "Falcon",
            number: "INV-00007",
            currency: "AED",
            total: Decimal::new(105000, 2),
            balance: Some(Decimal::new(50000, 2)),
            date: Some("2026-11-01".into()),
            url: "https://x/s/1#k",
            pay_url: Some("https://pay"),
            xml: false,
            pdf: true,
            proforma: false,
            credit: false,
        };
        let (subject, body) = compose(&f, "both", Some("Thank you"));
        assert!(subject.starts_with("Invoice INV-00007") && subject.contains("فاتورة"));
        assert!(
            body.starts_with("Thank you") && body.contains("Balance due: AED 500.00") && body.contains("1 Nov 2026")
        );
        assert!(body.contains("https://x/s/1#k") && body.contains("Pay online: https://pay"));
        let note = Facts { credit: true, balance: None, pay_url: None, number: "CN-00003", date: f.date.clone(), ..f };
        let (subject, body) = compose(&note, "both", None);
        assert!(subject.starts_with("Credit note CN-00003 from Falcon / إشعار دائن"), "{subject}");
        assert!(
            body.contains("issued you credit note CN-00003 for AED 1,050.00") && !body.contains("sent you invoice")
        );
        assert!(!body.contains("due on") && !body.contains("الفاتورة CN-00003"), "{body}");
        let (subject, body) = compose(&Facts { kind: DocKind::Quote, ..f }, "en", None);
        assert_eq!(subject, "Quotation INV-00007 from Falcon");
        assert!(!body.contains("قبل") && body.contains("A PDF copy is attached."));
        let (subject, body) = compose(&Facts { kind: DocKind::Order, proforma: true, date: None, ..f }, "both", None);
        assert!(subject.starts_with("Proforma invoice INV-00007 from Falcon / فاتورة أولية"));
        assert!(body.contains("It is not a tax invoice.") && body.contains("هذه ليست فاتورة ضريبية."));
    }
}
