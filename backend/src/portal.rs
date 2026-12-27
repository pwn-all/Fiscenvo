//! Customer portal (docs/PORTAL.md): one private link per customer to every issued invoice and credit
//! note, the quotes they were sent (accept or decline), a statement of account, PDF copies and online
//! payment.
//!
//! Zero-knowledge like share links (`sales.rs`): the snapshot and the PDFs are encrypted with a random
//! 256-bit key that exists in plain form only in the link's URL fragment (`/p/{id}#{key}`) and, sealed
//! with the company key, in `portals.key_enc`. The server can rebuild them only while a request holds
//! the company key: when a document of the customer is issued, paid or changed ([`touch`]) and in
//! [`automate`] whenever an accountant, admin or owner opens the company. In between, the customer sees
//! the last snapshot and its date. The page proves it holds the key with
//! `X-Portal-Proof: b64u(SHA-256("fiscenvo-portal:" ‖ key))`; only SHA-256 of that proof is stored, so
//! the link id alone (it reaches access logs) opens nothing and answers no quote.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::ReqMeta;
use crate::company::{CompanyCtx, CompanyProfile, Role};
use crate::crypto::{self, Secret32};
use crate::customers::{self, Customer};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Stored};
use crate::mail::Outgoing;
use crate::registry::Rotated;
use crate::sales::{self, SendReq};
use crate::validate::{self as v, Input};
use crate::{AppState, pdf, rfc3339};

/// Expiry of a new link unless the member picks another (0: never).
const DEFAULT_DAYS: u32 = 90;

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "portals.key_enc",
    aad: "portals-key",
    select: "SELECT id, key_enc AS data FROM portals WHERE company_id = $1",
    update: "UPDATE portals SET key_enc = $2 WHERE id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/customers/{id}/portal", get(read).post(create).delete(revoke))
        .route("/api/companies/{cid}/customers/{id}/portal/email", post(email))
        .route("/api/companies/{cid}/customers/{id}/portal/whatsapp", post(whatsapp))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/portal/{id}", get(public_view))
        .route("/api/portal/{id}/files/{doc}", get(public_file))
        .route("/api/portal/{id}/quotes/{quote}", post(public_answer))
}

// ---------------------------------------------------------------------------
// Statement of account
// ---------------------------------------------------------------------------

/// One line of a statement of account, in the document's currency. `amount` raises (+) or lowers (−)
/// what the customer owes.
#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct Entry {
    /// The day the account counts it on: the receivable's booking day for a document (`ledger::booked_on`).
    pub date: String,
    /// A document's own date when that is another day (supplied before it was issued): what the line shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_date: Option<String>,
    /// "invoice", "credit_note", "payment" (received), "refund" (credit or an overpayment paid back), "write_off"
    /// (a bad debt the company no longer asks for, docs/TAX-FILING.md "Bad debt relief") or "retention" (withheld
    /// upfront, −, and released, +: docs/SALES-ORDERS.md "Retention"). A supplier's account
    /// (`statements::supplier_entries`) also has "bill" and "advance".
    pub kind: &'static str,
    pub number: String,
    pub currency: String,
    pub amount: Decimal,
    /// The document the line belongs to (staff statements and ageing group by it; never on the portal page).
    #[serde(skip)]
    pub doc: Uuid,
}

/// A customer's account from their issued documents, as the ledger books it (docs/LEDGER.md):
/// invoices raise the balance, credit notes and payments lower it, refunds of credit raise it again.
/// Credit applied between an invoice and a credit note moves no money and is left out (both documents
/// already count in full). The page adds up the lines before a period (opening) and within it.
pub fn statement(docs: &[&Stored]) -> Vec<Entry> {
    let mut out = Vec::new();
    // A deemed supply asks the customer for nothing (`InvoiceDoc::deemed`).
    for s in docs.iter().filter(|s| s.issued() && !s.doc.deemed) {
        let (i, number, cn) = (&s.doc.input, s.number.clone().unwrap_or_default(), s.kind == "credit_note");
        let total = s.doc.totals().tax_inclusive;
        let entry = |date: &str, kind, amount| Entry {
            date: date.to_string(),
            doc_date: None,
            kind,
            number: number.clone(),
            currency: i.currency.clone(),
            amount,
            doc: s.id,
        };
        // Counted on the day 1100 books it, its date of supply (`ledger::booked_on`): the statement and its open items
        // agree with the receivables account. Shown under its own date, the one the customer has on it.
        let booked = crate::ledger::booked_on(s).map_or_else(|| i.issue_date.clone(), |d| d.to_string());
        let document = |kind, amount| Entry {
            doc_date: (booked != i.issue_date).then(|| i.issue_date.clone()),
            ..entry(&booked, kind, amount)
        };
        out.push(if cn { document("credit_note", -total) } else { document("invoice", total) });
        for p in s.doc.payments.iter().filter(|p| p.applied_with.is_none()) {
            // A cheque of the register (B085): received, or returned unpaid (owed again).
            let kind = match (p.cheque.is_some(), p.amount < Decimal::ZERO) {
                (true, true) => "cheque_returned",
                (true, false) => "cheque",
                _ => "payment",
            };
            out.push(if cn { entry(&p.date, "refund", p.amount) } else { entry(&p.date, kind, -p.amount) });
        }
        // Paid beyond the total and given back to the original payment (`ledger::overpayment_refunds`).
        for r in s.doc.overpayment_refunds() {
            out.push(entry(r.date.as_deref().unwrap_or(&i.issue_date), "refund", r.amount));
        }
        // Written off: no longer asked for; what a later payment recovers is owed again (and paid, above).
        for e in s.doc.bad_debts().events {
            let amount = if e.written_off { -e.amount } else { e.amount };
            out.push(entry(&e.date.to_string(), "write_off", amount));
        }
        // Retention withheld upfront (B151): billed, asked for once released (as 1100 books it).
        let withheld = s.doc.retention_unreleased(&s.doc.totals(), time::Date::MIN); // before any release
        if !withheld.is_zero() {
            out.push(document("retention", -withheld));
            for e in s.doc.retention_events.iter().filter(|e| e.kind == "release") {
                out.push(entry(&e.date, "retention", e.amount));
            }
        }
    }
    // By date; on the same day invoices, then credit notes, then the money that settles them.
    let rank = |e: &Entry| ["invoice", "credit_note"].iter().position(|k| *k == e.kind).unwrap_or(2);
    out.sort_by(|a, b| (&a.date, rank(a), &a.number).cmp(&(&b.date, rank(b), &b.number)));
    out
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

/// What every portal of the company is built from, loaded once per refresh round.
struct Books {
    /// The database's time before anything was read: a portal is never overwritten by older books.
    at: OffsetDateTime,
    seller: CompanyProfile,
    logo: Option<String>,
    invoices: Vec<Stored>,
    quotes: Vec<(Uuid, Uuid, Value, pdf::Doc)>,
    /// Confirmed orders and delivered notes (docs/SALES-ORDERS.md).
    orders: Vec<crate::orders::PortalDoc>,
    deliveries: Vec<crate::orders::PortalDoc>,
    /// Subscriptions by customer (docs/SALES.md "Subscriptions").
    subscriptions: Vec<(Uuid, Value)>,
}

async fn books(st: &AppState, ctx: &CompanyCtx) -> AppResult<Books> {
    let (orders, deliveries) = crate::orders::portal_docs(st, ctx).await?;
    Ok(Books {
        orders,
        deliveries,
        subscriptions: sales::portal_subscriptions(st, ctx).await?,
        at: sqlx::query_scalar("SELECT now()").fetch_one(&st.db).await?,
        seller: ctx.profile(&st.db).await?,
        logo: sales::company_logo(st, ctx).await?,
        invoices: invoices::load_all(st, ctx).await?,
        quotes: sales::portal_quotes(st, ctx).await?,
    })
}

struct Snapshot {
    plain: Zeroizing<Vec<u8>>,
    /// Quotes the customer may still answer: `[{ id, until }]`.
    open: Value,
    prints: Vec<(Uuid, Print)>,
}

/// A PDF copy the page offers: a document, or a receipt voucher (B087, by its payment's id).
#[derive(serde::Serialize)]
enum Print {
    Doc(Box<pdf::Doc>),
    Voucher(Box<pdf::Voucher>),
}

/// One customer's page: only documents whose buyer is this customer ever enter it.
async fn snapshot(st: &AppState, ctx: &CompanyCtx, b: &Books, c: &Customer) -> AppResult<Snapshot> {
    let today = invoices::today();
    let docs: Vec<&Stored> =
        b.invoices.iter().filter(|s| s.issued() && s.doc.input.customer_id == Some(c.id)).collect();
    let (mut rows, mut prints, mut quotes, mut open) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    // Receipt vouchers issued for this customer's payments (numbered when first printed), one per number.
    let mut receipts: Vec<Value> = Vec::new();
    for s in &docs {
        for p in s.doc.payments.iter().filter(|p| p.voucher.is_some() && p.amount > Decimal::ZERO) {
            if receipts.iter().any(|r| r["number"].as_str() == p.voucher.as_deref()) {
                continue;
            }
            let Some(v) = crate::vouchers::invoice_print(st, ctx, &b.invoices, s, p.id, &b.seller).await? else {
                continue;
            };
            let documents: Vec<&str> = v.documents.iter().map(|d| d.number.as_str()).collect();
            receipts
                .push(json!({ "id": p.id, "number": v.number, "kind": v.kind, "date": v.date, "currency": v.currency,
                                  "amount": v.amount, "documents": documents.join(", ") }));
            prints.push((p.id, Print::Voucher(Box::new(v))));
        }
    }
    for s in &docs {
        let t = s.doc.totals();
        let print = sales::invoice_print(st, ctx, s).await?;
        rows.push(json!({
            "id": s.id, "kind": s.kind, "number": s.number, "issue_date": s.doc.input.issue_date,
            "due_date": s.doc.due_on(t.due, time::Date::MAX).map(|d| d.to_string()), "currency": s.doc.input.currency, "total": t.tax_inclusive,
            "paid": t.paid, "due": t.due, "status": s.payment_status(&t), "overdue": s.overdue(&t, today),
            "pay_url": print.pay_url, "deposit": s.doc.input.deposit,
        }));
        prints.push((s.id, Print::Doc(Box::new(print))));
    }
    for (_, id, row, print) in b.quotes.iter().filter(|q| q.0 == c.id) {
        if row["status"] == "sent" {
            open.push(json!({ "id": id, "until": row["valid_until"] }));
        }
        quotes.push(row);
        prints.push((*id, Print::Doc(Box::new(print.clone()))));
    }
    let (mut orders, mut deliveries) = (Vec::new(), Vec::new());
    for (list, out) in [(&b.orders, &mut orders), (&b.deliveries, &mut deliveries)] {
        for (_, id, row, print) in list.iter().filter(|d| d.0 == c.id) {
            out.push(row);
            prints.push((*id, Print::Doc(Box::new(print.clone()))));
        }
    }
    let s = &b.seller;
    let page = json!({
        "v": 1, "generated_at": rfc3339(OffsetDateTime::now_utc()),
        "seller": { "name": s.display_name(), "legal_name_ar": s.legal_name_ar, "trn": s.trn, "email": s.email,
                    "phone": s.phone, "website": s.website, "brand_color": s.brand_color },
        "logo": b.logo, "customer": { "name": c.data.name },
        "documents": rows, "quotes": quotes, "orders": orders, "deliveries": deliveries, "statement": statement(&docs),
        "receipts": receipts,
        "subscriptions": b.subscriptions.iter().filter(|(id, _)| *id == c.id).map(|(_, row)| row).collect::<Vec<_>>(),
    });
    let plain = Zeroizing::new(serde_json::to_vec(&page).expect("portal snapshot serialises"));
    Ok(Snapshot { plain, open: Value::Array(open), prints })
}

fn seal(id: Uuid, key: &[u8; 32], plain: &[u8]) -> ([u8; 12], Vec<u8>) {
    let nonce = crypto::random_bytes();
    (nonce, sales::seal_share(key, &nonce, format!("portal:{id}").as_bytes(), plain))
}

/// PDF copies, re-rendered only when a document's printable form changed. The fingerprint is an HMAC
/// under the link key, so the stored value cannot confirm a guess at a document's content. Written in the
/// transaction that wrote the page, so the files always match it.
async fn store_files(db: &mut PgConnection, id: Uuid, key: &[u8; 32], prints: Vec<(Uuid, Print)>) -> AppResult<()> {
    let known: HashMap<Uuid, Vec<u8>> =
        sqlx::query_as::<_, (Uuid, Vec<u8>)>("SELECT doc_id, hash FROM portal_files WHERE portal_id = $1")
            .bind(id)
            .fetch_all(&mut *db)
            .await?
            .into_iter()
            .collect();
    let mac = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let ids: Vec<Uuid> = prints.iter().map(|p| p.0).collect();
    for (doc, print) in prints {
        let hash = ring::hmac::sign(&mac, &serde_json::to_vec(&print).expect("document serialises"));
        if known.get(&doc).is_some_and(|h| h.as_slice() == hash.as_ref()) {
            continue;
        }
        let bytes = match print {
            Print::Doc(d) => sales::render_pdf(*d).await?,
            Print::Voucher(v) => crate::vouchers::render(*v).await?,
        };
        let nonce: [u8; 12] = crypto::random_bytes();
        let blob = sales::seal_share(key, &nonce, format!("portal-file:{id}:{doc}").as_bytes(), &bytes);
        sqlx::query(
            "INSERT INTO portal_files (portal_id, doc_id, hash, nonce, blob) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (portal_id, doc_id) DO UPDATE SET hash = EXCLUDED.hash, nonce = EXCLUDED.nonce, blob = EXCLUDED.blob",
        )
        .bind(id)
        .bind(doc)
        .bind(hash.as_ref())
        .bind(nonce.as_slice())
        .bind(blob)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query("DELETE FROM portal_files WHERE portal_id = $1 AND NOT (doc_id = ANY($2))")
        .bind(id)
        .bind(&ids)
        .execute(&mut *db)
        .await?;
    Ok(())
}

/// Rebuilds one portal from the books. A deleted customer's link is revoked instead.
async fn refresh(
    st: &AppState,
    ctx: &CompanyCtx,
    b: &Books,
    id: Uuid,
    customer: Uuid,
    key: &[u8; 32],
) -> AppResult<()> {
    let c = match customers::load(&st.db, ctx, customer).await {
        Err(AppError::Api { code: "not_found", .. }) => None,
        r => Some(r?),
    };
    let Some(c) = c else {
        sqlx::query("UPDATE portals SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL")
            .bind(id)
            .execute(&st.db)
            .await?;
        ctx.audit(&st.db, "portal.revoked", json!({ "portal_id": id, "customer_id": customer })).await;
        return Ok(());
    };
    let snap = snapshot(st, ctx, b, &c).await?;
    let (nonce, blob) = seal(id, key, &snap.plain);
    let mut tx = st.db.begin().await?;
    // A refresh from newer books got there first (one that started later but ran faster): it stays.
    let written = sqlx::query(
        "UPDATE portals SET nonce = $2, blob = $3, open_quotes = $4, refreshed_at = $5 WHERE id = $1 AND refreshed_at <= $5",
    )
    .bind(id)
    .bind(nonce.as_slice())
    .bind(blob)
    .bind(&snap.open)
    .bind(b.at)
    .execute(&mut *tx)
    .await?;
    if written.rows_affected() == 0 {
        return Ok(());
    }
    store_files(&mut tx, id, key, snap.prints).await?;
    tx.commit().await?;
    Ok(())
}

/// The customer's live link (not revoked, not expired) and its key.
async fn live(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Option<(PortalOut, Secret32)>> {
    let Some(r) = sqlx::query(
        "SELECT id, key_enc, expires_at, views, last_viewed_at, refreshed_at, created_at FROM portals \
         WHERE company_id = $1 AND customer_id = $2 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ctx.id)
    .bind(customer)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = r.get("id");
    let key = crypto::decrypt_key(&ctx.dek, format!("portals-key:{id}").as_bytes(), &r.get::<Vec<u8>, _>("key_enc"))?;
    let out = PortalOut {
        id,
        url: format!("{}/p/{id}#{}", st.cfg.public_url.trim_end_matches('/'), crypto::b64u(&key[..])),
        expires_at: r.get::<Option<OffsetDateTime>, _>("expires_at").map(rfc3339),
        views: r.get("views"),
        last_viewed_at: r.get::<Option<OffsetDateTime>, _>("last_viewed_at").map(rfc3339),
        refreshed_at: rfc3339(r.get("refreshed_at")),
        created_at: rfc3339(r.get("created_at")),
    };
    Ok(Some((out, key)))
}

/// Refreshes the customer's portal, if they have one, after one of their documents changed. Never
/// fails the change itself: a failed refresh is logged and the next one catches up.
pub async fn touch(st: &AppState, ctx: &CompanyCtx, customer: Option<Uuid>) {
    let Some(customer) = customer else { return };
    // Boxed: every document save awaits this, so the (large) refresh must not grow their futures.
    let run = Box::pin(async {
        if let Some((p, key)) = live(st, ctx, customer).await? {
            refresh(st, ctx, &books(st, ctx).await?, p.id, customer, &key).await?;
        }
        AppResult::Ok(())
    });
    if let Err(e) = run.await {
        tracing::warn!("customer portal refresh failed for customer {customer}: {e:?}");
    }
}

/// Due work while a member's request holds the key: customers' quote answers are written into the
/// quotes, then every live portal is rebuilt (payments synced, documents changed elsewhere).
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let answers = sales::apply_portal_answers(st, ctx).await?;
    // PDFs of revoked or expired links are never served again.
    sqlx::query(
        "DELETE FROM portal_files f USING portals p WHERE f.portal_id = p.id AND p.company_id = $1 \
         AND (p.revoked_at IS NOT NULL OR p.expires_at <= now())",
    )
    .bind(ctx.id)
    .execute(&st.db)
    .await?;
    let rows = sqlx::query(
        "SELECT id, customer_id, key_enc FROM portals WHERE company_id = $1 AND revoked_at IS NULL \
         AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    if rows.is_empty() {
        return Ok(json!({ "answers": answers, "refreshed": 0 }));
    }
    let b = books(st, ctx).await?;
    let mut refreshed = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        let key =
            crypto::decrypt_key(&ctx.dek, format!("portals-key:{id}").as_bytes(), &r.get::<Vec<u8>, _>("key_enc"))?;
        match refresh(st, ctx, &b, id, r.get("customer_id"), &key).await {
            Ok(()) => refreshed += 1,
            Err(e) => tracing::warn!("customer portal {id} refresh failed: {e:?}"),
        }
    }
    Ok(json!({ "answers": answers, "refreshed": refreshed }))
}

// ---------------------------------------------------------------------------
// Member endpoints
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug)]
struct PortalOut {
    id: Uuid,
    url: String,
    expires_at: Option<String>,
    views: i32,
    last_viewed_at: Option<String>,
    refreshed_at: String,
    created_at: String,
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let portal = live(&st, &ctx, customer).await?.map(|p| p.0);
    Ok(Json(json!({ "portal": portal, "email_enabled": crate::smtp::enabled(&st, ctx.id).await? })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateIn {
    /// Days from now until the link expires, 0 for never (at most 365). Absent: 90 for a new link,
    /// unchanged for the live one.
    expires_days: Option<u32>,
}

/// The customer's live link with a fresh snapshot, or a new link.
async fn ensure(st: &AppState, ctx: &CompanyCtx, customer: Uuid, days: Option<u32>) -> AppResult<PortalOut> {
    if days.is_some_and(|d| d > 365) {
        return Err(AppError::field("expires_days", "out_of_range"));
    }
    let c = customers::load(&st.db, ctx, customer).await?;
    let until = |d: u32| (d > 0).then(|| OffsetDateTime::now_utc() + Duration::days(d.into()));
    let b = books(st, ctx).await?;
    match live(st, ctx, customer).await? {
        Some((p, key)) => {
            if let Some(d) = days {
                sqlx::query("UPDATE portals SET expires_at = $2 WHERE id = $1")
                    .bind(p.id)
                    .bind(until(d))
                    .execute(&st.db)
                    .await?;
            }
            refresh(st, ctx, &b, p.id, customer, &key).await?;
        }
        None => {
            let (id, key) = (Uuid::new_v4(), crypto::random_key());
            let snap = snapshot(st, ctx, &b, &c).await?;
            let (nonce, blob) = seal(id, &key, &snap.plain);
            let mut tx = ctx.begin(&st.db).await?;
            // An expired link makes way for the new one (and stays refused).
            sqlx::query(
                "UPDATE portals SET revoked_at = now() WHERE company_id = $1 AND customer_id = $2 \
                 AND revoked_at IS NULL AND expires_at <= now()",
            )
            .bind(ctx.id)
            .bind(customer)
            .execute(&mut *tx)
            .await?;
            let inserted = sqlx::query(
                "INSERT INTO portals (id, company_id, customer_id, nonce, blob, key_enc, proof_hash, open_quotes, expires_at, \
                 refreshed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(customer)
            .bind(nonce.as_slice())
            .bind(blob)
            .bind(crypto::encrypt(&ctx.dek, format!("portals-key:{id}").as_bytes(), key.as_ref()))
            .bind(crypto::sha256(&proof(&key)).as_slice())
            .bind(&snap.open)
            .bind(until(days.unwrap_or(DEFAULT_DAYS)))
            .bind(b.at)
            .execute(&mut *tx)
            .await;
            match inserted {
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                    return Err(AppError::conflict("conflict", "A link for this customer was just created; reload"));
                }
                r => r?,
            };
            store_files(&mut tx, id, &key, snap.prints).await?;
            tx.commit().await?;
            ctx.audit(&st.db, "portal.created", json!({ "portal_id": id, "customer_id": customer })).await;
        }
    }
    Ok(live(st, ctx, customer).await?.ok_or_else(AppError::not_found)?.0)
}

/// What the page sends to prove it holds the link key (the same derivation in `web/src/lib/portal.ts`).
pub(crate) fn proof(key: &[u8; 32]) -> [u8; 32] {
    crypto::sha256(&[b"fiscenvo-portal:".as_slice(), key.as_slice()].concat())
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
    Input(req): Input<CreateIn>,
) -> AppResult<Json<PortalOut>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(ensure(&st, &ctx, customer, req.expires_days).await?))
}

async fn revoke(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE portals SET revoked_at = now() WHERE company_id = $1 AND customer_id = $2 AND revoked_at IS NULL RETURNING id",
    )
    .bind(ctx.id)
    .bind(customer)
    .fetch_all(&st.db)
    .await?;
    if ids.is_empty() {
        return Err(AppError::not_found());
    }
    for id in ids {
        ctx.audit(&st.db, "portal.revoked", json!({ "portal_id": id, "customer_id": customer })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

fn compose(company: &str, url: &str, lang: &str, message: Option<&str>) -> (String, String) {
    let subject_en = format!("Your account with {company}");
    let subject_ar = format!("حسابكم لدى {company}");
    let en = format!(
        "{company} has set up a private page for your account: your invoices, credit notes and quotes, a \
         statement of account, PDF copies and online payment where offered.\n\nOpen your account page: {url}\n\n\
         Keep this link to yourself: anyone who has it can see your account."
    );
    let ar = format!(
        "أعدّت {company} صفحة خاصة بحسابكم: الفواتير والإشعارات الدائنة وعروض الأسعار، وكشف الحساب، ونسخ PDF، \
         والدفع عبر الإنترنت حيثما يتاح.\n\nافتحوا صفحة حسابكم: {url}\n\n\
         يرجى عدم مشاركة هذا الرابط: كل من يملكه يستطيع الاطلاع على حسابكم."
    );
    let lead = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let (en, ar) = (format!("{lead}{en}\n\n{company}"), format!("{lead}{ar}\n\n{company}"));
    match lang {
        "en" => (subject_en, en),
        "ar" => (subject_ar, ar),
        _ => (format!("{subject_en} / {subject_ar}"), format!("{en}\n\n———\n\n{ar}")),
    }
}

/// Emails the customer their portal link (creating it, or refreshing it, first).
async fn email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    req.validate()?;
    let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(|| {
        AppError::conflict("email_disabled", "No SMTP server is configured for this company or this server")
    })?;
    let c = customers::load(&st.db, &ctx, customer).await?;
    let to = if req.to.is_empty() { c.data.email.clone().into_iter().collect() } else { req.to.clone() };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let portal = ensure(&st, &ctx, customer, None).await?;
    let seller = ctx.profile(&st.db).await?;
    let company = seller.display_name();
    let (subject, body) =
        compose(company, &portal.url, req.language.as_deref().unwrap_or("both"), req.message.as_deref());
    let out = Outgoing {
        to: to.clone(),
        cc: req.cc.clone(),
        reply_to: seller.email.clone().or_else(|| Some(ctx.auth.email.clone())),
        from_name: Some(company.to_string()),
        subject: req.subject.clone().unwrap_or(subject),
        body,
        attachments: Vec::new(),
    };
    let sent = mailer.send_full(&out).await;
    ctx.audit(
        &st.db,
        "portal.emailed",
        json!({ "portal_id": portal.id, "customer_id": customer, "ok": sent.is_ok(), "recipients": to.len() + req.cc.len() }),
    )
    .await;
    if let Err(e) = sent {
        tracing::warn!("portal link email for customer {customer} failed: {e}");
        return Err(AppError::new(
            StatusCode::FAILED_DEPENDENCY,
            "email_failed",
            format!("The email was not sent: {e}"),
        ));
    }
    Ok(Json(json!({ "ok": true, "to": to, "portal": portal })))
}

/// "Send on WhatsApp" for the customer's portal link (its statement and documents): the link (created, or refreshed)
/// and the customer's phone for the `wa.me` link the browser opens; logged on the customer's timeline.
async fn whatsapp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, customer)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
    let c = customers::load(&st.db, &ctx, customer).await?;
    let portal = ensure(&st, &ctx, customer, None).await?;
    let log = sales::EmailLog {
        to: c.data.phone.clone().into_iter().collect(),
        origin: "whatsapp".into(),
        ok: true,
        by: Some(ctx.auth.name.clone()),
        at: sales::now(),
        ..Default::default()
    };
    sales::insert_log(&st, &ctx, "customer", customer, Some(customer), None, &log).await?;
    ctx.audit(&st.db, "portal.whatsapp", json!({ "portal_id": portal.id, "customer_id": customer })).await;
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    Ok(Json(json!({ "url": portal.url, "phone": c.data.phone, "company": company, "portal": portal })))
}

// ---------------------------------------------------------------------------
// Public endpoints (the customer's browser)
// ---------------------------------------------------------------------------

pub(crate) fn private(body: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store"), (header::HeaderName::from_static("x-robots-tag"), "noindex")], Json(body))
        .into_response()
}

/// The portal behind a public request, once the page proved it holds the link key. Unknown ids and
/// wrong proofs answer alike (404), so ids cannot be probed; revoked or expired links answer 410.
async fn authorize(st: &AppState, meta: &ReqMeta, headers: &HeaderMap, id: Uuid) -> AppResult<sqlx::postgres::PgRow> {
    st.guard.hit(&format!("portal:{}", meta.ip), 300, 3600).await?;
    let proof = headers
        .get("x-portal-proof")
        .and_then(|h| h.to_str().ok())
        .and_then(crypto::b64u_decode)
        .ok_or_else(AppError::not_found)?;
    let r = sqlx::query(
        "SELECT company_id, nonce, blob, proof_hash, open_quotes, expires_at, revoked_at, refreshed_at, last_viewed_at \
         FROM portals WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    if !crypto::ct_eq(&crypto::sha256(&proof), &r.get::<Vec<u8>, _>("proof_hash")) {
        return Err(AppError::not_found());
    }
    let expired = r.get::<Option<OffsetDateTime>, _>("expires_at").is_some_and(|e| e <= OffsetDateTime::now_utc());
    if expired || r.get::<Option<OffsetDateTime>, _>("revoked_at").is_some() {
        return Err(AppError::new(StatusCode::GONE, "portal_gone", "This link has expired or was revoked"));
    }
    Ok(r)
}

async fn public_view(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    sqlx::query("UPDATE portals SET views = views + 1, last_viewed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    // Use of a link is audited (ids and IP only) at most hourly, so a customer browsing does not flood the log.
    let last: Option<OffsetDateTime> = r.get("last_viewed_at");
    if last.is_none_or(|t| t < OffsetDateTime::now_utc() - Duration::hours(1)) {
        crate::audit(&st.db, Some(r.get("company_id")), None, "portal.viewed", json!({ "portal_id": id }), &meta.ip)
            .await;
    }
    let answers: Vec<Value> = sqlx::query(
        "SELECT quote_id, decision, created_at FROM portal_answers WHERE portal_id = $1 ORDER BY created_at",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?
    .iter()
    .map(|a| {
        json!({ "quote_id": a.get::<Uuid, _>("quote_id"), "decision": a.get::<String, _>("decision"),
                        "at": rfc3339(a.get("created_at")) })
    })
    .collect();
    Ok(private(json!({
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")),
        "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
        "expires_at": r.get::<Option<OffsetDateTime>, _>("expires_at").map(rfc3339),
        "refreshed_at": rfc3339(r.get("refreshed_at")),
        "answers": answers,
    })))
}

async fn public_file(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path((id, doc)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    authorize(&st, &meta, &headers, id).await?;
    let r = sqlx::query("SELECT nonce, blob FROM portal_files WHERE portal_id = $1 AND doc_id = $2")
        .bind(id)
        .bind(doc)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(private(json!({
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")),
        "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
    })))
}

#[derive(Deserialize)]
struct AnswerIn {
    decision: String,
    /// The quote's `version` on the page; a page opened before an edit (or without it) must reload.
    #[serde(default)]
    version: String,
}

#[derive(Deserialize)]
struct OpenQuote {
    id: Uuid,
    until: Option<String>,
}

/// The customer accepts or declines a quote. Only a quote of this customer that was open at the last
/// refresh, is still valid today, is still `sent` and is the version the page shows can be answered, once.
async fn public_answer(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path((id, quote)): Path<(Uuid, Uuid)>,
    Input(req): Input<AnswerIn>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    if !["accepted", "declined"].contains(&req.decision.as_str()) {
        return Err(AppError::field("decision", "invalid"));
    }
    let company: Uuid = r.get("company_id");
    let today = invoices::today();
    let closed = || AppError::conflict("quote_closed", "This quote can no longer be accepted or declined");
    let mut tx = st.db.begin().await?;
    // Read again under the row lock: a quote saved for another customer leaves this list in the same
    // kind of transaction (`sales::save_quote`), so it is either gone here or that save waits for us.
    let open: Value = sqlx::query_scalar("SELECT open_quotes FROM portals WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let open: Vec<OpenQuote> = serde_json::from_value(open).unwrap_or_default();
    if !open.iter().any(|q| q.id == quote && q.until.as_deref().and_then(v::parse_date).is_none_or(|d| d >= today)) {
        return Err(closed());
    }
    let q = sqlx::query("SELECT status, updated_at FROM quotes WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(quote)
        .bind(company)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(closed)?;
    if q.get::<String, _>("status") != "sent" {
        return Err(closed());
    }
    // Every save of a quote (price, lines, buyer) moves `updated_at`: the answer is for what the page shows.
    if rfc3339(q.get("updated_at")) != req.version {
        return Err(AppError::conflict(
            "quote_changed",
            "This quote changed after the page was opened; reload the page to see the new version",
        ));
    }
    sqlx::query("UPDATE quotes SET status = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(quote)
        .bind(company)
        .bind(&req.decision)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO portal_answers (id, portal_id, company_id, quote_id, decision) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(company)
    .bind(quote)
    .bind(&req.decision)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit(
        &st.db,
        Some(company),
        None,
        "portal.quote_answered",
        json!({ "portal_id": id, "quote_id": quote, "decision": req.decision }),
        &meta.ip,
    )
    .await;
    Ok(private(json!({ "quote_id": quote, "decision": req.decision })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoices::{InvoiceDoc, Payment};

    fn doc(kind: &str, number: &str, date: &str, price: &str, payments: Vec<(&str, &str, bool)>) -> Stored {
        let mut d = InvoiceDoc::default();
        d.input.issue_date = date.into();
        d.input.lines = vec![crate::invoices::Line {
            quantity: Decimal::ONE,
            unit_price: price.parse().unwrap(),
            tax_category: "S".into(),
            ..Default::default()
        }];
        d.payments = payments
            .into_iter()
            .map(|(date, amount, applied)| Payment {
                date: date.into(),
                amount: amount.parse().unwrap(),
                applied_with: applied.then(Uuid::new_v4),
                ..Default::default()
            })
            .collect();
        Stored {
            id: Uuid::new_v4(),
            kind: kind.into(),
            status: "issued".into(),
            number: Some(number.into()),
            doc: d,
            imported: None,
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
        }
    }

    /// A bad debt written off is no longer asked for; what is paid after it still shows as a payment.
    #[test]
    fn a_bad_debt_written_off_leaves_the_balance() {
        let mut inv = doc("invoice", "INV-9", "2026-01-10", "100", vec![("2026-08-01", "52.50", false)]);
        inv.doc.write_offs.push(crate::invoices::WriteOff {
            date: "2026-07-20".into(),
            amount: "105".parse().unwrap(),
            account: "6950".into(),
            ..Default::default()
        });
        let lines = statement(&[&inv]);
        let got: Vec<(&str, String)> = lines.iter().map(|e| (e.kind, e.amount.to_string())).collect();
        let want = [("invoice", "105.00"), ("write_off", "-105"), ("payment", "-52.50"), ("write_off", "52.50")];
        assert_eq!(got, want.map(|(k, a)| (k, a.to_string())));
        assert!(lines.iter().map(|e| e.amount).sum::<Decimal>().is_zero(), "the customer owes nothing");
    }

    #[test]
    fn statement_follows_the_ledger_and_skips_applied_credit() {
        let inv = doc(
            "invoice",
            "INV-1",
            "2026-01-10",
            "1000",
            vec![("2026-01-10", "300", false), ("2026-02-01", "210", true)],
        );
        let cn = doc(
            "credit_note",
            "CN-1",
            "2026-02-01",
            "400",
            vec![("2026-02-01", "210", true), ("2026-03-01", "100", false)],
        );
        let mut draft = doc("invoice", "", "2026-01-01", "50", vec![]);
        draft.status = "draft".into();
        let lines = statement(&[&cn, &inv, &draft]);
        let got: Vec<(&str, &str, String)> =
            lines.iter().map(|e| (e.date.as_str(), e.kind, e.amount.to_string())).collect();
        assert_eq!(
            got,
            [
                ("2026-01-10", "invoice", "1050.00".to_string()),
                ("2026-01-10", "payment", "-300".to_string()),
                ("2026-02-01", "credit_note", "-420.00".to_string()),
                ("2026-03-01", "refund", "100".to_string()),
            ],
            "drafts and applied credit stay out; a document comes before its payment on the same day"
        );
        let balance: Decimal = lines.iter().map(|e| e.amount).sum();
        assert_eq!(
            balance,
            inv.doc.totals().due - cn.doc.totals().due,
            "the closing balance is what the invoices still ask less the credit left"
        );
    }

    #[test]
    fn proof_is_bound_to_the_key() {
        assert_ne!(proof(&[1; 32]), proof(&[2; 32]));
        assert_ne!(proof(&[1; 32]).as_slice(), crypto::sha256(&[1; 32]).as_slice(), "domain-separated");
    }
}
