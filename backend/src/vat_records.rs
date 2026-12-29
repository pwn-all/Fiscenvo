//! Records the VAT law asks a supplier to keep beside its tax invoices, and their registers (docs/TAX-FILING.md):
//! bad debts written off with the notice to the customer (Decree-Law Art. 64), evidence of exports (Executive
//! Regulation Art. 30), the profit margin scheme's stock book and purchase invoices (Art. 29(6)) and tax-free tags of
//! the Tax Refunds for Tourists Scheme.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::delete, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Stored, WriteOff};
use crate::validate::{self as v, Errors, Input};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/invoices/{id}/write-offs", post(write_off))
        .route("/api/companies/{cid}/invoices/{id}/write-offs/{wid}", delete(cancel_write_off))
        .route("/api/companies/{cid}/invoices/{id}/bad-debt-notice", post(notice))
        .route("/api/companies/{cid}/invoices/{id}/export-evidence", put(export_evidence))
        .route("/api/companies/{cid}/expenses/{id}/margin-purchase-invoice", get(margin_purchase_invoice))
        .route("/api/companies/{cid}/reports/vat-registers/{kind}", get(register))
}

// ---------------------------------------------------------------------------
// Bad debts (Decree-Law Art. 64(1); FTA public clarification VATP024)
// ---------------------------------------------------------------------------

/// An invoice whose unpaid part can be written off: an issued sale of ours that asks for payment. A disclosed agent's
/// invoice is the principal's debt, an advance invoice is credited instead, a deemed supply is owed by nobody.
pub(crate) fn writable(s: &Stored) -> AppResult<()> {
    let i = &s.doc.input;
    if !s.issued() || s.kind != "invoice" || i.agent() || i.deposit || s.doc.deemed {
        return Err(AppError::conflict(
            "not_writable",
            "Only an issued invoice of our own sale, not an advance or a deemed supply, can be written off",
        ));
    }
    Ok(())
}

/// The day after which a supply's unpaid consideration may be written off for VAT: six months after its date of
/// supply (Art. 64(1)(c), "more than 6 months"; supplied on 15 January, the relief starts on 16 July).
pub fn relief_from(s: &Stored) -> Option<Date> {
    crate::sales::add_months(invoices::supplied_on(s)?, 6)
}

/// The amount `asked` (default: all that is still owed, `open`): more than nothing and at most what is due
/// (`out_of_range`), and not what the invoice's own credit notes hold (`credited`: apply them first).
fn amount_check(e: &mut Errors, asked: Option<Decimal>, due: Decimal, open: Decimal) -> Decimal {
    let amount = asked.unwrap_or(open);
    if due <= Decimal::ZERO || asked.is_some_and(|a| a <= Decimal::ZERO || a > due) {
        e.add("amount", "out_of_range");
    } else if amount <= Decimal::ZERO || amount > open {
        e.add("amount", "credited");
    } else {
        e.decimal("amount", amount, Decimal::ZERO, open, 2);
    }
    amount
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WriteOffIn {
    date: String,
    /// Defaults to everything still owed.
    amount: Option<Decimal>,
    reason: Option<String>,
    notified_on: String,
    notice_file_id: Option<Uuid>,
    /// An invoice brought over: the previous app's return reported its VAT, and it was paid.
    previous_return_settled: bool,
}

/// Writes off what the customer still owes, or part of it, as a bad debt and claims the VAT on it back
/// (docs/TAX-FILING.md "Bad debt relief"). Refused unless every condition of Art. 64(1) holds on its date: the VAT
/// was charged and reported in a filed return (VATP024: "accounted for VAT to the FTA via its tax returns"), more
/// than six months have passed since the date of supply, and the customer was told the amount on or before it. After the
/// last day of the VAT registration there is no return to claim it in: the whole amount is written off (`no_relief`).
async fn write_off(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<WriteOffIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    // A credit may be issued even when nothing is left to apply. Read the sale and the
    // credits after taking the same row lock the issuer holds until commit.
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = invoices::load_in(&mut tx, &ctx, id).await?;
    writable(&s)?;
    let c = invoices::credits::consideration(&mut *tx, &ctx, &s).await?;
    let (due, open) = (s.doc.totals().due, c.open);
    let mut e = Errors::default();
    let amount = amount_check(&mut e, req.amount, due, open);
    let date = v::parse_date(&req.date);
    let notified = v::parse_date(&req.notified_on);
    match date {
        None => e.add("date", "invalid_date"),
        Some(d) if relief_from(&s).is_none_or(|from| d <= from) => e.add("date", "too_early"),
        // The opening balance of a document brought over holds everything up to the cut-over (as for its payments).
        Some(d) if s.imported.is_some_and(|c| d <= c) => e.add("date", "before_cutover"),
        Some(_) => {}
    }
    match (notified, date) {
        (None, _) => e.add("notified_on", if req.notified_on.is_empty() { "required" } else { "invalid_date" }),
        (Some(n), Some(d)) if n > d || crate::filings::tax_date(&s).is_some_and(|t| n < t) => {
            e.add("notified_on", "out_of_range")
        }
        _ => {}
    }
    e.opt_text("reason", &req.reason, 500);
    e.finish()?;
    let amount = round2(amount);
    let date = date.expect("validated");
    if let Some(f) = req.notice_file_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM files WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL)",
        )
        .bind(f)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
        if !exists {
            return Err(AppError::field("notice_file_id", "invalid"));
        }
    }
    let no_relief = !crate::filings::purchase_registration(&st, &ctx).await?(date);
    if !no_relief {
        ensure_reported(&st, &ctx, &s, date, req.previous_return_settled).await?;
    }
    crate::filings::ensure_unlocked(&st.db, ctx.id, date).await?;
    let custom = crate::ledger::settings(&st, &ctx).await?.accounts;
    let account = crate::ledger::role_code_for(&custom, crate::ledger::acct::BAD_DEBTS)?;
    let wid = Uuid::now_v7();
    s.doc.write_offs.push(WriteOff {
        id: wid,
        date: date.to_string(),
        amount,
        reason: req.reason,
        notified_on: req.notified_on,
        notice_file_id: req.notice_file_id,
        after_credits: Some((c.gross, c.vat_aed)),
        account,
        no_relief,
        previous_return_settled: req.previous_return_settled && s.imported.is_some(),
    });
    // More than was owed on its date (retention released only later, B151): not written off then.
    if !s.doc.bad_debts().consistent {
        return Err(AppError::field("amount", "out_of_range"));
    }
    let stale = crate::payments::retire_stale_link(&mut s);
    invoices::save_in(&mut tx, &ctx, &mut [&mut s]).await?;
    ctx.audit_tx(&mut tx, "invoice.written_off", json!({ "invoice_id": id, "write_off_id": wid })).await?;
    let out = invoices::issued_json(&st, &ctx, &s, None).await?;
    tx.commit().await?;
    invoices::touch_portals(&st, &ctx, &[&mut s]).await;
    crate::payments::switch_off(&st, &ctx, stale).await;
    Ok(Json(out))
}

/// `409 vat_not_reported` unless the return of the supply's period is filed: the relief adjusts output tax "paid for
/// any previous Tax Period" (Art. 64(1)). A document brought over at a cut-over was reported in the previous app's
/// return, which nothing here knows: `422 previous_return_settled: required` until the user confirms it (`confirmed`),
/// once per invoice. The return of the period the company moved in is filed here, with that app's figures
/// (`filings::PreviousApp`): it counts like any other.
async fn ensure_reported(st: &AppState, ctx: &CompanyCtx, s: &Stored, date: Date, confirmed: bool) -> AppResult<()> {
    if s.imported.is_some() && s.doc.totals().tax_total.is_zero() {
        return Ok(()); // nothing to relieve
    }
    let not_reported =
        || AppError::conflict("vat_not_reported", "The VAT return of this invoice's period is not filed yet");
    let supplied = crate::filings::tax_date(s).ok_or_else(not_reported)?;
    let group = crate::vat_group::load(st, ctx).await?;
    let member = group.as_ref().and_then(|g| Some((g, g.member(ctx.id).filter(|m| m.covers(supplied))?)));
    if let Some(cutover) = s.imported
        && !crate::filings::reported_here(st, ctx, member, supplied, cutover).await?
    {
        if confirmed || s.doc.write_offs.iter().any(|w| w.previous_return_settled) {
            return Ok(());
        }
        return Err(AppError::field("previous_return_settled", "required"));
    }
    // By the dates of the return filed: the tax calendar may have changed since (monthly to quarterly).
    let mut filer = ctx.id;
    if let Some((group, _)) = member
        && group.representative != ctx.id
    {
        let locked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM vat_group_periods WHERE company_id = $1 \
             AND $2 BETWEEN period_start AND period_end)",
        )
        .bind(ctx.id)
        .bind(supplied)
        .fetch_one(&st.db)
        .await?;
        if !locked {
            return Err(not_reported());
        }
        filer = group.representative;
    }
    let start: Date = sqlx::query_scalar(
        "SELECT period_start FROM filings WHERE company_id = $1 AND kind = 'vat' \
         AND $2 BETWEEN period_start AND period_end AND status = 'filed'",
    )
    .bind(filer)
    .bind(supplied)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(not_reported)?;
    // Art. 64(1)(a): settlement (including offsets or nothing payable) by the claim date.
    let cutoff = date.min(crate::filings::today());
    let settled = if filer == ctx.id {
        let mut entries = crate::tax_account::load(&st.db, ctx).await?;
        let assessed = |e: &crate::tax_account::Entry| {
            e.entry == "assessed" && e.kind == "vat" && e.period_start == Some(start) && e.disclosure_id.is_none()
        };
        entries.iter().any(assessed).then(|| {
            entries.retain(|e| e.on_date <= cutoff);
            let account = crate::tax_account::compute(&entries, cutoff);
            account.obligation("vat", start).is_some_and(|o| o.outstanding.is_zero())
        })
    } else {
        // The representative's amounts are sealed with its own key: its account says when the return was settled.
        crate::tax_account::settled_by(&st.db, filer, "vat", start, cutoff).await?
    };
    // A return filed before the FTA account was kept has no assessment to settle: being filed is all it shows.
    if settled.unwrap_or(true) {
        Ok(())
    } else {
        Err(AppError::conflict(
            "vat_unpaid",
            "Record settlement of the VAT return in the FTA account before claiming relief",
        ))
    }
}

/// Takes a write-off back (entered by mistake): its own date and the dates of the payments that recovered it must be
/// in open periods, as their entries and VAT go with it.
async fn cancel_write_off(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, wid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut s = invoices::load(&st, &ctx, id).await?;
    let w = s.doc.write_offs.iter().find(|w| w.id == wid).ok_or_else(AppError::not_found)?;
    let from = v::parse_date(&w.date).unwrap_or(Date::MIN);
    let dates = s.doc.payments.iter().filter_map(|p| v::parse_date(&p.date)).filter(|d| *d >= from).chain([from]);
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates.collect::<Vec<_>>()).await?;
    s.doc.write_offs.retain(|w| w.id != wid);
    let stale = crate::payments::retire_stale_link(&mut s);
    let details = json!({ "invoice_id": id, "write_off_id": wid });
    invoices::save_with(&st, &ctx, &mut [&mut s], "invoice.write_off_cancelled", details).await?;
    crate::payments::switch_off(&st, &ctx, stale).await;
    Ok(Json(invoices::issued_json(&st, &ctx, &s, None).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NoticeIn {
    /// Defaults to everything still owed.
    amount: Option<Decimal>,
    /// Email it to the customer (`to`, else the customer's address) through the company's mail server.
    email: bool,
    to: Vec<String>,
}

/// The notice to the customer of the amount written off (Art. 64(1)(d)), in English and Arabic with what VATP024
/// asks for (the tax invoice's number and date, the consideration written off). Kept in Files, linked to the invoice
/// and the customer, and emailed when asked; returns the file and the day it was given.
async fn notice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<NoticeIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let s = invoices::load(&st, &ctx, id).await?;
    writable(&s)?;
    let c = invoices::credits::consideration(&st.db, &ctx, &s).await?;
    let open = c.open;
    let due = s.doc.totals().due;
    let mut e = Errors::default();
    let amount = amount_check(&mut e, req.amount, due, open);
    if req.to.len() > 10 {
        e.add("to", "too_long");
    }
    for (i, to) in req.to.iter().enumerate() {
        if !v::is_email(to) {
            e.add(format!("to.{i}"), "invalid_email");
        }
    }
    e.finish()?;
    let amount = round2(amount);
    let today = invoices::today();
    // Preview the same cumulative AED relief as a write-off, including prior credits and recoveries.
    let mut preview = s.doc.clone();
    let wid = Uuid::now_v7();
    preview.write_offs.push(WriteOff {
        id: wid,
        date: today.to_string(),
        amount,
        after_credits: Some((c.gross, c.vat_aed)),
        no_relief: !crate::filings::purchase_registration(&st, &ctx).await?(today),
        ..Default::default()
    });
    let vat_aed = preview
        .bad_debts()
        .events
        .into_iter()
        .find(|e| e.id == wid)
        .ok_or_else(|| AppError::internal("missing write-off preview"))?
        .vat;
    let pdf = notice_pdf(&s, amount, vat_aed, today).map_err(AppError::internal)?;
    let number = s.number.clone().unwrap_or_default();
    let name = format!("Bad debt notice {number}.pdf");
    let customer = s.doc.customer.as_ref();
    if req.email {
        let to: Vec<String> = if req.to.is_empty() {
            customer.and_then(|c| c.data.email.clone()).into_iter().collect()
        } else {
            req.to.clone()
        };
        if to.is_empty() {
            return Err(AppError::field("to", "required"));
        }
        st.guard.hit(&format!("customer-email:{}", ctx.id), 200, 3600).await?;
        let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(crate::sales::email_off)?;
        let seller = s.doc.seller.as_ref().map(|p| p.display_name().to_string()).unwrap_or_default();
        let message = crate::mail::Outgoing {
            to,
            cc: Vec::new(),
            reply_to: s.doc.seller.as_ref().and_then(|p| p.email.clone()).or_else(|| Some(ctx.auth.email.clone())),
            from_name: Some(seller.clone()),
            subject: format!("Bad debt written off: invoice {number} / الديون المعدومة المشطوبة: الفاتورة {number}"),
            body: format!(
                "Please find attached our notice of the amount of invoice {number} written off as a bad debt.\n\n\
                 يرجى الاطلاع على الإشعار المرفق بشأن مبلغ الفاتورة {number} الذي تم شطبه كديون معدومة.\n\n{seller}"
            ),
            attachments: vec![(name.clone(), "application/pdf".into(), pdf.clone())],
        };
        mailer.send_full(&message).await.map_err(|e| {
            tracing::warn!("bad debt notice for invoice {id} not sent: {e}");
            crate::mail::not_sent(&e)
        })?;
    }
    let mut links = vec![crate::files::RecordLink { kind: "invoice".into(), id, label: number.clone() }];
    if let Some(c) = customer {
        links.push(crate::files::RecordLink { kind: "customer".into(), id: c.id, label: c.data.name.clone() });
    }
    let file = crate::files::store_generated(&st, &ctx, &name, &pdf, "application/pdf", links).await?;
    ctx.audit(&st.db, "invoice.bad_debt_notice", json!({ "invoice_id": id, "file_id": file, "emailed": req.email }))
        .await;
    Ok(Json(
        json!({ "file_id": file, "notified_on": today.to_string(), "amount": amount, "vat_aed": vat_aed, "emailed": req.email }),
    ))
}

/// The notice as a bilingual letter.
fn notice_pdf(s: &Stored, amount: Decimal, vat_aed: Decimal, today: Date) -> Result<Vec<u8>, String> {
    use crate::pdf::bi;
    let d = &s.doc;
    let (seller, buyer) = (d.seller.as_deref(), d.customer.as_ref().map(|c| &c.data));
    let trn = |t: Option<&str>| t.map(|t| format!(" · TRN {t}")).unwrap_or_default();
    let t = d.totals();
    let cur = &d.input.currency;
    let intro = vec![
        format!(
            "{}{} · {today}",
            seller.map(|p| p.legal_name.as_str()).unwrap_or_default(),
            trn(seller.and_then(|p| p.trn.as_deref()))
        ),
        format!(
            "{}: {}{}",
            bi("To", "إلى"),
            buyer.map(|b| b.legal_name()).unwrap_or_default(),
            trn(buyer.and_then(|b| b.trn.as_deref()))
        ),
        NOTICE_TEXT.0.to_string(),
        NOTICE_TEXT.1.to_string(),
    ];
    let rows = vec![
        (bi("Tax invoice number", "رقم فاتورة ضريبية"), s.number.clone().unwrap_or_default()),
        (bi("Date of the tax invoice", "تاريخ الفاتورة الضريبية"), d.input.issue_date.clone()),
        (bi("Invoice total", "إجمالي الفاتورة"), format!("{cur} {}", t.tax_inclusive)),
        (bi("Amount written off", "المبلغ المشطوب"), format!("{cur} {amount}")),
        (
            bi("VAT included in the amount written off", "ضريبة القيمة المضافة مشمولة في المبلغ المشطوب"),
            format!("AED {vat_aed:.2}"),
        ),
    ];
    let outro = vec![String::new(), format!("{}: ____________________", bi("Authorised signatory", "المفوض بالتوقيع"))];
    crate::pdf::letter(&bi("Notice of a bad debt written off", "إشعار بشطب دين معدوم"), &intro, &rows, &outro)
}

/// What the notice says, in English and Arabic.
const NOTICE_TEXT: (&str, &str) = (
    "We have written off in our accounts, as a bad debt, the consideration below for our supply under this tax invoice, and reduce our output tax by the VAT it includes (Article 64(1) of Federal Decree-Law No. 8 of 2017 on Value Added Tax). If you deducted that VAT as input tax, Article 64(2) requires you to reduce your recoverable input tax by the same amount. Paying the amount later makes the tax due again.",
    "لقد قمنا بشطب المبلغ المذكور أدناه في حساباتنا، باعتباره دينًا معدومًا، مقابل ما قدمناه بموجب هذه الفاتورة الضريبية، وقمنا بخفض ضريبة المخرجات لدينا بمقدار ضريبة القيمة المضافة التي تتضمنها (المادة 64(1) من المرسوم القانوني الاتحادي رقم 8 لعام 2017 بشأن ضريبة القيمة المضافة). إذا قمت بخصم ضريبة القيمة المضافة تلك كضريبة مدخلة، فإن المادة 64(2) تقتضي منك خصم المبلغ نفسه من ضريبة المدخلات القابلة للاسترداد. ويؤدي دفع المبلغ لاحقًا إلى استحقاق الضريبة مرة أخرى.",
);

// ---------------------------------------------------------------------------
// Exports (Executive Regulation Art. 30, as amended by Cabinet Decision 100/2024)
// ---------------------------------------------------------------------------

/// Records an export's evidence after issue (docs/TAX-FILING.md "Exports"). Nothing the invoice reports changes with
/// it, so a filed period does not hold it back; but an export's excise is deducted once its evidence is complete
/// (`excise::export_date`), so that deduction's excise period and books must be open when it comes or goes.
async fn export_evidence(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut req): Input<invoices::ExportEvidence>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut s = invoices::load(&st, &ctx, id).await?;
    if !invoices::goods_export(&s) {
        return Err(AppError::conflict(
            "not_export",
            "Only an issued invoice exporting zero-rated goods has export evidence",
        ));
    }
    let trimmed = |x: &mut Option<String>| *x = x.take().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    for x in [
        &mut req.exported_on,
        &mut req.customs_declaration,
        &mut req.transport_document,
        &mut req.official_evidence,
        &mut req.extension_until,
        &mut req.note,
    ] {
        trimmed(x);
    }
    req.files.sort();
    req.files.dedup();
    let mut e = Errors::default();
    if !["direct", "indirect"].contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    for (field, value) in [("exported_on", &req.exported_on), ("extension_until", &req.extension_until)] {
        e.opt(field, value, |d| v::parse_date(d).is_some(), "invalid_date");
    }
    // Goods a copy bills again left with the first invoice, whose release the evidence is about as well.
    let mut first = match s.doc.dispatched_by {
        Some(sent) => Some(invoices::load(&st, &ctx, sent).await?),
        None => None,
    };
    let sent = first.as_ref().unwrap_or(&s);
    let supplied = invoices::supplied_on(&s).min(invoices::supplied_on(sent));
    if req.exported_on.as_deref().and_then(v::parse_date).zip(supplied).is_some_and(|(x, s)| x < s) {
        e.add("exported_on", "out_of_range");
    }
    for (field, value) in [
        ("customs_declaration", &req.customs_declaration),
        ("transport_document", &req.transport_document),
        ("official_evidence", &req.official_evidence),
    ] {
        e.opt_text(field, value, 100);
    }
    e.opt_text("note", &req.note, 1000);
    if req.files.len() > 20 {
        e.add("files", "too_long");
    }
    e.finish()?;
    let known: i64 =
        sqlx::query_scalar("SELECT count(*) FROM files WHERE id = ANY($1) AND company_id = $2 AND deleted_at IS NULL")
            .bind(&req.files)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if known != req.files.len() as i64 {
        return Err(AppError::field("files", "invalid"));
    }
    // The excise deduction follows the evidence while the release day's excise period and books are
    // open; after, a deduction already counted stays, and one completed late is claimed in a later return's box 7.
    let deducted = sent.doc.export_evidence.as_ref().is_some_and(|b| b.excise_deducted);
    req.excise_deducted = req.complete();
    // Changing the proof from physical export to suspension can remove an Art. 16 deduction
    // even if both sets of documents suffice for the VAT zero rate.
    let was_suspended = sent.doc.export_evidence.as_ref().is_some_and(|e| e.suspension);
    if req.excise_deducted != deducted || (deducted && req.suspension != was_suspended) {
        let items: Vec<Uuid> = sent.doc.input.lines.iter().filter_map(|l| l.item_id).collect();
        let released = v::parse_date(invoices::stock_day(sent)).unwrap_or_else(invoices::today);
        let mut open = crate::excise::ensure_open(&st, &ctx, released, &items).await;
        if open.is_ok() && !items.is_empty() {
            open = crate::filings::ensure_unlocked(&st.db, ctx.id, released).await;
        }
        match open {
            Ok(()) => {}
            Err(e) if deducted => return Err(e),
            Err(_) => req.excise_deducted = false,
        }
    }
    if let Some(first) = &mut first {
        first.doc.export_evidence = Some(req.clone());
    }
    s.doc.export_evidence = Some(req);
    let details = json!({ "invoice_id": id });
    let mut docs: Vec<&mut Stored> = std::iter::once(&mut s).chain(&mut first).collect();
    invoices::save_with(&st, &ctx, &mut docs, "invoice.export_evidence_updated", details).await?;
    Ok(Json(s.to_json(None)))
}

/// Day 60 and day 80 of the 90 an export has to leave (docs/TAX-FILING.md "Exports"): the exports still without
/// complete evidence on `today`, `(count, earliest deadline, past day 80)`, for the notices.
pub(crate) fn exports_due(all: &[Stored], today: Date) -> Option<(usize, Date, bool)> {
    let charged = charged_exports(all.iter(), today);
    let due: Vec<(Date, bool)> = all
        .iter()
        .filter(|s| invoices::goods_export(s) && !charged.contains(&s.id) && !invoices::export_evidenced(s))
        .filter_map(|s| {
            let day = (today - invoices::supplied_on(s)?).whole_days();
            (day >= 60).then(|| (invoices::export_deadline(s), day >= 80))
        })
        .filter_map(|(deadline, late)| Some((deadline?, late)))
        .collect();
    let first = due.iter().map(|d| d.0).min()?;
    Some((due.len(), first, due.iter().any(|d| d.1)))
}

/// Only VAT on the exported goods satisfies Art. 30(9). A delivery charge or a partial
/// reclassification leaves the evidence warning open. Several debit notes may cover one supply. The note that charges the
/// sale again (`InvoiceDoc::replaces`) bills its own charges (packing) with the goods.
pub(crate) fn charged_exports<'a>(
    all: impl Iterator<Item = &'a Stored> + Clone,
    on: Date,
) -> std::collections::HashSet<Uuid> {
    let mut notes: BTreeMap<Uuid, Vec<&Stored>> = BTreeMap::new();
    for n in all.clone().filter(|n| n.issued() && n.doc.input.debit_note.is_some()) {
        if let Some(id) = n.doc.input.debit_note.as_ref().and_then(|d| d.original_invoice_id)
            && crate::filings::tax_date(n).is_some_and(|d| d <= on)
        {
            notes.entry(id).or_default().push(n);
        }
    }
    all.filter(|s| invoices::goods_export(s))
        .filter_map(|sale| {
            let debits = notes.get(&sale.id)?;
            let mut remaining = BTreeMap::new();
            let t = sale.doc.totals();
            let lines = sale.doc.input.lines.iter().zip(&t.lines).filter(|(l, _)| l.tax_category == "Z");
            let billed: Decimal = t.breakdown.iter().filter(|b| b.category == "Z").map(|b| b.taxable).sum();
            let own = (billed - lines.map(|(_, x)| x.net).sum::<Decimal>()).max(Decimal::ZERO);
            let mut count = |s: &Stored, category: &str, sign: Decimal| {
                let t = s.doc.totals();
                let input = &s.doc.input;
                let pairs = input.lines.iter().zip(&t.lines).filter(|(l, _)| l.tax_category == category);
                let net: Decimal = pairs.clone().map(|(_, lt)| lt.net).sum();
                let Some(b) = t.breakdown.iter().find(|b| b.category == category && net > Decimal::ZERO) else {
                    return;
                };
                // Give goods their share of document discounts. Extra charges on a debit
                // note cannot make up a shortfall in the taxable value of the goods.
                let copied = if s.doc.replaces == Some(sale.id) { own } else { Decimal::ZERO };
                let base = if sign < Decimal::ZERO { b.taxable.min(net + copied) } else { b.taxable };
                for (line, lt) in pairs.filter(|(l, _)| l.item_type != "S") {
                    let manual = line.item_id.is_none().then(|| (line.hs_code.clone(), v::fold(&line.description)));
                    let key = (line.item_id, manual, line.unit_code.clone());
                    let (qty, value) = remaining.entry(key).or_insert((Decimal::ZERO, Decimal::ZERO));
                    *qty += sign * line.quantity;
                    *value += sign * round2(lt.net * base / net * s.doc.fx());
                }
            };
            count(sale, "Z", Decimal::ONE);
            for debit in debits {
                count(debit, "S", -Decimal::ONE);
            }
            // A fils or two of a discount shared with a delivery service is rounding.
            let fils = Decimal::new(2, 2);
            (!remaining.is_empty() && remaining.values().all(|(q, v)| *q <= Decimal::ZERO && *v <= fils))
                .then_some(sale.id)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Profit margin scheme (Executive Regulation Art. 29(5)-(6))
// ---------------------------------------------------------------------------

/// Round cumulative shares so the cost of a lot is used exactly once, including its last fil.
fn shares(total: Decimal, weights: &[Decimal]) -> Vec<Decimal> {
    let sum: Decimal = weights.iter().sum();
    let mut cumulative = Decimal::ZERO;
    let mut used = Decimal::ZERO;
    weights
        .iter()
        .enumerate()
        .map(|(i, w)| {
            cumulative += *w;
            let fraction =
                if sum.is_zero() { Decimal::from(i + 1) / Decimal::from(weights.len()) } else { cumulative / sum };
            let target = round2(total * fraction);
            let x = target - used;
            used = target;
            x
        })
        .collect()
}

/// Each purchase is one lot. A lot named on several sale lines is split by their unit counts.
fn margin_costs(s: &Stored, costs: &BTreeMap<Uuid, Decimal>) -> Vec<BTreeMap<Uuid, Decimal>> {
    let mut rows = vec![BTreeMap::new(); s.doc.input.lines.len()];
    let mut linked: BTreeMap<Uuid, Vec<usize>> = BTreeMap::new();
    for (i, l) in s.doc.input.lines.iter().enumerate() {
        for id in &l.margin_sources {
            linked.entry(*id).or_default().push(i);
        }
    }
    for (id, lines) in linked {
        let Some(cost) = costs.get(&id) else { continue };
        let quantities: Vec<_> = lines.iter().map(|&i| s.doc.input.lines[i].quantity).collect();
        for (i, share) in lines.into_iter().zip(shares(*cost, &quantities)) {
            rows[i].insert(id, share);
        }
    }
    rows
}

/// Lock in purchase order before pricing or checking prior sales. The expense has no unit count
/// of its own, so the complete lot must be sold together. A price adjustment is not a return.
pub(crate) async fn margin_prices(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, s: &mut Stored) -> AppResult<()> {
    let mut ids = BTreeMap::new();
    for (i, l) in s.doc.input.lines.iter().enumerate() {
        for id in &l.margin_sources {
            ids.entry(*id).or_insert(i);
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    ctx.need(crate::access::Area::Purchases, false)?;
    let sale_day = crate::filings::tax_date(s).ok_or_else(|| AppError::field("issue_date", "invalid_date"))?;
    let mut costs = BTreeMap::new();
    let mut goods = Vec::new();
    let mut e = Errors::default();
    let fx = s.doc.fx();
    for (id, i) in &ids {
        let field = format!("lines.{i}.margin_sources");
        let x = match crate::expenses::load_locked(tx, ctx, *id, false).await {
            Err(AppError::Api { code: "not_found", .. }) => {
                e.add(field, "invalid");
                continue;
            }
            result => result?,
        };
        let d = &x.data;
        let cost = if d.reversal.is_some() || d.credit_note || x.approval.is_some() {
            e.add(field, "invalid");
            continue;
        } else if d.parts().iter().all(|p| p.treatment == "margin_goods") {
            goods.push(*id);
            d.totals().net_aed
        } else if d.claims_input_tax() && d.cash_value_aed(Some(sale_day)) <= crate::expenses::CASH_LIMIT {
            e.add(field, "input_tax_recovered");
            continue;
        } else {
            d.totals().total_aed
        };
        costs.insert(*id, round2(cost / fx));
    }
    e.finish()?;
    let all = invoices::load_kinds(&mut *tx, ctx, false).await?;
    let mut e = Errors::default();
    let rows = margin_costs(s, &costs);
    let changes = invoices::credits::margin_changes(&all, sale_day);
    for o in all.iter().filter(|o| o.issued() && o.kind == "invoice" && o.id != s.id && o.doc.input.margin()) {
        let Some(i) = o.doc.input.lines.iter().flat_map(|l| &l.margin_sources).find_map(|id| ids.get(id)) else {
            continue;
        };
        let still_sold = o.doc.input.lines.iter().enumerate().any(|(index, l)| {
            l.margin_sources.iter().any(|id| ids.contains_key(id))
                && changes.get(&(o.id, index)).is_none_or(|c| c.qty < l.quantity)
        });
        if still_sold {
            e.add(format!("lines.{i}.margin_sources"), "already_sold");
        }
    }
    for (i, (l, row)) in s.doc.input.lines.iter_mut().zip(rows).enumerate() {
        if l.margin_sources.is_empty() {
            continue;
        }
        if !row.keys().any(|id| goods.contains(id)) {
            e.add(format!("lines.{i}.margin_sources"), "no_purchase");
        } else if !l.quantity.is_zero() {
            let cost: Decimal = row.values().sum();
            l.margin_cost = Some(cost);
            l.purchase_price = Some((cost / l.quantity).round_dp(4));
        }
    }
    e.finish()
}

/// Called after an update has locked the purchase, before it commits. Issue takes
/// the same row lock before pricing the sale. Never rewrite a stock book source.
pub(crate) async fn ensure_margin_source_kept(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
) -> AppResult<()> {
    let used = invoices::load_kinds(&mut *tx, ctx, false)
        .await?
        .iter()
        .any(|s| s.issued() && s.doc.input.lines.iter().any(|l| l.margin_sources.contains(&id)));
    if used {
        return Err(AppError::conflict(
            "margin_source_used",
            "An issued margin sale uses this purchase. Correct the sale and the purchase with linked notes.",
        ));
    }
    Ok(())
}

/// The invoice the company issues itself for goods bought for the scheme from a person who is not registered
/// (Art. 29(6)(b)): its name, address and TRN, the seller's name and address, the date, the goods, the consideration,
/// and a line for the seller's signature.
async fn margin_purchase_invoice(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    use crate::pdf::bi;
    let e = crate::expenses::load_one(&st, &ctx, id).await?;
    let d = &e.data;
    if !d.parts().iter().all(|p| p.treatment == "margin_goods") || d.credit_note {
        return Err(AppError::conflict("not_margin_goods", "Only goods bought for the profit margin scheme have one"));
    }
    if d.supplier_trn.is_some() {
        return Err(AppError::conflict("registered_seller", "A registered seller issues its own invoice"));
    }
    let us = ctx.profile(&st.db).await?;
    let goods: Vec<String> = d.parts().iter().map(|p| p.description.clone()).collect();
    let rows = vec![
        (bi("Buyer", "المشتري"), us.legal_name.clone()),
        (bi("Buyer's address", "عنوان المشتري"), crate::pdf::address(&us.address)),
        (bi("Buyer's tax registration number", "رقم التسجيل الضريبي للمشتري"), us.trn.clone().unwrap_or_default()),
        (bi("Seller", "البائع"), d.supplier_name.clone()),
        // shortcut: purchases keep no seller address; the line is filled in by hand until supplier profiles have one.
        (bi("Seller's address", "عنوان البائع"), String::new()),
        (bi("Date of purchase", "تاريخ الشراء"), d.date.clone()),
        (bi("Goods", "البضائع"), goods.join("; ")),
        (
            bi("Amount payable for the goods", "المبلغ المستحق الدفع مقابل البضائع"),
            format!("{} {}", d.currency, round2(d.net_amount + d.vat_amount)),
        ),
        (bi("Reference", "مرجع"), d.document_number.clone().unwrap_or_default()),
    ];
    let intro = vec![MARGIN_INVOICE_TEXT.0.to_string(), MARGIN_INVOICE_TEXT.1.to_string()];
    let outro = vec![
        String::new(),
        format!("{}: ____________________", bi("Signature of the seller", "توقيع البائع")),
        String::new(),
        format!("{}: ____________________", bi("Authorised signatory of the buyer", "المفوض بالتوقيع عن المشتري")),
    ];
    let title = bi("Purchase invoice, profit margin scheme", "فواتير الشراء، ونظام هامش الربح");
    let pdf = crate::pdf::letter(&title, &intro, &rows, &outro).map_err(AppError::internal)?;
    ctx.audit(&st.db, "expense.margin_invoice_printed", json!({ "expense_id": id })).await;
    let name = format!("margin-purchase-{}.pdf", d.document_number.clone().unwrap_or_else(|| id.to_string()));
    Ok(crate::io::download("application/pdf", name, pdf))
}

const MARGIN_INVOICE_TEXT: (&str, &str) = (
    "Invoice issued by the buyer for goods bought from a person who is not registered for VAT, to be supplied under the profit margin scheme (Article 29(6)(b) of the Executive Regulation of Federal Decree-Law No. 8 of 2017).",
    "فاتورة صادرة عن المشتري مقابل بضائع تم شراؤها من شخص غير مسجل في ضريبة القيمة المضافة، على أن يتم توريدها بموجب نظام هامش الربح (المادة 29(6)(ب) من اللائحة التنفيذية للمرسوم القانوني الاتحادي رقم 8 لعام 2017).",
);

// ---------------------------------------------------------------------------
// Tax-free tags (Tax Refunds for Tourists Scheme, Cabinet Decision 41/2018)
// ---------------------------------------------------------------------------

/// The least a tagged sale may be, excluding VAT.
pub const TAX_FREE_MINIMUM: Decimal = Decimal::from_parts(250, 0, 0, false, 0);

/// A sale tagged tax free (`InvoiceInput::tax_free_tag`): only by a retailer in the scheme (its tax setting), for
/// standard-rated goods worth at least AED 250 excluding VAT, catalogue items the company marked as outside the
/// scheme left out (`items::ItemData::tourist_refund_excluded`).
pub(crate) async fn tax_free_check(st: &AppState, ctx: &CompanyCtx, s: &Stored) -> AppResult<()> {
    if s.doc.input.tax_free_tag.is_none() {
        return Ok(());
    }
    if !crate::filings::settings(&st.db, ctx.id).await?.is_some_and(|c| c.tourist_refunds) {
        return Err(AppError::field("tax_free_tag", "not_in_scheme"));
    }
    let excluded: Vec<Uuid> = crate::items::load_items(st, ctx)
        .await?
        .into_iter()
        .filter(|i| i.data.tourist_refund_excluded)
        .map(|i| i.id)
        .collect();
    if tax_free_value(&s.doc, &excluded) < TAX_FREE_MINIMUM {
        return Err(AppError::field("tax_free_tag", "below_minimum"));
    }
    Ok(())
}

/// What a tag covers in AED: the net of standard-rated goods lines but `excluded` items, with their share of the document's
/// discounts and charges.
pub fn tax_free_value(doc: &invoices::InvoiceDoc, excluded: &[Uuid]) -> Decimal {
    let t = doc.totals();
    doc.input
        .lines
        .iter()
        .zip(doc.line_values_by_category(&t))
        .filter(|(l, _)| l.tax_category == "S" && l.item_type != "S")
        .filter(|(l, _)| !l.item_id.is_some_and(|i| excluded.contains(&i)))
        .map(|(_, value)| value)
        .sum()
}

// ---------------------------------------------------------------------------
// Registers (Tax > VAT registers)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct RegisterQuery {
    from: Option<String>,
    to: Option<String>,
    /// `csv`, `xlsx` or `pdf`: a download; else JSON.
    format: Option<String>,
}

/// Column keys and their English headers (downloads; the web translates the keys).
const COLUMNS: &[(&str, &str)] = &[
    ("date", "Date"),
    ("event", "Entry"),
    ("invoice", "Invoice"),
    ("customer", "Customer"),
    ("country", "Country"),
    ("amount_aed", "Amount (AED)"),
    ("vat_aed", "VAT (AED)"),
    ("notified_on", "Customer notified"),
    ("supplied", "Date of supply"),
    ("value_aed", "Value (AED)"),
    ("deadline", "Export by"),
    ("exported_on", "Exported on"),
    ("customs_declaration", "Customs declaration"),
    ("transport_document", "Transport document"),
    ("official_evidence", "Official evidence"),
    ("status", "Status"),
    ("bought", "Bought on"),
    ("supplier", "Seller"),
    ("goods", "Goods"),
    ("quantity", "Quantity"),
    ("cost_aed", "Purchase price (AED)"),
    ("sold", "Sold on"),
    ("price_aed", "Selling price (AED)"),
    ("margin_vat_aed", "VAT on the margin (AED)"),
    ("tag", "Tax-free tag"),
    ("eligible_aed", "Goods tagged (AED)"),
];

/// A register of the records above for `[from, to]` (default: this year): `bad_debts` (write-offs and recoveries),
/// `exports` (goods exports supplied in the dates and their evidence), `margin` (the stock book: every good bought for
/// the scheme up to `to`, and its sale) or `tax_free` (tagged sales).
async fn register(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, kind)): Path<(Uuid, String)>,
    Query(q): Query<RegisterQuery>,
) -> AppResult<Response> {
    ctx.require(Role::Viewer)?;
    let today = invoices::today();
    let day = |field: &'static str, raw: &Option<String>, default: Date| match raw.as_deref() {
        None | Some("") => Ok(default),
        Some(x) => v::parse_date(x).ok_or_else(|| AppError::field(field, "invalid_date")),
    };
    let from = day("from", &q.from, today.replace_ordinal(1).expect("day 1"))?;
    let to = day("to", &q.to, today)?;
    let all = invoices::load_all(&st, &ctx).await?;
    let within = |d: Option<Date>| d.is_some_and(|d| from <= d && d <= to);
    let name = |s: &Stored| s.doc.customer.as_ref().map(|c| c.data.name.clone()).unwrap_or_default();
    let opt = |x: &Option<String>| x.clone().unwrap_or_default();
    let (keys, rows): (&[&str], Vec<Vec<String>>) = match kind.as_str() {
        "bad_debts" => {
            let mut rows = Vec::new();
            for s in all.iter().filter(|s| s.issued()) {
                for e in s.doc.bad_debts().events.iter().filter(|e| within(Some(e.date))) {
                    let w = s.doc.write_offs.iter().find(|w| w.id == e.id);
                    rows.push(vec![
                        e.date.to_string(),
                        if e.written_off { "written_off" } else { "recovered" }.into(),
                        opt(&s.number),
                        name(s),
                        e.aed.to_string(),
                        e.vat.to_string(),
                        w.map(|w| w.notified_on.clone()).unwrap_or_default(),
                    ]);
                }
            }
            rows.sort();
            (&["date", "event", "invoice", "customer", "amount_aed", "vat_aed", "notified_on"], rows)
        }
        "exports" => {
            let charged = charged_exports(all.iter(), today.min(to));
            let mut rows = Vec::new();
            for s in all.iter().filter(|s| invoices::goods_export(s) && within(invoices::supplied_on(s))) {
                let ev = s.doc.export_evidence.clone().unwrap_or_default();
                let status = if invoices::export_evidenced(s) {
                    "evidenced"
                } else if charged.contains(&s.id) {
                    "charged"
                } else if invoices::export_overdue(s, today, false) {
                    "overdue"
                } else {
                    "open"
                };
                let value: Decimal = s.doc.line_values_by_category(&s.doc.totals()).iter().sum();
                rows.push(vec![
                    invoices::supplied_on(s).map(|d| d.to_string()).unwrap_or_default(),
                    opt(&s.number),
                    name(s),
                    s.doc.customer.as_ref().map(|c| c.data.address.country.clone()).unwrap_or_default(),
                    value.to_string(),
                    invoices::export_deadline(s).map(|d| d.to_string()).unwrap_or_default(),
                    opt(&ev.exported_on),
                    ev.customs_declaration.clone().or(s.doc.input.customs_declaration.clone()).unwrap_or_default(),
                    opt(&ev.transport_document),
                    opt(&ev.official_evidence),
                    status.into(),
                ]);
            }
            rows.sort();
            let keys: &[&str] = &[
                "supplied",
                "invoice",
                "customer",
                "country",
                "value_aed",
                "deadline",
                "exported_on",
                "customs_declaration",
                "transport_document",
                "official_evidence",
                "status",
            ];
            (keys, rows)
        }
        "margin" => (
            &[
                "bought",
                "supplier",
                "goods",
                "cost_aed",
                "sold",
                "invoice",
                "price_aed",
                "margin_vat_aed",
                "status",
                "quantity",
            ],
            margin_book(&st, &ctx, &all, to).await?,
        ),
        "tax_free" => {
            let excluded: Vec<Uuid> = crate::items::load_items(&st, &ctx)
                .await?
                .into_iter()
                .filter(|i| i.data.tourist_refund_excluded)
                .map(|i| i.id)
                .collect();
            let mut rows: Vec<Vec<String>> = all
                .iter()
                .filter(|s| s.issued() && s.doc.input.tax_free_tag.is_some() && within(crate::filings::tax_date(s)))
                .map(|s| {
                    let value = tax_free_value(&s.doc, &excluded);
                    vec![
                        crate::filings::tax_date(s).map(|d| d.to_string()).unwrap_or_default(),
                        opt(&s.number),
                        opt(&s.doc.input.tax_free_tag),
                        value.to_string(),
                        round2(value * Decimal::new(5, 2)).to_string(),
                    ]
                })
                .collect();
            rows.sort();
            (&["date", "invoice", "tag", "eligible_aed", "vat_aed"], rows)
        }
        _ => return Err(AppError::not_found()),
    };
    let notes = vec![format!("{from} – {to}")];
    if let Some(format) = q.format.as_deref().filter(|f| !f.is_empty()) {
        let header = keys.iter().map(|k| COLUMNS.iter().find(|c| c.0 == *k).map_or(*k, |c| c.1).to_string()).collect();
        let title = format!("VAT register: {kind}");
        ctx.audit(&st.db, "report.exported", json!({ "report": format!("vat_register_{kind}"), "format": format }))
            .await;
        return crate::io::table(format, &format!("vat-register-{kind}-{from}-{to}"), &title, notes, header, rows)
            .await;
    }
    Ok(Json(json!({ "kind": kind, "from": from.to_string(), "to": to.to_string(), "columns": keys, "rows": rows }))
        .into_response())
}

/// The stock book (Art. 29(6)(a)): every purchase of goods for the scheme dated up to `to`, with its linked costs, and
/// the sale it backs (or on hand); then margin-scheme sales typed without a link.
async fn margin_book(st: &AppState, ctx: &CompanyCtx, all: &[Stored], to: Date) -> AppResult<Vec<Vec<String>>> {
    let purchases = crate::expenses::load_range(st, ctx, None, Some(to)).await?;
    let mut rows = Vec::new();
    let mut goods = BTreeMap::new();
    let mut costs = BTreeMap::new();
    for p in purchases.iter().filter(|p| p.data.reversal.is_none() && !p.data.credit_note) {
        let t = p.data.totals();
        if p.data.parts().iter().all(|l| l.treatment == "margin_goods") {
            goods.insert(p.id, p);
            costs.insert(p.id, t.net_aed);
        } else {
            costs.insert(p.id, t.total_aed);
        }
    }
    #[derive(Default)]
    struct Position {
        sold: Decimal,
        held: Decimal,
        sold_cost: Decimal,
        held_cost: Decimal,
        price: Decimal,
        vat: Decimal,
    }
    let changes = invoices::credits::margin_changes(all, to);
    // A purchase has no unit count before it is linked. A later resale
    // replaces the quantity previously returned to stock.
    let mut on_hand: BTreeMap<_, _> = goods.keys().map(|id| (*id, (costs[id], None))).collect();
    let mut sales: Vec<_> = all
        .iter()
        .filter(|s| {
            s.issued()
                && s.kind == "invoice"
                && s.doc.input.margin()
                && crate::filings::tax_date(s).is_some_and(|d| d <= to)
        })
        .collect();
    sales.sort_by_key(|s| (crate::filings::tax_date(s), &s.doc.issued_at, s.id));
    for s in sales {
        let sold = crate::filings::tax_date(s).map(|d| d.to_string()).unwrap_or_default();
        let invoice = s.number.clone().unwrap_or_default();
        let mut totals: BTreeMap<Uuid, Position> = BTreeMap::new();
        let by_line = margin_costs(s, &costs);
        for (index, ((l, t), portions)) in s.doc.input.lines.iter().zip(s.doc.totals().lines).zip(by_line).enumerate() {
            if l.quantity <= Decimal::ZERO {
                continue;
            }
            let change = changes.get(&(s.id, index)).copied().unwrap_or_default();
            let held = change.qty.min(l.quantity);
            let qty = l.quantity - held;
            let share = held / l.quantity;
            let net = (t.net_aed - change.price_aed).max(Decimal::ZERO);
            let tax = (t.margin_vat_aed - change.vat_aed).max(Decimal::ZERO);
            if l.margin_sources.is_empty() {
                let typed = round2(l.quantity * l.purchase_price.unwrap_or_default() * s.doc.fx());
                let back = round2(typed * share);
                if qty > Decimal::ZERO {
                    rows.push(vec![
                        String::new(),
                        String::new(),
                        l.description.clone(),
                        (typed - back).to_string(),
                        sold.clone(),
                        invoice.clone(),
                        net.to_string(),
                        tax.to_string(),
                        "typed".into(),
                        qty.normalize().to_string(),
                    ]);
                }
                if held > Decimal::ZERO {
                    rows.push(vec![
                        String::new(),
                        String::new(),
                        l.description.clone(),
                        back.to_string(),
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                        "on_hand".into(),
                        held.normalize().to_string(),
                    ]);
                }
                continue;
            }
            // Only goods appear as rows. Share the fees, proceeds and VAT by purchase cost.
            let ids: Vec<_> = portions.keys().filter(|id| goods.contains_key(id)).copied().collect();
            let weights: Vec<_> = ids.iter().map(|id| portions[id]).collect();
            let fees = portions.iter().filter(|(id, _)| !goods.contains_key(id)).map(|(_, x)| *x).sum();
            let extra = shares(fees, &weights);
            let prices = shares(net, &weights);
            let vat = shares(tax, &weights);
            for (i, id) in ids.into_iter().enumerate() {
                let row = totals.entry(id).or_default();
                let cost = weights[i] + extra[i];
                let back = round2(cost * share);
                row.sold += qty;
                row.held += held;
                row.sold_cost += cost - back;
                row.held_cost += back;
                row.price += prices[i];
                row.vat += vat[i];
            }
        }
        for (id, row) in totals {
            let p = &goods[&id].data;
            if row.held > Decimal::ZERO {
                on_hand.insert(id, (row.held_cost, Some(row.held)));
            } else {
                on_hand.remove(&id);
            }
            if row.sold > Decimal::ZERO {
                rows.push(vec![
                    p.date.clone(),
                    p.supplier_name.clone(),
                    p.description.clone(),
                    row.sold_cost.to_string(),
                    sold.clone(),
                    invoice.clone(),
                    row.price.to_string(),
                    row.vat.to_string(),
                    "sold".into(),
                    row.sold.normalize().to_string(),
                ]);
            }
        }
    }
    for (id, (cost, qty)) in on_hand {
        let p = &goods[&id].data;
        rows.push(vec![
            p.date.clone(),
            p.supplier_name.clone(),
            p.description.clone(),
            cost.to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "on_hand".into(),
            qty.map(|q| q.normalize().to_string()).unwrap_or_default(),
        ]);
    }
    rows.sort();
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use time::macros::date;
    use uuid::Uuid;

    use crate::invoices::{ExportEvidence, InvoiceDoc, Line, Payment, Retention, RetentionEvent, Stored, WriteOff};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn sale(price: &str, category: &str, item_type: &str) -> Stored {
        let mut doc = InvoiceDoc::default();
        doc.input.issue_date = "2027-01-10".into();
        doc.input.lines = vec![Line {
            quantity: Decimal::ONE,
            unit_price: d(price),
            tax_category: category.into(),
            item_type: item_type.into(),
            ..Default::default()
        }];
        let now = time::OffsetDateTime::now_utc();
        Stored {
            id: Uuid::nil(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            doc,
            imported: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn off(date: &str, amount: &str) -> WriteOff {
        WriteOff {
            id: Uuid::new_v4(),
            date: date.into(),
            amount: d(amount),
            account: "6950".into(),
            ..Default::default()
        }
    }

    fn paid(date: &str, amount: &str) -> Payment {
        Payment { id: Uuid::new_v4(), date: date.into(), amount: d(amount), method: "30".into(), ..Default::default() }
    }

    /// VATP024's example and its rounding: parts of the relief add up to the document's VAT, a recovery brings back
    /// its share, a payment dated before a write-off it would have settled is inconsistent.
    #[test]
    fn bad_debt_relief_is_the_vat_of_what_is_written_off() {
        let mut s = sale("100", "S", "S"); // 105.00, VAT 5.00
        s.doc.write_offs = vec![off("2027-07-20", "52.50"), off("2027-07-25", "52.50")];
        let vat: Vec<String> = s.doc.bad_debts().events.iter().map(|e| e.vat.to_string()).collect();
        assert_eq!(vat, ["2.50", "2.50"]);
        assert_eq!((s.doc.totals().due.to_string(), s.payment_status(&s.doc.totals())), ("0.00".into(), "written_off"));
        // Collected later: 52.50 brings back 2.50, the rest the other 2.50, and nothing stays relieved.
        s.doc.payments = vec![paid("2027-09-01", "52.50"), paid("2027-10-01", "52.50")];
        let b = s.doc.bad_debts();
        let back: Vec<(bool, String, String)> =
            b.events.iter().map(|e| (e.written_off, e.aed.to_string(), e.vat.to_string())).collect();
        assert_eq!(back[2..], [(false, "52.50".into(), "2.50".into()), (false, "52.50".into(), "2.50".into())]);
        assert!(b.unrecovered.is_zero() && b.consistent);
        assert_eq!(s.payment_status(&s.doc.totals()), "paid");

        // 95.25 + 4.76 VAT written off in thirds: 1.59 + 1.58 + 1.59 = 4.76, never a cent more or less.
        let mut odd = sale("95.25", "S", "S");
        odd.doc.write_offs = vec![off("2027-08-01", "33.34"), off("2027-08-02", "33.33"), off("2027-08-03", "33.34")];
        let parts: Vec<Decimal> = odd.doc.bad_debts().events.iter().map(|e| e.vat).collect();
        assert_eq!(parts, [d("1.59"), d("1.58"), d("1.59")]);

        // Half paid first, then the rest written off: relief on the rest only; a payment backdated before the
        // write-off that would need what was written off makes it inconsistent.
        let mut half = sale("10000", "S", "S");
        half.doc.payments = vec![paid("2027-03-01", "5250")];
        half.doc.write_offs = vec![off("2027-07-15", "5250")];
        assert_eq!(half.doc.bad_debts().events[0].vat, d("250.00"));
        half.doc.payments.push(paid("2027-07-01", "100"));
        assert!(!half.doc.bad_debts().consistent);

        // In dollars: AED at the document's rate, the VAT of it in AED.
        let mut usd = sale("100", "S", "S");
        (usd.doc.input.currency, usd.doc.input.exchange_rate) = ("USD".into(), Some(d("3.6725")));
        usd.doc.write_offs = vec![off("2027-08-01", "105")];
        let e = &usd.doc.bad_debts().events[0];
        assert_eq!((e.aed, e.vat), (d("385.61"), d("18.36")));
    }

    /// Written off after the last day of registration: no VAT comes off, alone or after a part relieved before. A later
    /// payment first recovers what was relieved.
    #[test]
    fn a_write_off_after_the_registration_relieves_no_vat() {
        let ended = |date: &str, amount: &str| WriteOff { no_relief: true, ..off(date, amount) };
        let events = |s: &Stored| -> Vec<(Decimal, Decimal)> {
            s.doc.bad_debts().events.iter().map(|e| (e.aed, e.vat)).collect()
        };
        let mut s = sale("2000", "S", "S");
        s.doc.write_offs = vec![ended("2027-12-01", "2100")];
        assert_eq!(events(&s), [(d("2100"), d("0"))]);
        assert!(s.doc.totals().due.is_zero());
        s.doc.write_offs = vec![off("2027-07-20", "1050"), ended("2027-12-01", "1050")];
        s.doc.payments = vec![paid("2027-12-10", "1575")];
        assert_eq!(
            events(&s),
            [(d("1050"), d("50")), (d("1050"), d("0")), (d("1575"), d("50"))],
            "1,050 relieved comes back with its 50, then 525 of the rest"
        );
        let b = s.doc.bad_debts();
        assert!(b.consistent && b.unrecovered == d("525"));
    }

    #[test]
    fn retention_vat_waits_at_most_a_year_from_supply() {
        let mut s = sale("1000", "S", "S");
        s.doc.supply_dropped = Some("2026-11-30".into());
        let r = Retention { percent: d("10"), vat: "on_release".into(), ..Default::default() };
        let held = crate::invoices::retention_lines(&s.doc.input.lines, &r);
        s.doc.input.retention = Some(r);
        s.doc.input.lines.extend(held);
        assert_eq!(crate::retention::state(&s, &[]).unwrap().vat_by.as_deref(), Some("2027-11-30"));
    }

    /// B151 with Art. 64: 1,000 + 50 VAT withholding 100 upfront, its 950 due written off. 100 paid while the retention
    /// is held recovers 100 of the bad debt (4.76 VAT due again): nothing else is due. Released later, the retention is
    /// due on its day and the next 100 settles it, recovering nothing.
    #[test]
    fn a_payment_while_retention_is_held_recovers_the_bad_debt() {
        let mut s = sale("1000", "S", "S");
        s.doc.input.retention = Some(Retention { percent: d("10"), vat: "upfront".into(), ..Default::default() });
        s.doc.write_offs = vec![off("2027-08-01", "950")];
        s.doc.payments = vec![paid("2027-09-01", "100")];
        let b = s.doc.bad_debts();
        let events: Vec<(bool, Decimal, Decimal)> = b.events.iter().map(|e| (e.written_off, e.amount, e.vat)).collect();
        assert_eq!(events, [(true, d("950"), d("45.24")), (false, d("100"), d("4.76"))]);
        assert!(b.consistent);
        assert_eq!((b.unrecovered, s.doc.totals().due), (d("850"), d("0")));
        assert_eq!(crate::statements::invoice_open(&s, date!(2027 - 09 - 30)), Decimal::ZERO, "nothing left open");
        let release = RetentionEvent {
            id: Uuid::new_v4(),
            date: "2027-10-01".into(),
            amount: d("100"),
            kind: "release".into(),
            ..Default::default()
        };
        s.doc.retention_events = vec![release];
        assert_eq!(s.doc.totals_on(date!(2027 - 09 - 30)).due, d("0"), "released later");
        assert_eq!(s.doc.totals_on(date!(2027 - 10 - 01)).due, d("100"));
        s.doc.payments.push(paid("2027-10-05", "100"));
        let b = s.doc.bad_debts();
        assert_eq!((b.events.len(), b.unrecovered, s.doc.totals_on(date!(2027 - 10 - 05)).due), (2, d("850"), d("0")));
        // Released before the write-off, the retention is written off with the rest; the day before, it was not owed.
        s.doc.payments.clear();
        s.doc.write_offs = vec![off("2027-10-02", "1050")];
        let b = s.doc.bad_debts();
        assert_eq!((b.consistent, b.events[0].vat), (true, d("50.00")));
        s.doc.write_offs = vec![off("2027-09-30", "1050")];
        assert!(!s.doc.bad_debts().consistent);
    }

    /// Executive Regulation Art. 30(1), (7), (9): supplied on 10 January 2027, the goods leave by 10 April; flagged
    /// from the 11th; an extension defers it; complete evidence or a debit note charging the VAT clears it.
    #[test]
    fn an_export_has_90_days() {
        let mut s = sale("1000", "Z", "G");
        s.doc.input.transaction_flags = "00000001".into();
        assert!(crate::invoices::goods_export(&s));
        assert_eq!(crate::invoices::export_deadline(&s), Some(date!(2027 - 04 - 10)));
        assert!(!crate::invoices::export_overdue(&s, date!(2027 - 04 - 10), false));
        assert!(crate::invoices::export_overdue(&s, date!(2027 - 04 - 11), false));
        assert!(!crate::invoices::export_overdue(&s, date!(2027 - 04 - 11), true), "charged by a debit note");
        s.doc.export_evidence =
            Some(ExportEvidence { extension_until: Some("2027-05-31".into()), ..Default::default() });
        assert!(!crate::invoices::export_overdue(&s, date!(2027 - 05 - 31), false));
        assert!(crate::invoices::export_overdue(&s, date!(2027 - 06 - 01), false));
        let pairs = [
            (Some("101-1"), Some("AWB 1"), None, false),
            (None, Some("Shipping certificate"), Some("Exit certificate"), false),
            (Some("101-2"), None, None, true),
        ];
        for (customs, transport, official, suspension) in pairs {
            let e = ExportEvidence {
                exported_on: Some("2027-02-01".into()),
                customs_declaration: customs.map(Into::into),
                transport_document: transport.map(Into::into),
                official_evidence: official.map(Into::into),
                suspension,
                ..Default::default()
            };
            assert!(e.complete(), "{e:?}");
            s.doc.export_evidence = Some(e);
            assert!(!crate::invoices::export_overdue(&s, date!(2027 - 06 - 01), false));
        }
        // Every document, but the goods left on the 91st day (the extension above lapsed): taxed all the same (30(9)).
        let late = ExportEvidence {
            exported_on: Some("2027-04-11".into()),
            customs_declaration: Some("101-1".into()),
            transport_document: Some("AWB 1".into()),
            ..Default::default()
        };
        assert!(late.complete());
        s.doc.export_evidence = Some(late);
        assert!(!crate::invoices::export_evidenced(&s));
        assert!(crate::invoices::export_overdue(&s, date!(2027 - 04 - 11), false));
        s.doc.export_evidence.as_mut().unwrap().exported_on = Some("2027-04-10".into());
        assert!(crate::invoices::export_evidenced(&s), "on the 90th day");
        let half = ExportEvidence {
            exported_on: Some("2027-02-01".into()),
            customs_declaration: Some("1".into()),
            ..Default::default()
        };
        assert!(!half.complete(), "a customs declaration alone proves no exit");
        assert!(!crate::invoices::goods_export(&sale("1000", "Z", "S")), "services: Art. 31");
    }

    /// Goods of 10,000 with a packing charge of 1,000 exported and charged again: 11,000 at 5% clears the export when the
    /// note replaces the sale; a delivery charge on another debit note does not make up for goods billed at 10,000.
    #[test]
    fn an_exports_own_charges_are_charged_with_it() {
        let with = |mut s: Stored, amount: &str| {
            s.doc.input.adjustments = vec![crate::calc::Adjustment {
                charge: true,
                amount: Some(d(amount)),
                tax_category: s.doc.input.lines[0].tax_category.clone(),
                ..Default::default()
            }];
            s
        };
        let mut export = with(sale("10000", "Z", "G"), "1000");
        export.doc.input.transaction_flags = "00000001".into();
        let mut note = with(sale("10000", "S", "G"), "1000");
        note.id = Uuid::from_u128(1);
        note.doc.input.debit_note =
            Some(crate::invoices::CreditNoteRef { original_invoice_id: Some(export.id), ..Default::default() });
        let day = date!(2027 - 04 - 11);
        let cleared = |note: &Stored| super::charged_exports([&export, note].into_iter(), day).len() == 1;
        assert!(!cleared(&note));
        note.doc.replaces = Some(export.id);
        assert!(cleared(&note));
        note.doc.input.lines[0].unit_price = d("9000");
        assert!(!cleared(&with(note, "2000")), "1,000 of the goods is missing, whatever else is charged");
    }

    /// Cabinet Decision 41/2018: a tag covers standard-rated goods, an excluded catalogue item left out.
    #[test]
    fn a_tax_free_tag_counts_goods_excluding_vat() {
        let mut s = sale("250", "S", "G");
        assert_eq!(super::tax_free_value(&s.doc, &[]), d("250.00"));
        // 300 less 100 on the document: 200 and its 10 of VAT, below the minimum.
        let mut less = sale("300", "S", "G");
        less.doc.input.adjustments =
            vec![crate::calc::Adjustment { amount: Some(d("100")), tax_category: "S".into(), ..Default::default() }];
        assert_eq!(super::tax_free_value(&less.doc, &[]), d("200.00"));
        let item = Uuid::new_v4();
        s.doc.input.lines[0].item_id = Some(item);
        assert!(super::tax_free_value(&s.doc, &[item]).is_zero());
        assert!(super::tax_free_value(&sale("1000", "S", "S").doc, &[]).is_zero(), "services are not tagged");
    }
}
