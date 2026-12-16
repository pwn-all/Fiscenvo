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

use std::collections::{HashMap, HashSet};

use axum::extract::State;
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
use crate::expenses::ExpenseData;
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
    /// A credit note (a customer's) or a supplier credit note.
    pub credit: bool,
}

#[derive(Deserialize, Default, Debug)]
#[serde(default)]
pub struct ImportIn {
    pub cutover: String,
    /// "invoices" or "bills".
    pub kind: String,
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
    pub credit: bool,
}

impl Clean {
    /// What it adds to receivables (invoices) or payables (bills) in AED: credit notes lower it.
    pub fn aed(&self) -> Decimal {
        let x = round2(self.open * self.rate);
        if self.credit { -x } else { x }
    }
}

fn money_ok(d: Decimal) -> bool {
    d.normalize().scale() <= 2 && d > Decimal::ZERO && d <= Decimal::from(1_000_000_000_000u64)
}

/// Checks the rows of one import (field errors `rows.{i}.{field}`); pure, so a spreadsheet can never put a malformed
/// document in the books.
pub fn clean(cutover: Date, kind: &str, rows: &[Row], e: &mut Errors) -> Vec<Clean> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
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
        // One document once: its number with its contact (bills of two suppliers may share a number).
        let key = if kind == "bills" { format!("{}|{}", v::fold(&contact), number) } else { number.clone() };
        if !number.is_empty() && !seen.insert(key) {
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
            UNION ALL SELECT to_char(imported_cutover, 'YYYY-MM-DD') FROM expenses WHERE company_id = $1 AND imported_cutover IS NOT NULL \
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

/// Why open items cannot come in at `cutover` (`409`), checked again inside the import.
async fn refused(st: &AppState, ctx: &CompanyCtx, cutover: Date) -> AppResult<()> {
    if cutover > invoices::today() {
        return Err(AppError::field("cutover", "in_future"));
    }
    if let Some(reason) = cutover_conflict(&st.db, ctx, cutover, false).await? {
        return Err(AppError::conflict("cutover_fixed", reason));
    }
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
    let rows = cutover.map(|c| clean(c, &req.kind, &req.rows, &mut e)).unwrap_or_default();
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
    let mut p =
        Plan { cutover, customers: Vec::new(), invoices: Vec::new(), expenses: Vec::new(), report: Value::Null };
    // What the open items already here and the rows to bring in add to the control account, in AED.
    let (mut already, mut brought, mut new) = (0usize, round2(Decimal::ZERO), round2(Decimal::ZERO));
    let mut problems = Errors::default();
    if bills {
        let existing: Vec<expenses::StoredExpense> =
            expenses::load_range_all(st, ctx, None, None).await?.into_iter().filter(|x| x.imported.is_some()).collect();
        let profiles = suppliers::load_all(st, ctx).await?;
        for x in &existing {
            // At the cut-over, as the opening journal holds it: later payments do not change it.
            brought += round2(crate::statements::purchase_open(x, cutover) * x.data.fx());
        }
        for (i, r) in rows.iter().enumerate() {
            let same = |x: &&expenses::StoredExpense| {
                x.data.document_number.as_deref() == Some(r.number.as_str())
                    && suppliers::same(
                        x.data.supplier_trn.as_deref(),
                        &x.data.supplier_name,
                        r.trn.as_deref(),
                        &r.contact,
                    )
            };
            if existing.iter().any(|x| same(&x)) {
                already += 1;
                continue;
            }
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
            d.normalize();
            suppliers::link_to(&profiles, &mut d)?;
            if d.validate().is_err() {
                problems.add(format!("rows.{i}.number"), "invalid");
                continue;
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
        let mut index = io::CustomerIndex::new(&existing);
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
            let customer = match index.find(&c) {
                Some(id) => id,
                None => {
                    let id = Uuid::now_v7();
                    index.add(&c, id);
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
            let mut doc = InvoiceDoc {
                input: InvoiceInput {
                    kind: kind.into(),
                    customer_id: Some(customer),
                    issue_date: r.date.to_string(),
                    due_date: r.due.filter(|_| !r.credit).map(|d| d.to_string()),
                    currency: r.currency.clone(),
                    exchange_rate: (r.currency != "AED").then_some(r.rate),
                    notes: Some(format!("Open at the cut-over {cutover}")),
                    lines: vec![Line {
                        description: format!(
                            "Opening balance: {} {}",
                            if r.credit { "credit note" } else { "invoice" },
                            r.number
                        ),
                        item_type: "S".into(),
                        quantity: Decimal::ONE,
                        unit_code: "C62".into(),
                        unit_price: r.total,
                        tax_category: "O".into(),
                        ..Default::default()
                    }],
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
        "amount": new, "checks": { "account": account, "journal": control, "documents": documents,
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
    let profile = ctx.profile(&st.db).await?;
    io::insert_customers(&st, &ctx, &p.customers, &mut tx).await?;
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
    // Our numbering continues past imported numbers that share our prefixes.
    let numbers = |k: &str| p.invoices.iter().filter(|x| x.1 == k).map(|x| x.2.as_str()).collect::<Vec<_>>();
    sqlx::query(
        "UPDATE companies SET invoice_seq = GREATEST(invoice_seq, $2), credit_note_seq = GREATEST(credit_note_seq, $3) \
         WHERE id = $1",
    )
    .bind(ctx.id)
    .bind(io::max_sequence(numbers("invoice").into_iter(), &profile.invoice_prefix))
    .bind(io::max_sequence(numbers("credit_note").into_iter(), &profile.credit_note_prefix))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "opening_items.imported",
        json!({ "kind": req.kind, "cutover": p.cutover.to_string(), "documents": p.invoices.len() + p.expenses.len(),
                "customers": p.customers.len() }),
    )
    .await;
    for c in p.invoices.iter().filter_map(|x| x.3.input.customer_id).collect::<HashSet<_>>() {
        crate::portal::touch(&st, &ctx, Some(c)).await;
    }
    Ok(Json(p.report))
}

pub fn routes() -> Router<AppState> {
    Router::new()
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
        let ok = clean(cut, "invoices", &[row("INV-1", "2026-12-31", "1050.00"), usd], &mut e);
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
        assert_eq!(clean(cut, "invoices", &bad, &mut e).len(), 1, "only the first A-6 is clean");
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
        assert_eq!(clean(cut, "bills", &[row("B-1", "2026-12-01", "5"), other], &mut e).len(), 2);
    }
}
