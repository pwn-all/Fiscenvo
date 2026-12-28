//! Supplier portal (docs/SUPPLIERS.md): one private link per supplier to the purchase orders it was sent (to
//! acknowledge or reject), its bills and their payment state, and remittance advice of the batches that paid
//! them; the supplier can send an invoice (PDF or PINT AE XML) against one of its open orders.
//!
//! The customer portal's design (`portal.rs`, docs/PORTAL.md): the snapshot is encrypted with a random key that
//! exists in plain form only in the link's URL fragment (`/sp/{id}#{key}`) and, sealed with the company key, in
//! `supplier_portals.key_enc`; the page proves it holds the key (`X-Portal-Proof`), the server keeps only a hash
//! of that proof. What the supplier sends (an invoice file, the note of an answer) is sealed at once to the
//! link's own X25519 key (`upload_public`), whose secret only a member's request opens: the server cannot read
//! it on its own. A member's request then moves the invoice into the purchases inbox (incoming e-invoices for
//! XML, the document inbox for a PDF), where it is checked and approved like any other: the supplier never
//! writes the books.

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::Engine;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::ReqMeta;
use crate::company::{CompanyCtx, CompanyProfile, Role};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, BillPayment, StoredExpense};
use crate::mail::Outgoing;
use crate::portal::{private, proof};
use crate::purchasing::{self, Po};
use crate::registry::Rotated;
use crate::sales::{self, SendReq};
use crate::supplier_payments::{self, Batch, BillRow};
use crate::suppliers::{self, Profile};
use crate::validate::Input;
use crate::{AppState, invoices, rfc3339, statements};

/// Expiry of a new link unless the member picks another (0: never).
const DEFAULT_DAYS: u32 = 90;
/// A PDF invoice; an XML one is at most 2 MB like any incoming e-invoice.
const FILE_MAX: usize = 5 * 1024 * 1024;
const XML_MAX: usize = 2 * 1024 * 1024;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "supplier_portals.key_enc",
        aad: "supplier-portals-key",
        select: "SELECT id, key_enc AS data FROM supplier_portals WHERE company_id = $1",
        update: "UPDATE supplier_portals SET key_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "supplier_portals.upload_secret_enc",
        aad: "supplier-portals-upload",
        select: "SELECT id, upload_secret_enc AS data FROM supplier_portals WHERE company_id = $1",
        update: "UPDATE supplier_portals SET upload_secret_enc = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/suppliers/{id}/portal", get(read).post(create).delete(revoke))
        .route("/api/companies/{cid}/suppliers/{id}/portal/email", post(email))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/supplier-portal/{id}", get(public_view))
        .route("/api/supplier-portal/{id}/orders/{po}", post(public_answer))
        .route("/api/supplier-portal/{id}/invoices", post(public_upload))
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

/// Orders a supplier may answer: sent to it and not finished or cancelled.
fn answerable(status: &str) -> bool {
    matches!(status, "sent" | "partially_received" | "received")
}

/// What every supplier portal of the company is built from, loaded once per refresh round.
struct Books {
    /// The database's time before anything was read: a portal is never overwritten by older books.
    at: OffsetDateTime,
    seller: CompanyProfile,
    logo: Option<String>,
    /// Every profile: an order belongs to one of them (`suppliers::of_order`).
    suppliers: Vec<Profile>,
    orders: Vec<Po>,
    bills: Vec<BillRow>,
    /// Every purchase in the books, for what the supplier's statement says.
    purchases: Vec<StoredExpense>,
    batches: Vec<Batch>,
    /// Which batch the payments bank lines recorded on `bills` belong to: its remittance advice tells of them.
    batched: HashMap<Uuid, Uuid>,
}

async fn books(st: &AppState, ctx: &CompanyCtx) -> AppResult<Books> {
    let at = sqlx::query_scalar("SELECT now()").fetch_one(&st.db).await?;
    let bills = supplier_payments::linked_bills(st, ctx).await?;
    let lines: Vec<Uuid> = bills.iter().flat_map(|r| r.e.data.paid()).filter_map(|p| p.by).collect();
    Ok(Books {
        at,
        seller: ctx.profile(&st.db).await?,
        logo: sales::company_logo(st, ctx).await?,
        suppliers: suppliers::load_all(st, ctx).await?,
        orders: purchasing::load_all(st, ctx).await?,
        purchases: expenses::load_range(st, ctx, None, None).await?,
        batches: supplier_payments::load_batches(st, ctx).await?,
        batched: crate::bank::batch_payments(st, ctx, &lines).await?,
        bills,
    })
}

/// What was paid on `r` outside the batches whose remittance advice is shown (`told`): by hand, by a bank line or when it
/// was bought, a cheque returned negative and what the bank then paid of it. Credit set against it and retention held back
/// are no payments.
fn payments(b: &Books, r: &BillRow, told: &[&Batch]) -> Vec<Value> {
    let d = &r.e.data;
    let row = |date: &str, amount: Decimal| json!({ "date": date, "currency": d.currency, "amount": amount, "number": d.document_number, "bill_date": d.date });
    // Settled by a batch before bills had payments: whole, on the bill itself.
    let whole = told.iter().any(|t| t.data.items.iter().any(|i| i.expense_id == r.e.id));
    if !r.e.is_bill() {
        let on = d.paid_date().filter(|_| !whole && r.state == "paid" && d.reversal.is_none());
        return on.map(|on| row(&on.to_string(), r.original_amount())).into_iter().collect();
    }
    // What the batch paid by cheque `c`: its first payment, whose ids are in the order they were recorded.
    let issued =
        |c: Uuid| d.paid().iter().filter(|p| p.cheque == Some(c) && p.amount > Decimal::ZERO).map(|p| p.id).min();
    let in_batch = |p: &BillPayment| {
        let line = b.batched.get(&p.id).is_some_and(|id| told.iter().any(|t| t.id == *id));
        let cheque =
            p.cheque.is_some_and(|c| told.iter().any(|t| t.data.cheques.contains(&c)) && issued(c) == Some(p.id));
        line || cheque || (whole && p.id == r.e.id)
    };
    d.paid().iter().filter(|p| money(p) && !in_batch(p)).map(|p| row(&p.date, p.amount)).collect()
}

/// A payment that moved money to the supplier.
fn money(p: &BillPayment) -> bool {
    p.applied_with.is_none() && p.method != "retention"
}

struct Snapshot {
    plain: Zeroizing<Vec<u8>>,
    /// Orders the supplier may still answer, and those it may send an invoice for: `[{ id }]`.
    open: Value,
    billable: Value,
}

/// One supplier's page: only its own orders, bills and payments ever enter it.
fn snapshot(b: &Books, p: &Profile, answered: &HashSet<Uuid>) -> Snapshot {
    let d = &p.data;
    let (mut orders, mut open, mut billable) = (Vec::new(), Vec::new(), Vec::new());
    for o in b.orders.iter().filter(|o| {
        o.status != "draft" && suppliers::of_order(&b.suppliers, &o.doc.input).is_some_and(|x| x.id == p.id)
    }) {
        let i = &o.doc.input;
        let t = o.doc.totals();
        let answer = o.doc.supplier_ack.as_ref().map(|a| a.decision.clone());
        if answerable(&o.status) && answer.is_none() && !answered.contains(&o.id) {
            open.push(json!({ "id": o.id }));
        }
        if purchasing::allowed(&o.status, "bill") {
            billable.push(json!({ "id": o.id }));
        }
        let lines: Vec<Value> = i
            .lines
            .iter()
            .map(|l| {
                json!({ "description": l.description, "quantity": l.quantity, "unit_code": l.unit_code,
                             "unit_price": l.unit_price, "tax_category": i.supplier_category(l) })
            })
            .collect();
        orders.push(json!({
            "id": o.id, "number": o.number, "status": o.status, "issue_date": i.issue_date, "expected_date": i.expected_date,
            "currency": i.currency, "net": t.net, "vat": t.vat, "total": t.total, "notes": i.notes, "lines": lines,
            "answer": answer, "version": rfc3339(o.updated_at),
        }));
    }
    let bills: Vec<Value> = b
        .bills
        .iter()
        .filter(|r| r.e.data.supplier_id == Some(p.id))
        .map(|r| {
            // A batch not sent, or a hold of our own, is not news to them.
            let paid = r.e.data.paid().iter().filter(|p| money(p) || p.method == "advance");
            let in_part = paid.map(|p| p.amount).sum::<Decimal>() > Decimal::ZERO;
            let state = match r.state {
                "scheduled" | "on_hold" | "unpaid" if in_part => "partly_paid",
                "scheduled" | "on_hold" => "unpaid",
                state => state,
            };
            json!({ "id": r.e.id, "number": r.e.data.document_number, "date": r.e.data.date, "due_date": r.due,
                    "currency": r.e.data.currency, "amount": r.amount, "state": state,
                    "original_amount": r.original_amount(), "outstanding": r.outstanding(),
                    "paid_at": (state == "paid").then(|| r.e.settled_on().map(|d| d.to_string())).flatten() })
        })
        .collect();
    // What is still to be paid is what our own statement of the supplier says: the bills less its credit notes and the
    // advances still open.
    let today = invoices::today();
    let accounts = statements::supplier_statement(&b.purchases, &b.suppliers, p, today, today).accounts;
    let balances: Vec<Value> =
        accounts.iter().map(|a| json!({ "currency": a.currency, "amount": a.closing })).collect();
    let credits: Vec<Value> = accounts
        .iter()
        .flat_map(|a| &a.items)
        .filter(|i| matches!(i.kind, "credit_note" | "advance") && i.open < Decimal::ZERO)
        .map(|i| {
            json!({ "id": i.doc_id, "kind": i.kind, "number": Some(&i.number).filter(|n| !n.is_empty()), "date": i.date,
                    "currency": i.currency, "amount": i.open })
        })
        .collect();
    let told: Vec<&Batch> = b.batches.iter().filter(|x| matches!(x.status.as_str(), "sent" | "paid")).collect();
    let own = b.bills.iter().filter(|r| r.e.data.supplier_id == Some(p.id));
    let mut paid: Vec<Value> = own.flat_map(|r| payments(b, r, &told)).collect();
    paid.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    let mut remittances = Vec::new();
    for batch in &told {
        for t in supplier_payments::remittances(&batch.data.items) {
            let first = t.items[0];
            if first.supplier_id != Some(p.id) {
                continue;
            }
            let items: Vec<Value> = t
                .items
                .iter()
                .map(|i| json!({ "number": i.bill_number, "date": i.bill_date, "amount": i.amount }))
                .collect();
            remittances.push(json!({
                "number": batch.number, "reference": first.end_to_end, "execution_date": batch.data.execution_date,
                "sent_at": batch.data.sent_at, "currency": batch.data.currency, "amount": t.amount,
                "status": batch.status, "bills": items,
            }));
        }
    }
    let s = &b.seller;
    let page = json!({
        "v": 1, "generated_at": rfc3339(OffsetDateTime::now_utc()),
        "buyer": { "name": s.display_name(), "legal_name_ar": s.legal_name_ar, "trn": s.trn, "email": s.email,
                   "phone": s.phone, "website": s.website, "brand_color": s.brand_color },
        "logo": b.logo, "supplier": { "name": d.name },
        "orders": orders, "bills": bills, "credits": credits, "balances": balances, "remittances": remittances,
        "payments": paid,
    });
    let plain = Zeroizing::new(serde_json::to_vec(&page).expect("supplier portal snapshot serialises"));
    Snapshot { plain, open: Value::Array(open), billable: Value::Array(billable) }
}

fn seal(id: Uuid, key: &[u8; 32], plain: &[u8]) -> ([u8; 12], Vec<u8>) {
    let nonce = crypto::random_bytes();
    (nonce, sales::seal_share(key, &nonce, format!("supplier-portal:{id}").as_bytes(), plain))
}

async fn answered(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    Ok(sqlx::query_scalar::<_, Uuid>("SELECT po_id FROM supplier_portal_answers WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .collect())
}

/// Rebuilds one portal from the books, unless a refresh from newer books got there first.
async fn refresh(
    st: &AppState,
    ctx: &CompanyCtx,
    b: &Books,
    id: Uuid,
    supplier: Uuid,
    key: &[u8; 32],
) -> AppResult<()> {
    let p = suppliers::load(st, ctx, supplier).await?;
    let snap = snapshot(b, &p, &answered(st, ctx).await?);
    let (nonce, blob) = seal(id, key, &snap.plain);
    sqlx::query(
        "UPDATE supplier_portals SET nonce = $2, blob = $3, open_orders = $4, bill_orders = $5, refreshed_at = $6 \
         WHERE id = $1 AND refreshed_at <= $6",
    )
    .bind(id)
    .bind(nonce.as_slice())
    .bind(blob)
    .bind(&snap.open)
    .bind(&snap.billable)
    .bind(b.at)
    .execute(&st.db)
    .await?;
    Ok(())
}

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

/// The supplier's live link (not revoked, not expired) and its key.
async fn live(st: &AppState, ctx: &CompanyCtx, supplier: Uuid) -> AppResult<Option<(PortalOut, Secret32)>> {
    let Some(r) = sqlx::query(
        "SELECT id, key_enc, expires_at, views, last_viewed_at, refreshed_at, created_at FROM supplier_portals \
         WHERE company_id = $1 AND supplier_id = $2 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ctx.id)
    .bind(supplier)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = r.get("id");
    let key = crypto::decrypt_key(
        &ctx.dek,
        format!("supplier-portals-key:{id}").as_bytes(),
        &r.get::<Vec<u8>, _>("key_enc"),
    )?;
    let out = PortalOut {
        id,
        url: format!("{}/sp/{id}#{}", st.cfg.public_url.trim_end_matches('/'), crypto::b64u(&key[..])),
        expires_at: r.get::<Option<OffsetDateTime>, _>("expires_at").map(rfc3339),
        views: r.get("views"),
        last_viewed_at: r.get::<Option<OffsetDateTime>, _>("last_viewed_at").map(rfc3339),
        refreshed_at: rfc3339(r.get("refreshed_at")),
        created_at: rfc3339(r.get("created_at")),
    };
    Ok(Some((out, key)))
}

/// Suppliers with a live link (the suppliers list marks them).
pub async fn live_suppliers(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    Ok(sqlx::query_scalar::<_, Uuid>(
        "SELECT supplier_id FROM supplier_portals WHERE company_id = $1 AND revoked_at IS NULL \
         AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect())
}

/// Refreshes the profile's portal, if it has one, after something of the supplier changed. Never fails the
/// change itself: the next refresh catches up.
pub async fn touch(st: &AppState, ctx: &CompanyCtx, supplier: Uuid) {
    let run = Box::pin(async {
        if let Some((p, key)) = live(st, ctx, supplier).await? {
            refresh(st, ctx, &books(st, ctx).await?, p.id, supplier, &key).await?;
        }
        AppResult::Ok(())
    });
    if let Err(e) = run.await {
        tracing::warn!("supplier portal refresh failed for supplier {supplier}: {e:?}");
    }
}

/// `touch` for the supplier an order belongs to.
pub async fn touch_order(st: &AppState, ctx: &CompanyCtx, o: &purchasing::PoInput) {
    match suppliers::load_all(st, ctx).await {
        Ok(all) => {
            if let Some(p) = suppliers::of_order(&all, o) {
                touch(st, ctx, p.id).await;
            }
        }
        Err(e) => tracing::warn!("supplier portal refresh skipped: {e:?}"),
    }
}

/// Due work while a member's request holds the key: answers go into the orders, invoices into the purchases
/// inbox, and every live portal is rebuilt.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let answers = apply_answers(st, ctx).await?;
    let invoices = open_uploads(st, ctx).await?;
    let rows = sqlx::query(
        "SELECT id, supplier_id, key_enc FROM supplier_portals WHERE company_id = $1 AND revoked_at IS NULL \
         AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    if rows.is_empty() {
        return Ok(json!({ "answers": answers, "invoices": invoices, "refreshed": 0 }));
    }
    let b = books(st, ctx).await?;
    let mut refreshed = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        let key = crypto::decrypt_key(
            &ctx.dek,
            format!("supplier-portals-key:{id}").as_bytes(),
            &r.get::<Vec<u8>, _>("key_enc"),
        )?;
        match refresh(st, ctx, &b, id, r.get("supplier_id"), &key).await {
            Ok(()) => refreshed += 1,
            Err(e) => tracing::warn!("supplier portal {id} refresh failed: {e:?}"),
        }
    }
    Ok(json!({ "answers": answers, "invoices": invoices, "refreshed": refreshed }))
}

/// The secret that opens what suppliers sent through a link.
async fn upload_secret(st: &AppState, ctx: &CompanyCtx, portal: Uuid) -> AppResult<Secret32> {
    let enc: Vec<u8> =
        sqlx::query_scalar("SELECT upload_secret_enc FROM supplier_portals WHERE id = $1 AND company_id = $2")
            .bind(portal)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    Ok(crypto::decrypt_key(&ctx.dek, format!("supplier-portals-upload:{portal}").as_bytes(), &enc)?)
}

fn note_aad(company: Uuid, id: Uuid) -> Vec<u8> {
    format!("supplier-note:{company}:{id}").into_bytes()
}

fn upload_aad(company: Uuid, id: Uuid) -> Vec<u8> {
    format!("supplier-upload:{company}:{id}").into_bytes()
}

/// Writes suppliers' answers (with their notes) into the encrypted orders. An order changed meanwhile is
/// written by the next request. Returns how many were written.
pub async fn apply_answers(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    if ctx.role < Role::Accountant {
        return Ok(0);
    }
    let rows = sqlx::query(
        "SELECT id, portal_id, po_id, decision, note_sealed, created_at FROM supplier_portal_answers \
         WHERE company_id = $1 AND applied_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut n = 0;
    for r in rows {
        let id: Uuid = r.get("id");
        let note = match r.get::<Option<Vec<u8>>, _>("note_sealed") {
            Some(sealed) => {
                let secret = upload_secret(st, ctx, r.get("portal_id")).await?;
                let plain = crypto::open_sealed(&secret, &note_aad(ctx.id, id), &sealed)?;
                Some(String::from_utf8_lossy(&plain).into_owned())
            }
            None => None,
        };
        let mut po = purchasing::load(st, ctx, r.get("po_id")).await?;
        po.doc.supplier_ack =
            Some(purchasing::SupplierAck { decision: r.get("decision"), at: rfc3339(r.get("created_at")), note });
        match purchasing::save(st, ctx, &mut po).await {
            Ok(()) => {}
            Err(AppError::Api { code: "purchase_order_changed", .. }) => continue,
            Err(e) => return Err(e),
        }
        let first = sqlx::query(
            "UPDATE supplier_portal_answers SET applied_at = now(), note_sealed = NULL WHERE id = $1 AND applied_at IS NULL",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        // Each answer is applied once (`applied_at`), also by two requests at once: an acknowledged order is
        // heard of once.
        if first.rows_affected() == 0 {
            continue;
        }
        if r.get::<String, _>("decision") == "accepted" {
            crate::rules::emit(st, ctx.id, "purchase_order", po.id, "acknowledged", &[], &[]).await;
        }
        n += 1;
    }
    Ok(n)
}

/// What the supplier's browser sent, sealed until a member's request opens it.
#[derive(Serialize, Deserialize)]
struct Upload {
    filename: String,
    file: String,
}

/// Moves invoices suppliers sent into the purchases inbox: XML among the incoming e-invoices (checked and
/// converted there, billing the order), a PDF into the document inbox. Each upload lands once: rows are taken
/// with `SKIP LOCKED` and land in the same transaction that drops the sealed copy.
pub async fn open_uploads(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    if ctx.role < Role::Accountant {
        return Ok(0);
    }
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM supplier_uploads WHERE company_id = $1 AND sealed IS NOT NULL)",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?;
    if !pending {
        return Ok(0);
    }
    let profiles = suppliers::load_all(st, ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let rows = sqlx::query(
        "SELECT u.id, u.portal_id, u.po_id, u.kind, u.sealed, p.supplier_id FROM supplier_uploads u \
         JOIN supplier_portals p ON p.id = u.portal_id \
         WHERE u.company_id = $1 AND u.sealed IS NOT NULL ORDER BY u.created_at FOR UPDATE OF u SKIP LOCKED",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut n = 0;
    for r in &rows {
        let id: Uuid = r.get("id");
        let secret = upload_secret(st, ctx, r.get("portal_id")).await?;
        let plain = crypto::open_sealed(&secret, &upload_aad(ctx.id, id), r.get::<Vec<u8>, _>("sealed").as_slice())?;
        let up: Upload =
            serde_json::from_slice(&plain).map_err(|_| AppError::internal("unreadable supplier upload"))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&up.file)
            .map_err(|_| AppError::internal("unreadable supplier upload"))?;
        let po: Option<Uuid> = r.get("po_id");
        let landed = if r.get::<String, _>("kind") == "xml" {
            let xml = String::from_utf8_lossy(&bytes).into_owned();
            crate::inbound::insert_from_supplier(&mut tx, ctx, xml, Some(up.filename), po).await?
        } else {
            // The document inbox, through its own insert (one store, sealed with the company key): Files shows
            // it under "From records" like every inbox document (files::attachments).
            let supplier =
                profiles.iter().find(|p| p.id == r.get::<Uuid, _>("supplier_id")).map(|p| p.data.name.clone());
            let data = crate::documents::DocData {
                filename: up.filename,
                uploaded_by: format!("{} (supplier portal)", supplier.unwrap_or_default()),
                ..Default::default()
            };
            crate::documents::insert_in(&mut tx, ctx, &data, &bytes, "application/pdf").await?
        };
        sqlx::query("UPDATE supplier_uploads SET sealed = NULL, landed_id = $2, opened_at = now() WHERE id = $1")
            .bind(id)
            .bind(landed)
            .execute(&mut *tx)
            .await?;
        n += 1;
    }
    tx.commit().await?;
    for r in &rows {
        ctx.audit(
            &st.db,
            "supplier_portal.invoice_received",
            json!({ "upload_id": r.get::<Uuid, _>("id"), "kind": r.get::<String, _>("kind") }),
        )
        .await;
    }
    Ok(n)
}

// ---------------------------------------------------------------------------
// Member endpoints
// ---------------------------------------------------------------------------

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, supplier)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    suppliers::load(&st, &ctx, supplier).await?;
    let portal = live(&st, &ctx, supplier).await?.map(|p| p.0);
    Ok(Json(json!({ "portal": portal, "email_enabled": crate::smtp::enabled(&st, ctx.id).await? })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateIn {
    expires_days: Option<u32>,
}

/// The supplier's live link with a fresh snapshot, or a new link.
async fn ensure(st: &AppState, ctx: &CompanyCtx, supplier: Uuid, days: Option<u32>) -> AppResult<PortalOut> {
    if days.is_some_and(|d| d > 365) {
        return Err(AppError::field("expires_days", "out_of_range"));
    }
    let p = suppliers::load(st, ctx, supplier).await?;
    let until = |d: u32| (d > 0).then(|| OffsetDateTime::now_utc() + Duration::days(d.into()));
    let b = books(st, ctx).await?;
    match live(st, ctx, supplier).await? {
        Some((out, key)) => {
            if let Some(d) = days {
                sqlx::query("UPDATE supplier_portals SET expires_at = $2 WHERE id = $1")
                    .bind(out.id)
                    .bind(until(d))
                    .execute(&st.db)
                    .await?;
            }
            refresh(st, ctx, &b, out.id, supplier, &key).await?;
        }
        None => {
            let (id, key) = (Uuid::new_v4(), crypto::random_key());
            let (upload_secret, upload_public) = crypto::keypair();
            let snap = snapshot(&b, &p, &answered(st, ctx).await?);
            let (nonce, blob) = seal(id, &key, &snap.plain);
            let mut tx = ctx.begin(&st.db).await?;
            // An expired link makes way for the new one (and stays refused).
            sqlx::query(
                "UPDATE supplier_portals SET revoked_at = now() WHERE company_id = $1 AND supplier_id = $2 \
                 AND revoked_at IS NULL AND expires_at <= now()",
            )
            .bind(ctx.id)
            .bind(supplier)
            .execute(&mut *tx)
            .await?;
            let inserted = sqlx::query(
                "INSERT INTO supplier_portals (id, company_id, supplier_id, nonce, blob, key_enc, proof_hash, upload_public, \
                 upload_secret_enc, open_orders, bill_orders, expires_at, refreshed_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            )
            .bind(id)
            .bind(ctx.id)
            .bind(supplier)
            .bind(nonce.as_slice())
            .bind(blob)
            .bind(crypto::encrypt(&ctx.dek, format!("supplier-portals-key:{id}").as_bytes(), key.as_ref()))
            .bind(crypto::sha256(&proof(&key)).as_slice())
            .bind(upload_public.as_slice())
            .bind(crypto::encrypt(&ctx.dek, format!("supplier-portals-upload:{id}").as_bytes(), upload_secret.as_ref()))
            .bind(&snap.open)
            .bind(&snap.billable)
            .bind(until(days.unwrap_or(DEFAULT_DAYS)))
            .bind(b.at)
            .execute(&mut *tx)
            .await;
            match inserted {
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                    return Err(AppError::conflict("conflict", "A link for this supplier was just created; reload"));
                }
                r => r?,
            };
            tx.commit().await?;
            ctx.audit(&st.db, "supplier_portal.created", json!({ "portal_id": id, "supplier_id": supplier })).await;
        }
    }
    Ok(live(st, ctx, supplier).await?.ok_or_else(AppError::not_found)?.0)
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, supplier)): Path<(Uuid, Uuid)>,
    Input(req): Input<CreateIn>,
) -> AppResult<Json<PortalOut>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(ensure(&st, &ctx, supplier, req.expires_days).await?))
}

async fn revoke(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, supplier)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE supplier_portals SET revoked_at = now() WHERE company_id = $1 AND supplier_id = $2 AND revoked_at IS NULL RETURNING id",
    )
    .bind(ctx.id)
    .bind(supplier)
    .fetch_all(&st.db)
    .await?;
    if ids.is_empty() {
        return Err(AppError::not_found());
    }
    for id in ids {
        ctx.audit(&st.db, "supplier_portal.revoked", json!({ "portal_id": id, "supplier_id": supplier })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

fn compose(company: &str, url: &str, lang: &str, message: Option<&str>) -> (String, String) {
    let subject_en = format!("Your supplier page with {company}");
    let subject_ar = format!("صفحة المورّد لدى {company}");
    let en = format!(
        "{company} has set up a private page for you as its supplier: the purchase orders it sent you (to \
         acknowledge or reject), your invoices and their payment status, and remittance advice of our payments. \
         You can also send us an invoice there, against an order.\n\nOpen your supplier page: {url}\n\n\
         Keep this link to yourself: anyone who has it can see this page."
    );
    let ar = format!(
        "أعدّت {company} صفحة خاصة بكم بصفتكم مورّداً لها: أوامر الشراء المرسلة إليكم (لتأكيدها أو رفضها)، \
         وفواتيركم وحالة سدادها، وإشعارات الدفع. ويمكنكم أيضاً إرسال فاتورة إلينا من خلالها مقابل أمر شراء.\n\n\
         افتحوا صفحتكم: {url}\n\nيرجى عدم مشاركة هذا الرابط: كل من يملكه يستطيع الاطلاع على هذه الصفحة."
    );
    let lead = message.map(|m| format!("{m}\n\n")).unwrap_or_default();
    let (en, ar) = (format!("{lead}{en}\n\n{company}"), format!("{lead}{ar}\n\n{company}"));
    match lang {
        "en" => (subject_en, en),
        "ar" => (subject_ar, ar),
        _ => (format!("{subject_en} / {subject_ar}"), format!("{en}\n\n———\n\n{ar}")),
    }
}

/// Emails the supplier its portal link (creating or refreshing it first).
async fn email(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, supplier)): Path<(Uuid, Uuid)>,
    Input(req): Input<SendReq>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    st.guard.hit(&format!("supplier-email:{}", ctx.id), 200, 3600).await?;
    req.validate()?;
    let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(|| {
        AppError::conflict("email_disabled", "No SMTP server is configured for this company or this server")
    })?;
    let p = suppliers::load(&st, &ctx, supplier).await?;
    let to = if req.to.is_empty() { p.data.email.clone().into_iter().collect() } else { req.to.clone() };
    if to.is_empty() {
        return Err(AppError::field("to", "required"));
    }
    let portal = ensure(&st, &ctx, supplier, None).await?;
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
        "supplier_portal.emailed",
        json!({ "portal_id": portal.id, "supplier_id": supplier, "ok": sent.is_ok(), "recipients": to.len() + req.cc.len() }),
    )
    .await;
    if let Err(e) = sent {
        tracing::warn!("supplier portal email for supplier {supplier} failed: {e}");
        return Err(crate::mail::not_sent(&e));
    }
    Ok(Json(json!({ "ok": true, "to": to, "portal": portal })))
}

// ---------------------------------------------------------------------------
// Public endpoints (the supplier's browser)
// ---------------------------------------------------------------------------

/// The portal behind a public request, once the page proved it holds the link key. Unknown ids and wrong
/// proofs answer alike (404); revoked or expired links answer 410.
async fn authorize(st: &AppState, meta: &ReqMeta, headers: &HeaderMap, id: Uuid) -> AppResult<sqlx::postgres::PgRow> {
    st.guard.hit(&format!("portal:{}", meta.network()), 300, 3600).await?;
    let proof = headers
        .get("x-portal-proof")
        .and_then(|h| h.to_str().ok())
        .and_then(crypto::b64u_decode)
        .ok_or_else(AppError::not_found)?;
    let r = sqlx::query(
        "SELECT company_id, nonce, blob, proof_hash, upload_public, expires_at, revoked_at, refreshed_at, last_viewed_at \
         FROM supplier_portals WHERE id = $1",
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
    sqlx::query("UPDATE supplier_portals SET views = views + 1, last_viewed_at = now() WHERE id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    let last: Option<OffsetDateTime> = r.get("last_viewed_at");
    if last.is_none_or(|t| t < OffsetDateTime::now_utc() - Duration::hours(1)) {
        crate::audit(
            &st.db,
            Some(r.get("company_id")),
            None,
            "supplier_portal.viewed",
            json!({ "portal_id": id }),
            &meta.ip,
        )
        .await;
    }
    let answers: Vec<Value> =
        sqlx::query("SELECT po_id, decision, created_at FROM supplier_portal_answers WHERE portal_id = $1 ORDER BY created_at")
            .bind(id)
            .fetch_all(&st.db)
            .await?
            .iter()
            .map(|a| json!({ "po_id": a.get::<Uuid, _>("po_id"), "decision": a.get::<String, _>("decision"), "at": rfc3339(a.get("created_at")) }))
            .collect();
    let uploads: Vec<Value> = sqlx::query(
        "SELECT id, po_id, kind, created_at, opened_at FROM supplier_uploads WHERE portal_id = $1 ORDER BY created_at DESC LIMIT 100",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?
    .iter()
    .map(|u| {
        json!({ "id": u.get::<Uuid, _>("id"), "po_id": u.get::<Option<Uuid>, _>("po_id"), "kind": u.get::<String, _>("kind"),
                "at": rfc3339(u.get("created_at")), "received": u.get::<Option<OffsetDateTime>, _>("opened_at").is_some() })
    })
    .collect();
    Ok(private(json!({
        "nonce": crypto::b64u(&r.get::<Vec<u8>, _>("nonce")),
        "data": crypto::b64u(&r.get::<Vec<u8>, _>("blob")),
        "expires_at": r.get::<Option<OffsetDateTime>, _>("expires_at").map(rfc3339),
        "refreshed_at": rfc3339(r.get("refreshed_at")),
        "answers": answers,
        "uploads": uploads,
    })))
}

#[derive(Deserialize)]
struct Listed {
    id: Uuid,
}

/// Whether `po` is in a portal's list (`open_orders` or `bill_orders`), read under the portal row's lock.
async fn listed(db: &mut sqlx::PgConnection, id: Uuid, column: &str, po: Uuid) -> AppResult<bool> {
    let list: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {column} FROM supplier_portals WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_one(db)
    .await?;
    Ok(serde_json::from_value::<Vec<Listed>>(list).unwrap_or_default().iter().any(|o| o.id == po))
}

#[derive(Deserialize)]
struct AnswerIn {
    decision: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    note: Option<String>,
}

/// The supplier acknowledges (accepts) or rejects an order, once: only an order of this supplier that was open
/// at the last refresh, is still sent or being received, and is the version the page shows.
async fn public_answer(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path((id, po)): Path<(Uuid, Uuid)>,
    Input(req): Input<AnswerIn>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    if !["accepted", "rejected"].contains(&req.decision.as_str()) {
        return Err(AppError::field("decision", "invalid"));
    }
    let note = req.note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if note.as_ref().is_some_and(|n| n.chars().count() > 1000) {
        return Err(AppError::field("note", "too_long"));
    }
    let company: Uuid = r.get("company_id");
    let closed = || AppError::conflict("order_closed", "This order can no longer be acknowledged or rejected");
    let mut tx = crate::db::begin(&st.db).await?;
    if !listed(&mut tx, id, "open_orders", po).await? {
        return Err(closed());
    }
    let o = sqlx::query("SELECT status, updated_at FROM purchase_orders WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(po)
        .bind(company)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(closed)?;
    if !answerable(&o.get::<String, _>("status")) {
        return Err(closed());
    }
    if rfc3339(o.get("updated_at")) != req.version {
        return Err(AppError::conflict(
            "order_changed",
            "This order changed after the page was opened; reload the page",
        ));
    }
    let answer = Uuid::now_v7();
    let public: [u8; 32] =
        r.get::<Vec<u8>, _>("upload_public").try_into().map_err(|_| AppError::internal("bad portal key"))?;
    let sealed = note.map(|n| crypto::seal(&public, &note_aad(company, answer), n.as_bytes())).transpose()?;
    let inserted = sqlx::query(
        "INSERT INTO supplier_portal_answers (id, portal_id, company_id, po_id, decision, note_sealed) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(answer)
    .bind(id)
    .bind(company)
    .bind(po)
    .bind(&req.decision)
    .bind(sealed)
    .execute(&mut *tx)
    .await;
    match inserted {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => return Err(closed()),
        r => r?,
    };
    tx.commit().await?;
    crate::audit(
        &st.db,
        Some(company),
        None,
        "supplier_portal.order_answered",
        json!({ "portal_id": id, "purchase_order_id": po, "decision": req.decision }),
        &meta.ip,
    )
    .await;
    Ok(private(json!({ "po_id": po, "decision": req.decision })))
}

#[derive(Deserialize)]
struct UploadIn {
    po_id: Uuid,
    filename: String,
    /// A data URL (`data:…;base64,…`) of the PDF or XML file.
    file: String,
}

/// What a file is: a PDF without active content (it opens inline in the inbox: `recruit::pdf_active`), or a UBL
/// invoice or credit note (PINT AE) that parses. Anything else is refused and never stored.
fn kind_of(bytes: &[u8]) -> AppResult<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        if crate::recruit::pdf_active(bytes) {
            return Err(AppError::field("file", "active_content"));
        }
        return Ok("pdf");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| AppError::field("file", "invalid_type"))?;
    if !text.trim_start_matches('\u{feff}').trim_start().starts_with('<') {
        return Err(AppError::field("file", "invalid_type"));
    }
    if bytes.len() > XML_MAX {
        return Err(AppError::field("file", "too_large"));
    }
    crate::inbound::parse_ubl(text).map_err(|_| AppError::field("file", "invalid_document"))?;
    Ok("xml")
}

/// The supplier sends an invoice (PDF or PINT AE XML) against one of its open orders. The file is sealed to
/// the link's key at once; a member's request moves it into the purchases inbox.
async fn public_upload(
    State(st): State<AppState>,
    meta: ReqMeta,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Input(req): Input<UploadIn>,
) -> AppResult<Response> {
    let r = authorize(&st, &meta, &headers, id).await?;
    st.guard.hit(&format!("supplier-upload:{id}"), 30, 86_400).await?;
    let filename = crate::files::base_name(&req.filename);
    if filename.is_empty() {
        return Err(AppError::field("filename", "required"));
    }
    let bytes = req
        .file
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("file", "invalid"))?;
    if bytes.len() > FILE_MAX {
        return Err(AppError::field("file", "too_large"));
    }
    let kind = kind_of(&bytes)?;
    crate::files::scan::ensure_clean(&st, &bytes, "file").await?;
    let company: Uuid = r.get("company_id");
    let mut tx = crate::db::begin(&st.db).await?;
    let closed = || AppError::conflict("order_closed", "This order no longer takes invoices");
    if !listed(&mut tx, id, "bill_orders", req.po_id).await? {
        return Err(closed());
    }
    // The list is as of the last refresh: the order may be billed, cancelled or deleted since.
    let status: String =
        sqlx::query_scalar("SELECT status FROM purchase_orders WHERE id = $1 AND company_id = $2 FOR SHARE")
            .bind(req.po_id)
            .bind(company)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(closed)?;
    if !purchasing::allowed(&status, "bill") {
        return Err(closed());
    }
    let upload = Uuid::now_v7();
    let public: [u8; 32] =
        r.get::<Vec<u8>, _>("upload_public").try_into().map_err(|_| AppError::internal("bad portal key"))?;
    let plain = Zeroizing::new(
        serde_json::to_vec(&Upload { filename, file: base64::engine::general_purpose::STANDARD.encode(&bytes) })
            .expect("upload serialises"),
    );
    sqlx::query(
        "INSERT INTO supplier_uploads (id, portal_id, company_id, po_id, kind, sealed) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(upload)
    .bind(id)
    .bind(company)
    .bind(req.po_id)
    .bind(kind)
    .bind(crypto::seal(&public, &upload_aad(company, upload), &plain)?)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    crate::audit(
        &st.db,
        Some(company),
        None,
        "supplier_portal.invoice_uploaded",
        json!({ "portal_id": id, "upload_id": upload, "purchase_order_id": req.po_id, "kind": kind }),
        &meta.ip,
    )
    .await;
    Ok((StatusCode::ACCEPTED, private(json!({ "id": upload, "status": "received" }))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pdf_and_ubl_invoices_are_taken() {
        assert_eq!(kind_of(b"%PDF-1.7 ...").unwrap(), "pdf");
        assert!(
            kind_of(b"%PDF-1.7\n<< /OpenAction << /S /JavaScript /JS (app.alert(1)) >> >>").is_err(),
            "active content"
        );
        for bad in [&b"\x89PNG\r\n\x1a\n"[..], b"MZ\x90\x00", b"<html><body>hi</body></html>", b"   "] {
            assert!(kind_of(bad).is_err(), "{bad:?}");
        }
        let xml = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/supplier-invoice.xml"))
            .expect("fixture");
        assert_eq!(kind_of(xml.as_bytes()).unwrap(), "xml");
    }
}
