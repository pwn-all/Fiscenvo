//! Opening balances by customer and supplier (docs/MIGRATION.md "Open items from a spreadsheet"): the invoices, credit
//! notes and bills still open at a cut-over, entered from a spreadsheet when the old app has no connector here. Like
//! the documents a move brings over (`migrate.rs`), they post nothing (an opening journal on the cut-over holds the
//! receivables and payables), stay out of VAT returns and e-invoicing, and feed statements, ageing, reminders and the
//! payments that follow (Dr bank, Cr 1100 or Dr 2000, Cr bank).
//!
//! A document marked like this is never in a VAT return, so: owners and admins only, in a signed-in session (never an
//! API token); one cut-over per company (the first move or import fixes it) with an opening journal on that day;
//! every document dated on or before it; refused once a document of the company's own is dated on or before it, a VAT
//! return it filed starts on or before it, or the books are closed over it. Every import is audited.
//!
//! The VAT a document's total holds is kept on it (`taxed`): a credit note on the invoice gives it back and a bad debt
//! relieves it here (Decree-Law Arts. 61-64), and a bill unpaid for six months gives its input tax back (Executive
//! Regulation Art. 54(2)).

use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::post};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, seal_doc};
use crate::customers::{Customer, CustomerData};
use crate::error::{AppError, AppResult};
use crate::expenses::{ExpenseData, StoredExpense};
use crate::invoices::{InvoiceDoc, InvoiceInput, Line, Payment};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, expenses, filings, invoices, io, ledger, rfc3339, suppliers};

const MAX_ROWS: usize = 2000;
/// Open items and the opening journal may differ by rounding: within this, the preview shows no difference.
const TOLERANCE: Decimal = Decimal::ONE;

/// One open document, as a spreadsheet row mapped in the browser.
#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Row {
    pub number: String,
    pub date: String,
    pub due_date: Option<String>,
    /// The customer or supplier, by name; with `trn` matched by TRN first.
    pub contact: String,
    pub trn: Option<String>,
    /// AED unless given.
    pub currency: Option<String>,
    /// AED per unit of `currency` (required for another currency).
    pub rate: Option<Decimal>,
    /// The document's total (default: `open`).
    pub total: Option<Decimal>,
    /// What was still open at the cut-over.
    pub open: Decimal,
    /// The VAT in `total` (a bill's: the input tax recovered on it); without it `ImportIn::vat` answers.
    pub vat: Option<Decimal>,
    /// A bill's: how much of the input tax on what is open the old app had taken back by the cut-over
    /// (`ExpenseData::vat_taken_back`).
    pub vat_taken_back: Option<Decimal>,
    /// A credit note (a customer's) or a supplier credit note.
    pub credit: bool,
}

#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct ImportIn {
    pub cutover: String,
    /// "invoices" or "bills".
    pub kind: String,
    /// The rows without `vat`: "included" (5% VAT in their totals) or "none". A VAT-registered company must say.
    pub vat: Option<String>,
    pub rows: Vec<Row>,
}

/// A row checked and normalised.
#[derive(Clone, Debug)]
pub struct Clean {
    pub number: String,
    pub date: Date,
    pub due: Option<Date>,
    pub contact: String,
    pub trn: Option<String>,
    pub currency: String,
    pub rate: Decimal,
    pub total: Decimal,
    pub open: Decimal,
    pub vat: Decimal,
    pub taken_back: Option<Decimal>,
    pub credit: bool,
}

impl Clean {
    /// The share of the VAT in what is open.
    fn open_vat(&self) -> Decimal {
        round2(self.vat * self.open / self.total)
    }

    /// What it adds to receivables (invoices) or payables (bills) in AED: credit notes lower it.
    pub fn aed(&self) -> Decimal {
        let x = round2(self.open * self.rate);
        if self.credit { -x } else { x }
    }
}

fn money_ok(d: Decimal) -> bool {
    d.normalize().scale() <= 2 && d > Decimal::ZERO && d <= Decimal::from(1_000_000_000_000u64)
}

/// The most VAT an amount of `total` can hold: its net is at least 20 times the VAT less 0.10, or 5% of it rounds to less.
pub(crate) fn most_vat(total: Decimal) -> Decimal {
    let most = total.saturating_add(Decimal::new(10, 2)) / Decimal::from(21);
    round2(most.round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero).max(Decimal::ZERO))
}

/// `total` as a standard-rated net whose 5% is `vat`, and the rest that bears none; they add up to it to the fils.
/// `None`: more VAT than 5% of any part of it. An app that rounds VAT line by line can state a little more than 5% of the
/// net (up to 1% of it on lines of 10 or more): that stays in the total, not in the VAT.
pub(crate) fn taxed(total: Decimal, vat: Decimal) -> Option<(Decimal, Decimal)> {
    if vat.is_zero() {
        return Some((Decimal::ZERO, total));
    }
    let v = vat.min(most_vat(total));
    if v <= Decimal::ZERO || vat - v > (vat / Decimal::ONE_HUNDRED).max(Decimal::new(5, 2)) {
        return None;
    }
    let (twenty, left) = (v.saturating_mul(Decimal::from(20)), total - v);
    // Beyond what rounding explains, the rest is something else sold with it. Up to 20 v + 0.09 the 5% still rounds to `v`.
    let net = if left - twenty > Decimal::ONE { twenty } else { left.min(twenty + Decimal::new(9, 2)) };
    Some((net, left - net))
}

/// The lines of an invoice or credit note known by its `total` and the `vat` in it only (`taxed`).
pub(crate) fn lines(description: &str, total: Decimal, vat: Decimal) -> Option<Vec<Line>> {
    let (net, rest) = taxed(total, vat)?;
    let line = |unit_price: Decimal, category: &str| Line {
        description: description.into(),
        item_type: "S".into(),
        quantity: Decimal::ONE,
        unit_code: "C62".into(),
        unit_price,
        tax_category: category.into(),
        ..Default::default()
    };
    Some([(net, "S"), (rest, "O")].into_iter().filter(|x| !x.0.is_zero()).map(|x| line(x.0, x.1)).collect())
}

/// Keeps the input tax recovered on an open bill of `open` in all (`false`: more than 5% of it).
pub(crate) fn bill_vat(d: &mut ExpenseData, open: Decimal, vat: Decimal) -> bool {
    if vat.is_zero() {
        return true;
    }
    if taxed(open, vat).is_none() {
        return false;
    }
    (d.net_amount, d.vat_amount, d.treatment) = (open - vat, vat, "standard".into());
    d.document_fx = true; // converted as one amount: what the opening journal holds
    true
}

/// The due date of a bill brought over without one, which its six months run from (Executive Regulation Art. 54(2)): by its
/// supplier's payment terms, else by the company's (`true`: the check names those).
pub(crate) fn due_by_terms(d: &mut ExpenseData, date: Date, profiles: &[suppliers::Profile], days: u32) -> bool {
    if d.credit_note || d.due_date.is_some() {
        return false;
    }
    let supplier = match d.supplier_id {
        Some(id) => profiles.iter().find(|p| p.id == id),
        None => suppliers::payee(profiles, d.supplier_trn.as_deref(), &d.supplier_name),
    };
    let terms = supplier.and_then(|p| p.data.payment_terms);
    d.due_date = Some(terms.map_or(date + time::Duration::days(days.into()), |t| t.due(date)).to_string());
    terms.is_none()
}

/// Registered for VAT, now or until a last day: its documents may hold VAT.
pub(crate) async fn registered(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    let ended = filings::settings(&st.db, ctx.id).await?.is_some_and(|s| s.vat_final.is_some());
    Ok(ended || ctx.profile(&st.db).await?.vat_registered)
}

/// Checks the rows of one import (field errors `rows.{i}.{field}`); pure, so a spreadsheet can never put a malformed
/// document in the books.
pub fn clean(cutover: Date, kind: &str, vat: Option<&str>, rows: &[Row], e: &mut Errors) -> Vec<Clean> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    match vat {
        Some("included" | "none") => {}
        Some(_) => e.add("vat", "invalid"),
        None if rows.iter().any(|r| r.vat.is_none()) => e.add("vat", "required"),
        None => {}
    }
    for (i, r) in rows.iter().enumerate() {
        let f = |name: &str| format!("rows.{i}.{name}");
        let before = e.0.len();
        let number = r.number.trim().to_string();
        e.text(&f("number"), &number, 1, 60);
        let contact = r.contact.trim().to_string();
        e.text(&f("contact"), &contact, 1, 200);
        let date = v::parse_date(&r.date);
        match date {
            None => e.add(f("date"), if r.date.is_empty() { "required" } else { "invalid_date" }),
            Some(d) if d > cutover => e.add(f("date"), "after_cutover"),
            _ => {}
        }
        let due = r.due_date.as_deref().map(v::parse_date);
        if matches!(due, Some(None)) {
            e.add(f("due_date"), "invalid_date");
        }
        let trn = r.trn.as_deref().map(v::compact_upper).filter(|t| !t.is_empty());
        if trn.as_deref().is_some_and(|t| !v::is_trn(t)) {
            e.add(f("trn"), "invalid_trn");
        }
        let currency = r.currency.as_deref().map(str::trim).filter(|c| !c.is_empty()).unwrap_or("AED").to_uppercase();
        if !v::is_currency(&currency) {
            e.add(f("currency"), "invalid");
        }
        let rate = if currency == "AED" { Some(Decimal::ONE) } else { r.rate };
        if rate.is_none_or(|x| x <= Decimal::ZERO || x.normalize().scale() > 6 || x > Decimal::from(100_000)) {
            e.add(f("rate"), if r.rate.is_none() { "required" } else { "out_of_range" });
        }
        if !money_ok(r.open) {
            e.add(f("open"), "out_of_range");
        }
        let total = r.total.unwrap_or(r.open);
        if !money_ok(total) || total < r.open {
            e.add(f("total"), "out_of_range");
        }
        let vat = match (r.vat, vat) {
            (Some(given), _) => given,
            (None, Some("included")) if e.0.len() == before => round2(total * Decimal::from(5) / Decimal::from(105)),
            _ => Decimal::ZERO,
        };
        if vat < Decimal::ZERO || vat.normalize().scale() > 2 || (e.0.len() == before && taxed(total, vat).is_none()) {
            e.add(f("vat"), "out_of_range");
        }
        let taken_back = r.vat_taken_back.filter(|_| kind == "bills" && !r.credit);
        if let Some(x) = taken_back
            && (x < Decimal::ZERO
                || x.normalize().scale() > 2
                || (e.0.len() == before && x > round2(vat * r.open / total)))
        {
            e.add(f("vat_taken_back"), "out_of_range");
        }
        // Sales use our own numbering. Check bills after resolving each supplier below.
        if kind != "bills" && !number.is_empty() && !seen.insert(number.clone()) {
            e.add(f("number"), "duplicate");
        }
        if e.0.len() == before {
            out.push(Clean {
                number,
                date: date.expect("checked"),
                due: due.flatten(),
                contact,
                trn,
                currency,
                rate: rate.expect("checked"),
                total,
                open: r.open,
                vat: round2(vat),
                taken_back,
                credit: r.credit,
            });
        }
    }
    out
}

/// Owners and admins, in the app: never an API token or a messenger link (as a move, `migrate::guard`).
fn guard(ctx: &CompanyCtx) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    Ok(())
}

/// Both connectors and spreadsheets share one opening. An opening journal can have no
/// documents, and a spreadsheet's opening journal may have been entered by hand.
pub(crate) async fn cutover_conflict(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    cutover: Date,
    new_journal: bool,
) -> AppResult<Option<String>> {
    let day = cutover.to_string();
    let fixed: Option<String> = sqlx::query_scalar(
        "SELECT fixed FROM ( \
            SELECT source_id AS fixed FROM migration_records WHERE company_id = $1 AND kind = 'opening' \
            UNION ALL SELECT to_char(imported_cutover, 'YYYY-MM-DD') FROM invoices WHERE company_id = $1 AND imported_cutover IS NOT NULL \
              AND deleted_at IS NULL \
            UNION ALL SELECT to_char(imported_cutover, 'YYYY-MM-DD') FROM expenses WHERE company_id = $1 AND imported_cutover IS NOT NULL \
              AND deleted_at IS NULL \
         ) openings WHERE $3 OR fixed <> $2 LIMIT 1",
    )
    .bind(ctx.id)
    .bind(&day)
    .bind(new_journal)
    .fetch_optional(db)
    .await?;
    Ok(fixed.map(|date| {
        if day == date {
            format!(
                "This company already has an opening on {date}. Reconcile it before bringing in another trial balance."
            )
        } else {
            format!("This company's cut-over is {date}. Use that date.")
        }
    }))
}

/// Why open items, or an opening journal's VAT, cannot come in at `cutover` (`409`), checked again inside the import.
pub(crate) async fn refused(st: &AppState, ctx: &CompanyCtx, cutover: Date) -> AppResult<()> {
    if cutover > invoices::today() {
        return Err(AppError::field("cutover", "in_future"));
    }
    if let Some(reason) = cutover_conflict(&st.db, ctx, cutover, false).await? {
        return Err(AppError::conflict("cutover_fixed", reason));
    }
    ensure_nothing_before(st, ctx, cutover).await
}

/// No closed books, filed VAT return or document of the company's own on or before `cutover`.
async fn ensure_nothing_before(st: &AppState, ctx: &CompanyCtx, cutover: Date) -> AppResult<()> {
    if filings::books_closed_until(&st.db, ctx.id).await?.is_some_and(|c| c >= cutover) {
        return Err(AppError::conflict("period_locked", "The books are closed over this cut-over"));
    }
    let filed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filings WHERE company_id = $1 AND kind = 'vat' AND status = 'filed' AND period_start <= $2) \
         OR EXISTS (SELECT 1 FROM vat_group_periods WHERE company_id = $1 AND period_start <= $2)",
    )
    .bind(ctx.id)
    .bind(cutover)
    .fetch_one(&st.db)
    .await?;
    let purchases: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM expenses WHERE company_id = $1 AND deleted_at IS NULL AND imported_cutover IS NULL \
         AND date <= $2)",
    )
    .bind(ctx.id)
    .bind(cutover)
    .fetch_one(&st.db)
    .await?;
    let ours = |s: &invoices::Stored| {
        s.issued() && s.imported.is_none() && v::parse_date(&s.doc.input.issue_date).is_some_and(|d| d <= cutover)
    };
    let sales = invoices::load_all(st, ctx).await?.iter().any(ours)
        || invoices::load_self_billed(st, ctx).await?.iter().any(ours);
    if filed || purchases || sales {
        return Err(AppError::conflict(
            "documents_before_cutover",
            "Documents or VAT returns of this company are dated on or before the cut-over: its open items are already here",
        ));
    }
    Ok(())
}

/// The control account (1100 or 2000) at the end of the cut-over, and whether a journal is dated on it.
async fn opening(st: &AppState, ctx: &CompanyCtx, account: &str, cutover: Date) -> AppResult<(Decimal, bool)> {
    let books = ledger::Books::load(st, ctx).await?;
    let sign = if account == ledger::acct::PAYABLES { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let (mut balance, mut journal) = (round2(Decimal::ZERO), false);
    for p in books.postings(ledger::Basis::Accrual).iter().filter(|p| p.date <= cutover) {
        journal |= p.source == "journal" && p.date == cutover;
        balance +=
            p.lines.iter().filter(|l| l.account == account).map(|l| sign * (l.debit - l.credit)).sum::<Decimal>();
    }
    Ok((balance, journal))
}

/// What an import would write, worked out first so the preview shows exactly the same.
struct Plan {
    cutover: Date,
    customers: Vec<(Uuid, CustomerData)>,
    index: io::CustomerIndex,
    invoices: Vec<(Uuid, String, String, InvoiceDoc)>,
    expenses: Vec<(Uuid, Date, ExpenseData)>,
    report: Value,
}

async fn plan(st: &AppState, ctx: &CompanyCtx, req: &ImportIn) -> AppResult<Plan> {
    guard(ctx)?;
    let mut e = Errors::default();
    let cutover = v::parse_date(&req.cutover);
    if cutover.is_none() {
        e.add("cutover", if req.cutover.is_empty() { "required" } else { "invalid_date" });
    }
    if !["invoices", "bills"].contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    if req.rows.is_empty() || req.rows.len() > MAX_ROWS {
        e.add("rows", if req.rows.is_empty() { "required" } else { "too_long" });
    }
    // A company never registered has no VAT in its documents: nothing to ask.
    let registered = registered(st, ctx).await?;
    if !registered && (req.vat.as_deref() == Some("included") || req.rows.iter().any(|r| r.vat > Some(Decimal::ZERO))) {
        e.add("vat", "requires_vat_registration");
    }
    let answer = if registered { req.vat.as_deref() } else { Some("none") };
    let rows = cutover.map(|c| clean(c, &req.kind, answer, &req.rows, &mut e)).unwrap_or_default();
    e.finish()?;
    let cutover = cutover.expect("checked");
    refused(st, ctx, cutover).await?;
    let bills = req.kind == "bills";
    let account = if bills { ledger::acct::PAYABLES } else { ledger::acct::RECEIVABLES };
    let (control, journal) = opening(st, ctx, account, cutover).await?;
    if !journal {
        return Err(AppError::conflict(
            "no_opening_journal",
            "Post the opening journal (the trial balance of the old app) on the cut-over first",
        ));
    }
    let profile = ctx.profile(&st.db).await?;
    let now = rfc3339(OffsetDateTime::now_utc());
    let mut p = Plan {
        cutover,
        customers: Vec::new(),
        index: Default::default(),
        invoices: Vec::new(),
        expenses: Vec::new(),
        report: Value::Null,
    };
    // What the open items already here and the rows to bring in add to the control account, in AED.
    let (mut already, mut brought, mut new) = (0usize, round2(Decimal::ZERO), round2(Decimal::ZERO));
    let mut problems = Errors::default();
    let mut matched: Vec<Value> = Vec::new();
    // Bills whose due date is worked out from the company's payment terms.
    let mut by_terms = Vec::new();
    if bills {
        let existing: Vec<expenses::StoredExpense> =
            expenses::load_range_all(st, ctx, None, None).await?.into_iter().filter(|x| x.imported.is_some()).collect();
        let profiles = suppliers::load_all(st, ctx).await?;
        let mut documents = io::Documents::default();
        for x in &existing {
            documents.add(&x.data, true);
            // At the cut-over, as the opening journal holds it: later payments do not change it.
            brought += round2(crate::statements::purchase_open(x, cutover) * x.data.fx());
        }
        for (i, r) in rows.iter().enumerate() {
            let mut d = ExpenseData {
                date: r.date.to_string(),
                supplier_name: r.contact.clone(),
                supplier_trn: r.trn.clone(),
                document_number: Some(r.number.clone()),
                description: format!("Open {} at the cut-over", if r.credit { "supplier credit" } else { "bill" }),
                category: "other".into(),
                currency: r.currency.clone(),
                exchange_rate: (r.currency != "AED").then_some(r.rate),
                net_amount: r.open,
                vat_amount: Decimal::ZERO,
                treatment: "out_of_scope".into(),
                credit_note: r.credit,
                due_date: r.due.filter(|_| !r.credit).map(|d| d.to_string()),
                notes: Some(format!("Total {} {}; open at the cut-over {}", r.total, r.currency, r.open)),
                ..Default::default()
            };
            // In AED, as the return and 1310 hold it.
            d.vat_taken_back = r.taken_back.map(|x| round2(x * r.rate));
            if !bill_vat(&mut d, r.open, r.open_vat()) {
                problems.add(format!("rows.{i}.vat"), "out_of_range");
                continue;
            }
            d.normalize();
            suppliers::link_to(&profiles, &mut d)?;
            let company_terms = due_by_terms(&mut d, r.date, &profiles, profile.payment_terms_days);
            match documents.find(&d) {
                Some(true) => {
                    already += 1;
                    continue;
                }
                Some(false) => {
                    problems.add(format!("rows.{i}.number"), "duplicate");
                    continue;
                }
                None => documents.add(&d, false),
            }
            if d.validate().is_err() {
                problems.add(format!("rows.{i}.number"), "invalid");
                continue;
            }
            if company_terms {
                by_terms.push(r.number.clone());
            }
            p.expenses.push((Uuid::now_v7(), r.date, d));
            new += r.aed();
        }
    } else {
        let all = invoices::load_all(st, ctx).await?;
        for x in all.iter().filter(|x| x.imported.is_some()) {
            brought += round2(crate::statements::invoice_open(x, cutover) * x.doc.fx());
        }
        let existing = crate::customers::load_all(&st.db, ctx).await?;
        p.index = io::CustomerIndex::new(&existing);
        let mut snapshots: HashMap<Uuid, CustomerData> = existing.into_iter().map(|c| (c.id, c.data)).collect();
        let numbers: HashMap<&str, &invoices::Stored> =
            all.iter().filter_map(|x| Some((x.number.as_deref()?, x))).collect();
        for (i, r) in rows.iter().enumerate() {
            let mut c = CustomerData {
                kind: "business".into(),
                name: r.contact.clone(),
                legal_name: Some(r.contact.clone()),
                trn: r.trn.clone(),
                ..Default::default()
            };
            c.normalize();
            let customer = match p.index.find(&c) {
                Err(_) => {
                    problems.add(format!("rows.{i}.contact"), "several_customers");
                    continue;
                }
                Ok(Some(id)) => {
                    // Found by its TRN under another name: shown, so a person sees whose it becomes.
                    if p.index.renamed(id, &c.name) && !matched.iter().any(|m: &Value| m["contact"] == c.name) {
                        let name = snapshots.get(&id).map(|s| &s.name);
                        matched.push(json!({ "contact": c.name, "customer": name }));
                    }
                    id
                }
                Ok(None) => {
                    let id = Uuid::now_v7();
                    p.index.add(&c, id);
                    snapshots.insert(id, c.clone());
                    p.customers.push((id, c));
                    id
                }
            };
            if let Some(x) = numbers.get(r.number.as_str()) {
                // Brought in by an earlier run for this customer: nothing to add (reruns are safe).
                if x.imported == Some(cutover) && x.doc.input.customer_id == Some(customer) {
                    already += 1;
                } else {
                    problems.add(format!("rows.{i}.number"), "taken");
                }
                continue;
            }
            let kind = if r.credit { "credit_note" } else { "invoice" };
            let description =
                format!("Opening balance: {} {}", if r.credit { "credit note" } else { "invoice" }, r.number);
            let mut doc = InvoiceDoc {
                input: InvoiceInput {
                    kind: kind.into(),
                    customer_id: Some(customer),
                    issue_date: r.date.to_string(),
                    due_date: r.due.filter(|_| !r.credit).map(|d| d.to_string()),
                    currency: r.currency.clone(),
                    exchange_rate: (r.currency != "AED").then_some(r.rate),
                    notes: Some(format!("Open at the cut-over {cutover}")),
                    lines: lines(&description, r.total, r.vat).expect("checked"),
                    ..Default::default()
                },
                uuid: Some(Uuid::now_v7()),
                type_code: Some(if r.credit { "381".into() } else { "380".into() }),
                customer: Some(Customer {
                    id: customer,
                    data: snapshots.get(&customer).cloned().unwrap_or_default(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                }),
                seller: Some(Box::new(profile.clone())),
                ..Default::default()
            };
            // What was settled before the cut-over: the document shows what was still open.
            if r.total > r.open {
                doc.payments.push(Payment {
                    id: Uuid::now_v7(),
                    date: cutover.to_string(),
                    amount: r.total - r.open,
                    method: "30".into(),
                    reference: Some("Settled before the cut-over".into()),
                    ..Default::default()
                });
            }
            p.invoices.push((Uuid::now_v7(), kind.to_string(), r.number.clone(), doc));
            new += r.aed();
        }
    }
    problems.finish()?;
    let documents = brought + new;
    let difference = control - documents;
    p.report = json!({
        "cutover": cutover.to_string(), "kind": req.kind,
        "new": p.invoices.len() + p.expenses.len(), "customers_new": p.customers.len(), "already": already,
        "matched": matched, "amount": new,
        "due_by_terms": { "count": by_terms.len(), "days": profile.payment_terms_days,
                          "numbers": &by_terms[..by_terms.len().min(20)] },
        "checks": { "account": account, "journal": control, "documents": documents,
                                   "difference": difference, "matches": difference.abs() <= TOLERANCE },
    });
    Ok(p)
}

async fn preview(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ImportIn>) -> AppResult<Json<Value>> {
    Ok(Json(plan(&st, &ctx, &req).await?.report))
}

async fn import(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<ImportIn>) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    // Planned holding the company row: a document issued, a return filed or another import meanwhile waits for this
    // one (and is then refused itself, or finds these documents already here), so nothing is checked on stale books.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let p = plan(&st, &ctx, &req).await?;
    // The six months of a bill unpaid since then may have ended in a return filed after the cut-over.
    let taken_back = p.expenses.iter().flat_map(|(_, _, d)| expenses::vat_change_dates(d, p.cutover));
    filings::ensure_unlocked_all(&st.db, ctx.id, taken_back.collect::<Vec<_>>()).await?;
    let profile = ctx.profile(&st.db).await?;
    io::insert_customers(&st, &ctx, &p.customers, &p.index, &mut tx).await?;
    for (id, kind, number, doc) in &p.invoices {
        crate::review::consider_in(&mut tx, &ctx, "invoice", *id, Some("import")).await?;
        let inserted = sqlx::query(
            "INSERT INTO invoices (id, company_id, kind, status, number, data, imported_cutover) VALUES ($1, $2, $3, 'issued', $4, $5, $6)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(kind)
        .bind(number)
        .bind(seal_doc(&ctx.dek, "invoices", *id, doc))
        .bind(p.cutover)
        .execute(&mut *tx)
        .await;
        match inserted {
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                return Err(AppError::conflict(
                    "conflict",
                    format!("Number {number} was just used; run the import again"),
                ));
            }
            r => r?,
        };
    }
    for (id, date, e) in &p.expenses {
        crate::review::consider_in(&mut tx, &ctx, "expense", *id, Some("import")).await?;
        sqlx::query("INSERT INTO expenses (id, company_id, date, data, imported_cutover) VALUES ($1, $2, $3, $4, $5)")
            .bind(id)
            .bind(ctx.id)
            .bind(date)
            .bind(seal_doc(&ctx.dek, "expenses", *id, e))
            .bind(p.cutover)
            .execute(&mut *tx)
            .await?;
    }
    io::advance_sequences(&mut tx, ctx.id, &profile, p.invoices.iter().map(|x| x.2.as_str())).await?;
    ctx.audit_tx(
        &mut tx,
        "opening_items.imported",
        json!({ "kind": req.kind, "cutover": p.cutover.to_string(), "documents": p.invoices.len() + p.expenses.len(),
                "customers": p.customers.len() }),
    )
    .await?;
    tx.commit().await?;
    for c in p.invoices.iter().filter_map(|x| x.3.input.customer_id).collect::<HashSet<_>>() {
        crate::portal::touch(&st, &ctx, Some(c)).await;
    }
    Ok(Json(p.report))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VatIn {
    vat: Option<Decimal>,
}

/// The VAT to enter: some, in fils.
fn entered(ctx: &CompanyCtx, req: &VatIn) -> AppResult<Decimal> {
    ctx.require(Role::Accountant)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    let vat = req.vat.ok_or_else(|| AppError::field("vat", "required"))?;
    let mut e = Errors::default();
    e.decimal("vat", vat, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2);
    e.finish()?;
    Ok(round2(vat))
}

fn vat_settled() -> AppError {
    AppError::conflict(
        "opening_vat",
        "The VAT is entered once, on a document brought over as one amount without VAT, before a credit note, a bad \
         debt or a supplier's notice uses it",
    )
}

/// The VAT in the total of an invoice brought over as one amount without VAT, entered once and before a credit note or
/// a bad debt used it. The total, what is owed and the books stay.
async fn invoice_vat(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<VatIn>,
) -> AppResult<Json<Value>> {
    let vat = entered(&ctx, &req)?;
    if !registered(&st, &ctx).await? {
        return Err(AppError::field("vat", "requires_vat_registration"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    // A credit note takes this row lock before it is issued: its limits are read after this or it is found here.
    let mut s = invoices::load_in(&mut tx, &ctx, id).await?;
    let single = matches!(s.doc.input.lines.as_slice(), [l] if l.tax_category == "O");
    let used = !s.doc.write_offs.is_empty()
        || invoices::load_kinds(&mut *tx, &ctx, false)
            .await?
            .iter()
            .any(|n| n.issued() && invoices::credits::references(n).contains(&id));
    if s.imported.is_none() || s.kind != "invoice" || !single || used {
        return Err(vat_settled());
    }
    let posted = |s: &invoices::Stored| -> Vec<(Date, String)> {
        let both = [ledger::Basis::Accrual, ledger::Basis::Cash];
        both.into_iter()
            .flat_map(|b| ledger::invoice_postings(s, b))
            .map(|p| (p.date, format!("{:?}", p.lines)))
            .collect()
    };
    let before = posted(&s);
    let description = s.doc.input.lines[0].description.clone();
    s.doc.input.lines =
        lines(&description, s.doc.totals().tax_inclusive, vat).ok_or_else(|| AppError::field("vat", "out_of_range"))?;
    // Only the rounding of a payment in another currency could move with it.
    let moved: Vec<Date> = posted(&s).into_iter().filter(|p| !before.contains(p)).map(|p| p.0).collect();
    filings::ensure_unlocked_all(&st.db, ctx.id, moved).await?;
    invoices::save_in(&mut tx, &ctx, &mut [&mut s]).await?;
    ctx.audit_tx(&mut tx, "invoice.opening_vat_entered", json!({ "invoice_id": id })).await?;
    let out = invoices::issued_json(&st, &ctx, &s, None).await?;
    tx.commit().await?;
    invoices::touch_portals(&st, &ctx, &[&mut s]).await;
    Ok(Json(out))
}

/// The input tax recovered on what an open bill brought over still asked at the cut-over, entered once: it is given
/// back when the bill stays unpaid for six months (Executive Regulation Art. 54(2)), in open periods only.
async fn expense_vat(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<VatIn>,
) -> AppResult<Json<Value>> {
    let vat = entered(&ctx, &req)?;
    if !registered(&st, &ctx).await? {
        return Err(AppError::field("vat", "requires_vat_registration"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let one_amount = |b: &StoredExpense| {
        let d = &b.data;
        let credited = d.paid().iter().any(|p| p.method == "credit_note");
        b.imported.is_some() && !d.credit_note && d.treatment == "out_of_scope" && d.lines.is_empty() && !credited
    };
    expenses::change_settlement(&st, &mut tx, &ctx, id, false, |b, d| {
        if !one_amount(b) {
            return Err(vat_settled());
        }
        if !bill_vat(d, b.payable_amount(), vat) {
            return Err(AppError::field("vat", "out_of_range"));
        }
        Ok(())
    })
    .await?;
    ctx.audit_tx(&mut tx, "expense.opening_vat_entered", json!({ "expense_id": id })).await?;
    tx.commit().await?;
    expenses::one(&st, &ctx, id).await.map(Json)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CorrectIn {
    /// Goes into the audit log.
    reason: String,
    /// The version of the document a person confirmed.
    updated_at: Option<String>,
    /// The right cut-over (`change_cutover`).
    cutover: String,
}

fn reason(ctx: &CompanyCtx, req: &CorrectIn) -> AppResult<String> {
    guard(ctx)?;
    let reason = req.reason.trim().to_string();
    let mut e = Errors::default();
    e.text("reason", &reason, 3, 500);
    e.finish()?;
    Ok(reason)
}

/// Deletes a document brought over wrongly that nothing was paid, credited, matched or declared on, so that an import can
/// bring the right one. It posted nothing: the books and the returns stay. An invoice gives up its number; the sealed row
/// is kept, as a deleted purchase's is.
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CorrectIn>,
) -> AppResult<StatusCode> {
    let reason = reason(&ctx, &req)?;
    let shown = v::version(&req.updated_at)?;
    let used = || {
        AppError::conflict(
            "opening_in_use",
            "A payment, a credit note, a bank match, a write-off or a VAT return counts on this document: undo that first",
        )
    };
    let not_opening =
        || AppError::conflict("not_opening", "This document was not brought over with the opening balances");
    // Exclusive, as an import: a payment or a credit note waits and finds the document gone.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let sale = match invoices::load_in(&mut tx, &ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => None,
        s => Some(s?),
    };
    let bill = if sale.is_none() { Some(expenses::load_locked(&mut tx, &ctx, id, false).await?) } else { None };
    let imported = sale.as_ref().map_or_else(|| bill.as_ref().and_then(|b| b.imported), |s| s.imported);
    let cutover = imported.ok_or_else(not_opening)?;
    let version = sale.as_ref().map(|s| s.updated_at).or(bill.as_ref().map(|b| b.updated_at));
    if shown.is_some_and(|shown| Some(shown) != version) {
        return Err(crate::agent::changed());
    }
    if let Some(s) = &sale {
        let d = &s.doc;
        let settled = d.payments.iter().any(|p| after_day(&p.date, cutover));
        let asked = d.online_payment.as_ref().is_some_and(|p| p.active) || !d.online_refunds.is_empty();
        let collected: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dd_collections WHERE invoice_id = $1 AND status NOT IN ('rejected', 'cancelled'))",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let noted = invoices::load_kinds(&mut *tx, &ctx, false).await?.iter().any(|n| {
            invoices::credits::references(n).contains(&id)
                || n.doc.input.debit_note.as_ref().and_then(|r| r.original_invoice_id) == Some(id)
        });
        if settled || asked || collected || noted || !d.write_offs.is_empty() {
            return Err(used());
        }
    }
    if let Some(b) = &bill {
        let d = &b.data;
        let given_back = expenses::vat_change_dates(d, cutover);
        if !d.paid().is_empty()
            || d.has_application()
            || d.bad_debt_notice.is_some()
            || crate::bank::linked_expenses(&st, &ctx).await?.contains(&id)
            || filings::in_vat_return(&st.db, ctx.id, &given_back).await?
        {
            return Err(used());
        }
        expenses::lock_unbatched(&mut tx, &ctx, &[id]).await?;
        filings::ensure_unlocked_all(&st.db, ctx.id, given_back).await?;
    }
    // Where an import could no longer bring the right one, this one stays.
    ensure_nothing_before(&st, &ctx, cutover).await?;
    if let Some(b) = &bill {
        expenses::trash_in(&st, &mut tx, &ctx, b).await?;
    } else {
        sqlx::query(
            "UPDATE invoices SET number = NULL, deleted_at = now(), deleted_by = $3 WHERE id = $1 AND company_id = $2",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE shares SET revoked_at = now() WHERE company_id = $1 AND doc_id = $2 AND revoked_at IS NULL",
        )
        .bind(ctx.id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    // A move run again brings it too.
    sqlx::query("DELETE FROM migration_records WHERE company_id = $1 AND target = $2")
        .bind(ctx.id)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
    let kind = sale.as_ref().map_or("expense", |s| s.kind.as_str());
    ctx.audit_tx(&mut tx, "opening_items.deleted", json!({ "id": id, "kind": kind, "reason": reason })).await?;
    tx.commit().await?;
    if let Some(customer) = sale.and_then(|s| s.doc.input.customer_id) {
        crate::portal::touch(&st, &ctx, Some(customer)).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Corrects a cut-over typed wrong while no return is approved or filed and no books are closed on or after it: the
/// documents brought over, what was settled on them before, and the opening journals (a reversal on the wrong day, a copy
/// on the right one) move to the right day with their amounts.
async fn change_cutover(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CorrectIn>,
) -> AppResult<Json<Value>> {
    let reason = reason(&ctx, &req)?;
    let to = v::parse_date(&req.cutover).ok_or_else(|| AppError::field("cutover", "invalid_date"))?;
    if to > invoices::today() {
        return Err(AppError::field("cutover", "in_future"));
    }
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let from: Option<Date> = sqlx::query_scalar(
        "SELECT min(day) FROM ( \
           SELECT to_date(source_id, 'YYYY-MM-DD') AS day FROM migration_records WHERE company_id = $1 AND kind = 'opening' \
           UNION ALL SELECT imported_cutover FROM invoices WHERE company_id = $1 AND deleted_at IS NULL \
           UNION ALL SELECT imported_cutover FROM expenses WHERE company_id = $1 AND deleted_at IS NULL) days",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let from = from.ok_or_else(|| {
        AppError::conflict("not_opening", "Nothing was brought over at a cut-over yet: import with the right date")
    })?;
    if from == to {
        return Err(AppError::field("cutover", "invalid"));
    }
    let first = from.min(to);
    let counted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filings WHERE company_id = $1 AND kind IN ('vat', 'ct') AND period_end >= $2 \
             AND status IN ('approved', 'submitted', 'filed')) \
         OR EXISTS (SELECT 1 FROM vat_group_periods WHERE company_id = $1 AND period_end >= $2)",
    )
    .bind(ctx.id)
    .bind(first)
    .fetch_one(&mut *tx)
    .await?;
    if counted {
        return Err(AppError::conflict(
            "cutover_declared",
            "A return approved or filed since counts on this cut-over: it stays",
        ));
    }
    if filings::books_closed_until(&mut *tx, ctx.id).await?.is_some_and(|c| c >= first) {
        return Err(AppError::conflict("period_locked", "The books are closed over this cut-over"));
    }
    filings::ensure_ct_open(&st, &ctx, &[(from, from), (to, to)]).await?;
    ensure_nothing_before(&st, &ctx, to).await?;

    let mut sales = invoices::load_all(&st, &ctx).await?;
    sales.retain(|s| s.imported.is_some());
    let bills: Vec<StoredExpense> =
        expenses::load_range_all(&st, &ctx, None, None).await?.into_iter().filter(|x| x.imported.is_some()).collect();
    // On or before the new day: each document; after it: all that happened to it here.
    let after = |day: &str| after_day(day, to);
    let mut wrong: Vec<&str> = Vec::new();
    for s in &sales {
        let later = s.doc.payments.iter().filter(|p| after_day(&p.date, from)).any(|p| !after(&p.date));
        if after(&s.doc.input.issue_date) || later || s.doc.write_offs.iter().any(|w| !after(&w.date)) {
            wrong.push(s.number.as_deref().unwrap_or_default());
        }
    }
    for b in &bills {
        // A supplier's notice is of a day after the cut-over: the input tax it takes back is in the return of its own day.
        let written_off = b.data.bad_debt_notice.as_ref().is_some_and(|n| !after(&n.date));
        if after(&b.data.date) || written_off || b.data.paid().iter().any(|p| !after(&p.date)) {
            wrong.push(b.data.document_number.as_deref().unwrap_or(&b.data.supplier_name));
        }
    }
    if !wrong.is_empty() {
        wrong.truncate(20);
        return Err(AppError::conflict(
            "cutover_documents",
            format!("Dated after the new cut-over, or paid or written off on or before it: {}", wrong.join(", ")),
        ));
    }
    let documents = sales.len() + bills.len();
    for s in &mut sales {
        let settled = s.doc.payments.iter_mut().filter(|p| !after_day(&p.date, from));
        let mut moved = settled.map(|p| p.date = to.to_string()).count() > 0;
        if s.doc.input.notes.as_deref() == Some(&format!("Open at the cut-over {from}")) {
            s.doc.input.notes = Some(format!("Open at the cut-over {to}"));
            moved = true;
        }
        if moved {
            invoices::save_in(&mut tx, &ctx, &mut [s]).await?;
        }
    }
    for sql in [
        "UPDATE invoices SET imported_cutover = $2, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE company_id = $1 AND imported_cutover IS NOT NULL",
        "UPDATE expenses SET imported_cutover = $2, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE company_id = $1 AND imported_cutover IS NOT NULL",
        "UPDATE migration_records SET source_id = to_char($2::date, 'YYYY-MM-DD') WHERE company_id = $1 AND kind = 'opening'",
    ] {
        sqlx::query(sql).bind(ctx.id).bind(to).execute(&mut *tx).await?;
    }
    let journals = ledger::move_openings(&st, &mut tx, &ctx, from, to).await?;
    ctx.audit_tx(
        &mut tx,
        "opening_items.cutover_changed",
        json!({ "from": from.to_string(), "to": to.to_string(), "documents": documents, "journals": journals,
                "reason": reason }),
    )
    .await?;
    tx.commit().await?;
    for c in sales.iter().filter_map(|s| s.doc.input.customer_id).collect::<HashSet<_>>() {
        crate::portal::touch(&st, &ctx, Some(c)).await;
    }
    Ok(Json(json!({ "cutover": to.to_string(), "documents": documents, "journals": journals })))
}

/// Whether `day`, as a document states it, is after `cutover`.
fn after_day(day: &str, cutover: Date) -> bool {
    v::parse_date(day).is_none_or(|d| d > cutover)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/opening-items/{id}/delete", post(remove))
        .route("/api/companies/{cid}/opening-items/cutover", post(change_cutover))
        .route("/api/companies/{cid}/invoices/{id}/opening-vat", post(invoice_vat))
        .route("/api/companies/{cid}/expenses/{id}/opening-vat", post(expense_vat))
        .route("/api/companies/{cid}/opening-items/preview", post(preview))
        .route("/api/companies/{cid}/opening-items/import", post(import))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn row(number: &str, date: &str, open: &str) -> Row {
        Row {
            number: number.into(),
            date: date.into(),
            contact: "Oasis".into(),
            open: open.parse().unwrap(),
            ..Default::default()
        }
    }

    #[test]
    fn rows_are_checked_one_by_one() {
        let cut = date!(2026 - 12 - 31);
        let mut usd = row("INV-2", "2026-12-01", "100");
        (usd.currency, usd.rate, usd.credit) = (Some("usd".into()), Some("3.6725".parse().unwrap()), true);
        let mut e = Errors::default();
        let ok = clean(cut, "invoices", Some("none"), &[row("INV-1", "2026-12-31", "1050.00"), usd], &mut e);
        assert!(e.finish().is_ok());
        assert_eq!(
            (ok[1].currency.as_str(), ok[1].aed()),
            ("USD", "-367.25".parse().unwrap()),
            "a credit note lowers it"
        );
        let mut no_rate = row("X-1", "2026-12-01", "10");
        no_rate.currency = Some("EUR".into());
        let mut low_total = row("X-2", "2026-12-01", "10");
        low_total.total = Some("9.99".parse().unwrap());
        let bad = [
            row("A-1", "2027-01-01", "10"),
            row("A-2", "2026-12-01", "0"),
            row("A-3", "2026-12-01", "1.005"),
            no_rate,
            low_total,
            row("A-6", "2026-12-01", "10"),
            row("A-6", "2026-12-02", "10"),
        ];
        let mut e = Errors::default();
        assert_eq!(clean(cut, "invoices", Some("none"), &bad, &mut e).len(), 1, "only the first A-6 is clean");
        let fields = match e.finish() {
            Err(AppError::Validation(f)) => f,
            other => panic!("{other:?}"),
        };
        let has = |f: &str, c: &str| fields.iter().any(|(k, v)| k == f && *v == c);
        assert!(
            has("rows.0.date", "after_cutover")
                && has("rows.1.open", "out_of_range")
                && has("rows.2.open", "out_of_range")
        );
        assert!(
            has("rows.3.rate", "required") && has("rows.4.total", "out_of_range") && has("rows.6.number", "duplicate")
        );
        // Bills of two suppliers may share a number.
        let mut other = row("B-1", "2026-12-01", "5");
        other.contact = "Gulf Paper".into();
        let mut e = Errors::default();
        assert_eq!(clean(cut, "bills", Some("none"), &[row("B-1", "2026-12-01", "5"), other], &mut e).len(), 2);
    }

    #[test]
    fn a_total_is_split_by_the_vat_in_it() {
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        // 1,050 with 50: 1,000 at 5%. 1,000 with 20: 400 at 5% and 580 without VAT.
        assert_eq!(taxed(d("1050"), d("50")), Some((d("1000"), d("0"))));
        assert_eq!(taxed(d("1000"), d("20")), Some((d("400"), d("580"))));
        assert_eq!(taxed(d("1050"), d("0")), Some((d("0"), d("1050"))));
        // Three lines of 10.50, each with its 0.525 rounded to 0.53: 1.59 stated, 5% of the net is 1.58.
        assert_eq!(taxed(d("33.09"), d("1.59")), Some((d("31.51"), d("0"))));
        assert_eq!(taxed(d("1050"), d("60")), None, "more than 5%");
        assert_eq!(taxed(d("0.05"), d("0.05")), None);
        // 20 lines of 1,000.10, each with 50.005 rounded to 50.01: 1,000.20 stated, 5% of 20,002 is 1,000.10.
        assert_eq!(taxed(d("21002.20"), d("1000.20")), Some((d("20002.09"), d("0.01"))));
        assert_eq!(
            (most_vat(d("21002.20")), most_vat(d("1050")), most_vat(d("0.05"))),
            (d("1000.10"), d("50"), d("0"))
        );
        // Every total with 5% in it adds up, and its VAT is within a fils of 5/105.
        for total in (1..=30_000).map(|c| Decimal::new(c, 2)) {
            let vat = round2(total * d("5") / d("105"));
            let (net, rest) = taxed(total, vat).unwrap();
            let own = round2(net * d("0.05"));
            assert_eq!(net + own + rest, total);
            assert!(
                (own - vat).abs() <= d("0.01") && rest <= d("0.01") || vat.is_zero(),
                "{total}: {net} {own} {rest}"
            );
        }
    }

    #[test]
    fn the_vat_a_bill_already_gave_back_is_part_of_what_is_open() {
        let cut = date!(2026 - 12 - 31);
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        // 50 in the 1,050, half of it open: at most 25.
        let mut r = Row { total: Some(d("1050")), vat_taken_back: Some(d("25")), ..row("B-1", "2026-01-10", "525") };
        let taken = |r: &Row, kind: &str| {
            let mut e = Errors::default();
            let ok = clean(cut, kind, Some("included"), std::slice::from_ref(r), &mut e);
            e.finish().ok().map(|()| ok[0].taken_back)
        };
        assert_eq!(taken(&r, "bills"), Some(Some(d("25"))));
        assert_eq!(taken(&r, "invoices"), Some(None), "a supplier's bill only");
        for bad in ["25.01", "-1", "1.005"] {
            r.vat_taken_back = Some(d(bad));
            assert_eq!(taken(&r, "bills"), None, "{bad}");
        }
    }

    #[test]
    fn the_vat_of_rows_without_it_is_never_guessed() {
        let cut = date!(2026 - 12 - 31);
        let mut given = row("A-1", "2026-12-01", "1050");
        given.vat = Some("20".parse().unwrap());
        let rows = [given.clone(), row("A-2", "2026-12-01", "1050")];
        let mut e = Errors::default();
        clean(cut, "invoices", None, &rows, &mut e);
        let fields = |e: Errors| match e.finish() {
            Err(AppError::Validation(f)) => f.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        assert_eq!(fields(e), ["vat=required"]);
        let mut e = Errors::default();
        let ok = clean(cut, "invoices", Some("included"), &rows, &mut e);
        assert!(e.finish().is_ok());
        assert_eq!(ok.iter().map(|r| r.vat.to_string()).collect::<Vec<_>>(), ["20.00", "50.00"]);
        given.vat = Some("50.01".parse().unwrap());
        (given.open, given.total) = ("500".parse().unwrap(), Some("1000".parse().unwrap()));
        let mut e = Errors::default();
        clean(cut, "invoices", None, &[given], &mut e);
        assert_eq!(fields(e), ["rows.0.vat=out_of_range"]);
    }
}
