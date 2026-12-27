//! Receipt and payment vouchers (B087, docs/SALES.md "Vouchers"): printable proofs of money received (RV, a customer's
//! payment on invoices) or paid (PV, a bill's or a purchase's payment, a credit note's refund), with the amount in words
//! (`words.rs`), how it was paid and the documents it settles with what is left of them. Derived documents: they post
//! nothing. Each gets its number once, when first printed, in a gapless series per kind (`companies.*_voucher_seq`,
//! allocated in the transaction that stores it on the payment); a payment deleted later keeps its number unused.
//! One bank line or one cheque that paid several invoices is one receipt.
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Router, routing::get};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::AppState;
use crate::access::Area;
use crate::company::{CompanyCtx, CompanyProfile, Role};
use crate::error::{AppError, AppResult};
use crate::expenses::{self, StoredExpense};
use crate::invoices::{self, Payment, Stored};
use crate::pdf::{Voucher, VoucherLine};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/invoices/{id}/payments/{pid}/voucher", get(invoice_voucher))
        .route("/api/companies/{cid}/expenses/{id}/voucher", get(expense_voucher))
}

/// Numbering stores the number on the payment, a write: only a member who may record payments there does it. A viewer,
/// an auditor (a view of every area) or a read-only token reprints a numbered voucher only.
fn may_number(ctx: &CompanyCtx, area: Area) -> AppResult<()> {
    let read_token = ctx.auth.token.as_ref().is_some_and(|t| t.scope == crate::integrations::Scope::Read);
    if ctx.role < Role::Accountant || !ctx.reaches(area, true) || read_token {
        return Err(AppError::conflict(
            "voucher_not_numbered",
            "This voucher has no number yet: a member who records payments prints it first",
        ));
    }
    Ok(())
}

/// The next number of a series, inside the transaction that stores it: rolled back with it, so no number is lost.
async fn next_number(tx: &mut PgConnection, ctx: &CompanyCtx, receipt: bool) -> AppResult<String> {
    let (column, prefix) = if receipt { ("receipt_voucher_seq", "RV") } else { ("payment_voucher_seq", "PV") };
    let seq: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE companies SET {column} = {column} + 1 WHERE id = $1 RETURNING {column}"
    )))
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    Ok(format!("{prefix}-{seq:05}"))
}

/// How it was paid, in English and Arabic, from a payment's method (UNTDID 4461 codes or the purchase methods).
pub(crate) fn method(m: &str, online: bool) -> (String, String) {
    let (en, ar) = match m {
        _ if online => ("Online payment", "الدفع عبر الإنترنت"),
        "10" | "cash" => ("Cash", "النقد"),
        "20" | "cheque" => ("Cheque", "الشيك"),
        "30" | "31" | "42" | "58" | "bank_transfer" => ("Bank transfer", "التحويل المصرفي"),
        "48" | "54" | "55" | "card" | "credit_card" => ("Card", "بطاقة"),
        "loyalty" => ("Loyalty points", "نقاط الولاء"),
        "49" => ("Direct debit", "الخصم المباشر"),
        "68" => ("Online payment", "الدفع عبر الإنترنت"),
        other => (other, other),
    };
    (en.to_string(), ar.to_string())
}

/// A cheque's number, bank and date for the voucher, from the register; else the payment's own reference.
async fn details(
    st: &AppState,
    ctx: &CompanyCtx,
    cheque: Option<Uuid>,
    reference: Option<&str>,
) -> Vec<(String, String)> {
    let bi = crate::pdf::bi;
    if let Some(id) = cheque
        && let Ok(c) = crate::cheques::load(st, ctx, id).await
    {
        return vec![
            (bi("Cheque no.", "رقم الشيك:"), c.data.number.clone()),
            (bi("Bank", "البنك"), c.data.bank.clone()),
            (
                bi("Cheque date", "تاريخ الشيك"),
                c.cheque_date.to_string().split('-').rev().collect::<Vec<_>>().join("/"),
            ),
        ];
    }
    reference
        .filter(|r| !r.trim().is_empty())
        .map(|r| vec![(bi("Reference", "مرجع"), r.to_string())])
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Customers' payments and refunds
// ---------------------------------------------------------------------------

/// What makes payments on several documents one voucher: the same cheque, or the same bank line (its id ends the
/// reference the reconciliation recorded, `bank::payment_reference`).
fn group_key(p: &Payment) -> Option<String> {
    if let Some(c) = p.cheque {
        return Some(c.to_string());
    }
    let r = p.reference.as_deref()?;
    r.rsplit(" · ").next().filter(|t| t.parse::<Uuid>().is_ok()).map(|_| r.to_string())
}

/// The payment `pid` of document `s` and the others of its group: `(document, payment)` pairs, this one first.
fn group<'a>(all: &'a [Stored], s: &'a Stored, pid: Uuid) -> Option<Vec<(&'a Stored, &'a Payment)>> {
    let p = s.doc.payments.iter().find(|p| p.id == pid && p.applied_with.is_none() && p.amount > Decimal::ZERO)?;
    let mut out = vec![(s, p)];
    if let Some(key) = group_key(p) {
        for o in all.iter().filter(|o| o.id != s.id && o.kind == s.kind && o.issued()) {
            if o.doc.input.currency != s.doc.input.currency || !o.doc.same_customer(&s.doc) {
                continue;
            }
            // The same presentation of a cheque (its payments of one day: presented again after a bounce, it pays
            // anew), or the same bank line.
            let same =
                |q: &&Payment| q.amount > Decimal::ZERO && q.date == p.date && group_key(q).as_deref() == Some(&key);
            let mine = o.doc.payments.iter().rfind(same);
            out.extend(mine.map(|q| (o, q)));
        }
    }
    Some(out)
}

/// The balance after a payment, in recording order. An excess refund can affect a later
/// receipt after a cheque bounces. It cannot consume more than the excess reached by then.
fn balance_after(s: &Stored, p: &Payment) -> Decimal {
    if let Some(balance) = p.voucher_balance {
        return balance;
    }
    let total = s.doc.totals().tax_inclusive;
    let mut paid = Decimal::ZERO;
    let mut peak = Decimal::ZERO;
    let upto = s.doc.payments.iter().position(|q| q.id == p.id).map_or(s.doc.payments.len(), |i| i + 1);
    let prior = &s.doc.payments[..upto];
    for q in prior {
        paid += q.amount;
        peak = peak.max(paid);
    }
    // A voucher numbered before balances were frozen keeps the original printed calculation.
    if p.voucher.is_none() && peak > total {
        let returned: Decimal = s
            .doc
            .overpayment_refunds()
            .filter(|r| r.date.as_ref().is_none_or(|day| day <= &p.date))
            .filter(|r| prior.iter().any(|q| q.id == r.payment_id))
            .map(|r| r.amount)
            .sum();
        paid -= returned.min(peak - total);
    }
    (total - paid).max(Decimal::ZERO)
}

/// The voucher of payment `pid` on `s` (with the rest of its group), `None` before it has a number.
pub(crate) async fn invoice_print(
    st: &AppState,
    ctx: &CompanyCtx,
    all: &[Stored],
    s: &Stored,
    pid: Uuid,
    seller: &CompanyProfile,
) -> AppResult<Option<Voucher>> {
    let docs = group(all, s, pid).ok_or_else(AppError::not_found)?;
    let p = docs[0].1;
    let Some(number) = p.voucher.clone() else { return Ok(None) };
    let customer = match (&s.doc.customer, s.doc.input.customer_id) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(c)) => crate::customers::load(&st.db, ctx, c).await.ok(),
        _ => None,
    };
    let documents = docs
        .iter()
        .map(|(d, q)| VoucherLine {
            number: d.number.clone().unwrap_or_default(),
            date: d.doc.input.issue_date.clone(),
            total: d.doc.totals().tax_inclusive,
            paid: q.amount,
            balance: balance_after(d, q),
        })
        .collect();
    Ok(Some(Voucher {
        kind: (if s.kind == "credit_note" { "payment" } else { "receipt" }).into(),
        number,
        date: p.date.clone(),
        seller: seller.clone(),
        party: customer.as_ref().map(|c| c.data.legal_name().to_string()).unwrap_or_default(),
        party_trn: customer.and_then(|c| c.data.trn),
        currency: s.doc.input.currency.clone(),
        amount: docs.iter().map(|(_, q)| q.amount).sum(),
        method: method(&p.method, p.online),
        details: details(st, ctx, p.cheque, p.reference.as_deref()).await,
        documents,
    }))
}

/// `GET …/invoices/{id}/payments/{pid}/voucher`: the receipt voucher of a payment (a payment voucher for a credit
/// note's refund), numbered the first time.
#[derive(Deserialize, Default)]
#[serde(default)]
struct FormatQuery {
    format: Option<String>,
}

async fn invoice_voucher(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, pid)): Path<(Uuid, Uuid, Uuid)>,
    Query(q): Query<FormatQuery>,
) -> AppResult<Response> {
    let all = invoices::load_all(&st, &ctx).await?;
    let s = all.iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    let docs = group(&all, s, pid).ok_or_else(AppError::not_found)?;
    let seller = ctx.profile(&st.db).await?;
    let v = match invoice_print(&st, &ctx, &all, s, pid, &seller).await? {
        Some(v) => v,
        None => {
            may_number(&ctx, Area::Sales)?;
            invoices::need_purchases(&ctx, &s.kind, true)?;
            // Numbered once for the whole group, in one transaction with the payments that carry it.
            let mut tx = ctx.begin(&st.db).await?;
            let number = next_number(&mut tx, &ctx, s.kind != "credit_note").await?;
            let mut saved = Vec::new();
            for (d, q) in &docs {
                let mut doc = invoices::load_in(&mut tx, &ctx, d.id).await?;
                let at = doc.doc.payments.iter().position(|x| x.id == q.id).ok_or_else(AppError::not_found)?;
                let balance = balance_after(&doc, &doc.doc.payments[at]);
                let x = &mut doc.doc.payments[at];
                if x.voucher.is_some() {
                    return Err(AppError::conflict("invoice_changed", "The voucher was just numbered; reload"));
                }
                x.voucher = Some(number.clone());
                x.voucher_balance = Some(balance);
                invoices::save_in(&mut tx, &ctx, &mut [&mut doc]).await?;
                saved.push(doc);
            }
            ctx.audit_tx(&mut tx, "voucher.numbered", serde_json::json!({ "invoice_id": id, "payment_id": pid }))
                .await?;
            tx.commit().await?;
            invoices::touch_portals(&st, &ctx, &saved.iter_mut().collect::<Vec<_>>()).await;
            let all = invoices::load_all(&st, &ctx).await?;
            let s = all.iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
            invoice_print(&st, &ctx, &all, s, pid, &seller).await?.ok_or_else(AppError::not_found)?
        }
    };
    respond(v, q.format.as_deref()).await
}

/// Renders off the async workers (shaping takes a while).
pub(crate) async fn render(v: Voucher) -> AppResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || crate::pdf::voucher(&v))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)
}

/// The PDF, or (`?format=json`) what it prints, for API clients.
async fn respond(v: Voucher, format: Option<&str>) -> AppResult<Response> {
    if format == Some("json") {
        return Ok(axum::Json(v).into_response());
    }
    let name = v.filename();
    let bytes = render(v).await?;
    let disposition = crate::io::attachment(&name);
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/pdf".to_string()),
            (axum::http::header::CONTENT_DISPOSITION, disposition),
        ],
        bytes,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Purchases and bills
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExpenseQuery {
    /// A bill's payment (default: its latest payment that moved money).
    payment_id: Option<Uuid>,
    format: Option<String>,
}

/// The payment a purchase's voucher is for: a bill's payment that moved money (`None` for a purchase paid when bought).
fn bill_payment(e: &StoredExpense, pid: Option<Uuid>) -> AppResult<Option<&expenses::BillPayment>> {
    if !e.is_bill() {
        if pid.is_some() {
            return Err(AppError::not_found());
        }
        if matches!(e.data.payment_method.as_deref(), Some("employee" | "marketplace"))
            || crate::bank::to_supplier(&e.data) <= Decimal::ZERO
        {
            return Err(AppError::conflict("not_paid", "This purchase has no direct payment"));
        }
        return Ok(None);
    }
    // A ledger account can also clear an advance or move a balance to retention or borrowing.
    let money =
        |p: &&expenses::BillPayment| expenses::MONEY_METHODS.contains(&p.method.as_str()) && p.amount > Decimal::ZERO;
    let p = match pid {
        Some(id) => e.data.paid().iter().filter(money).find(|p| p.id == id),
        None => e.data.paid().iter().rfind(money),
    };
    p.map(Some).ok_or_else(|| AppError::conflict("not_paid", "Nothing was paid on this bill yet"))
}

fn voucher_locked() -> AppError {
    AppError::conflict(
        "voucher_locked",
        "A numbered voucher records this payment. Reverse the purchase or remove the payment before issuing a corrected voucher",
    )
}

/// A voucher is reprinted from the purchase. Preserve the evidence behind
/// its number, including the bill balance after a part payment (CD 74/2023
/// Arts. 2 and 4). Removing the numbered payment retires its number.
pub(crate) fn keep_purchase(before: &expenses::ExpenseData, after: &expenses::ExpenseData) -> AppResult<()> {
    let immediate = before.voucher.is_some();
    if !immediate && !before.paid().iter().any(|p| p.voucher.is_some()) {
        return Ok(());
    }
    let reference = |d: &expenses::ExpenseData| d.document_number.clone().unwrap_or_else(|| d.description.clone());
    if before.credit_note != after.credit_note
        || before.supplier_name != after.supplier_name
        || before.supplier_trn != after.supplier_trn
        || before.currency != after.currency
        || before.date != after.date
        || reference(before) != reference(after)
        || before.fx() != after.fx()
        || before.gross() != after.gross()
        || before.due_date.is_some() != after.due_date.is_some()
        || (immediate
            && (before.paid_date() != after.paid_date()
                || before.payment_method != after.payment_method
                || crate::bank::to_supplier(before) != crate::bank::to_supplier(after)))
    {
        return Err(voucher_locked());
    }
    let balances = |d: &expenses::ExpenseData| {
        let mut applied = Decimal::ZERO;
        let mut issued = std::collections::BTreeMap::new();
        for p in d.paid() {
            applied += p.amount;
            if let Some(number) = &p.voucher {
                issued.insert(
                    number.clone(),
                    (p.id, p.date.clone(), p.method.clone(), p.reference.clone(), p.cheque, p.amount, applied),
                );
            }
        }
        issued
    };
    let next = balances(after);
    if balances(before).iter().any(|(number, payment)| next.get(number).is_some_and(|edited| edited != payment)) {
        return Err(voucher_locked());
    }
    Ok(())
}

/// `GET …/expenses/{id}/voucher[?payment_id=]`: the payment voucher of a bill's payment or of a purchase paid when
/// bought (a receipt voucher for a supplier's refund on its credit note), numbered the first time.
async fn expense_voucher(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ExpenseQuery>,
) -> AppResult<Response> {
    let e = expenses::load_one(&st, &ctx, id).await?;
    if !e.booked() {
        return Err(AppError::conflict("not_posted", "This purchase is not in the books"));
    }
    let p = bill_payment(&e, q.payment_id)?.cloned();
    if p.is_none()
        && (e.data.paid_date().is_none_or(|d| d > invoices::today())
            || (e.data.payment_method.as_deref() == Some("employee") && e.data.paid_at.is_none()))
    {
        return Err(AppError::conflict("not_paid", "This purchase is not paid yet"));
    }
    let receipt = e.data.credit_note;
    let stored = match &p {
        Some(p) => p.voucher.clone(),
        None => e.data.voucher.clone(),
    };
    let number = match stored {
        Some(n) if !n.starts_with(if receipt { "RV-" } else { "PV-" }) => return Err(voucher_locked()),
        Some(n) => n,
        None => {
            may_number(&ctx, Area::Purchases)?;
            let mut tx = ctx.begin(&st.db).await?;
            let number = next_number(&mut tx, &ctx, receipt).await?;
            let (pid, n) = (p.as_ref().map(|p| p.id), number.clone());
            let version = e.updated_at;
            expenses::change_settlement(&st, &mut tx, &ctx, id, false, move |current, d| {
                if current.updated_at != version || !current.booked() {
                    return Err(AppError::conflict(
                        "expense_changed",
                        "The purchase changed before the voucher was numbered. Reload it",
                    ));
                }
                match pid {
                    Some(pid) => {
                        let list = d.payments.get_or_insert_with(Vec::new);
                        let x = list.iter_mut().find(|x| x.id == pid).ok_or_else(AppError::not_found)?;
                        if x.voucher.is_some() {
                            return Err(AppError::conflict("invoice_changed", "The voucher was just numbered; reload"));
                        }
                        x.voucher = Some(n);
                    }
                    None if d.voucher.is_some() => {
                        return Err(AppError::conflict("invoice_changed", "The voucher was just numbered; reload"));
                    }
                    None => d.voucher = Some(n),
                }
                Ok(())
            })
            .await?;
            ctx.audit_tx(&mut tx, "voucher.numbered", serde_json::json!({ "expense_id": id, "payment_id": pid }))
                .await?;
            tx.commit().await?;
            number
        }
    };
    let d = &e.data;
    let total = if e.is_bill() { e.payable_amount() } else { crate::bank::to_supplier(d) };
    let (amount, date, how, cheque, reference) = match &p {
        Some(p) => (p.amount, p.date.clone(), method(&p.method, false), p.cheque, p.reference.clone()),
        None => (
            total,
            d.paid_date().map(|x| x.to_string()).unwrap_or_else(|| d.date.clone()),
            method(d.payment_method.as_deref().unwrap_or("bank_transfer"), false),
            None,
            None,
        ),
    };
    let balance = match &p {
        Some(p) => {
            let upto = d.paid().iter().position(|x| x.id == p.id).map_or(d.paid().len(), |i| i + 1);
            (total - d.paid()[..upto].iter().map(|x| x.amount).sum::<Decimal>()).max(Decimal::ZERO)
        }
        None => Decimal::ZERO,
    };
    let v = Voucher {
        kind: (if receipt { "receipt" } else { "payment" }).into(),
        number,
        date,
        seller: ctx.profile(&st.db).await?,
        party: d.supplier_name.clone(),
        party_trn: d.supplier_trn.clone(),
        currency: d.currency.clone(),
        amount,
        method: how,
        details: details(&st, &ctx, cheque, reference.as_deref()).await,
        documents: vec![VoucherLine {
            number: d.document_number.clone().unwrap_or_else(|| d.description.clone()),
            date: d.date.clone(),
            total,
            paid: amount,
            balance,
        }],
    };
    respond(v, q.format.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_have_their_own_tender_on_printed_documents() {
        assert_eq!(method("loyalty", false), ("Loyalty points".into(), "نقاط الولاء".into()));
        assert_eq!(method("card", false).0, "Card");
        assert_eq!(method("cash", false).0, "Cash");
    }

    fn invoice(id: u128, payments: Vec<Payment>) -> Stored {
        let mut doc = crate::invoices::InvoiceDoc { payments, ..Default::default() };
        doc.input.customer_id = Some(Uuid::from_u128(8));
        let now = time::OffsetDateTime::now_utc();
        Stored {
            id: Uuid::from_u128(id),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some(format!("INV-{id}")),
            doc,
            imported: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// A cheque that paid two invoices is one receipt per presentation: its first one (before a bounce) groups the
    /// other invoice's first payment, not the one of the cheque presented again; a return is no receipt.
    #[test]
    fn one_receipt_per_presentation_of_a_cheque() {
        let cheque = Some(Uuid::from_u128(9));
        let pay = |id: u128, date: &str, amount: &str| Payment {
            id: Uuid::from_u128(id),
            date: date.into(),
            amount: amount.parse().unwrap(),
            method: "20".into(),
            cheque,
            ..Default::default()
        };
        let mut all = vec![
            invoice(1, vec![pay(11, "2026-07-01", "600"), pay(12, "2026-07-10", "-600"), pay(13, "2026-07-20", "600")]),
            invoice(
                2,
                vec![pay(21, "2026-07-01", "2100"), pay(22, "2026-07-10", "-2100"), pay(23, "2026-07-20", "2100")],
            ),
        ];
        let ids = |pid: u128| {
            group(&all, &all[0], Uuid::from_u128(pid))
                .map(|g| g.iter().map(|(_, p)| p.id.as_u128()).collect::<Vec<_>>())
        };
        assert_eq!(ids(11), Some(vec![11, 21]));
        assert_eq!(ids(13), Some(vec![13, 23]));
        assert_eq!(ids(12), None);
        for invoice in &mut all {
            invoice.doc.input.customer_id = None;
        }
        let unverified = group(&all, &all[0], Uuid::from_u128(11)).unwrap();
        assert_eq!(unverified.len(), 1, "two missing buyer identities do not identify the same buyer");
    }
}
