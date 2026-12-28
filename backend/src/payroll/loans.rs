//! Employee loans and salary advances (docs/PAYROLL.md "Loans and advances"): what the company lent, paid out of
//! a cash or bank account into 1460, and recovered through payroll in instalments with the worker's written consent
//! and without interest (Federal Decree-Law No. 33 of 2021, Art. 25(1)(a)); what is left at the end of service comes
//! off the final settlement (Art. 51(7)). The balance is never stored: it is the amount less the instalments of
//! approved and paid runs.
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use uuid::Uuid;

use super::{Deduction, Roles, Run, month_key, parse_month};
use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{PostLine, Posting};
use crate::validate::{self as v, Edit, Errors, Input};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct LoanData {
    /// `loan` or `advance` (a salary advance).
    pub kind: String,
    pub date: String,
    pub amount: Decimal,
    /// The cash or bank account it was paid from.
    pub paid_from: String,
    /// The monthly instalment.
    pub instalment: Decimal,
    /// The first salary month it is recovered from (`YYYY-MM`).
    pub start_month: String,
    /// The worker's signed consent, a file in Files: nothing is deducted without it.
    pub consent_file: Option<Uuid>,
    pub note: Option<String>,
}

impl LoanData {
    /// A final settlement can recover the outstanding balance before the first scheduled instalment
    /// (Art. 51(7)), but never before the money was lent.
    pub(super) fn recoverable(&self, on: Date, settlement: bool) -> bool {
        v::parse_date(&self.date).is_some_and(|lent| lent <= on)
            && (settlement || parse_month(&self.start_month).is_some_and(|start| start <= on))
    }
}

pub struct Loan {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub data: LoanData,
    pub updated_at: time::OffsetDateTime,
}

pub async fn load(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>) -> AppResult<Vec<Loan>> {
    let rows = sqlx::query(
        "SELECT id, employee_id, data, updated_at FROM employee_loans WHERE company_id = $1 AND ($2::uuid IS NULL OR employee_id = $2) \
         ORDER BY created_at",
    )
    .bind(ctx.id)
    .bind(employee)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let data = open_doc(&ctx.dek, "employee_loans", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok(Loan { id, employee_id: r.get("employee_id"), data, updated_at: r.get("updated_at") })
        })
        .collect()
}

/// The instalments of `loan` in `runs` (`drafts`: draft runs too), as (run, amount).
fn instalments(runs: &[Run], loan: Uuid, drafts: bool) -> impl Iterator<Item = (&Run, Decimal)> {
    runs.iter().filter(move |r| drafts || r.status != "draft").flat_map(move |r| {
        r.data
            .lines
            .iter()
            .flat_map(|l| &l.deduction_items)
            .filter(move |d| d.loan_id == Some(loan))
            .map(move |d| (r, d.amount))
    })
}

/// What is left of a loan after the instalments of approved and paid runs.
pub fn balance(loan: &Loan, runs: &[Run]) -> Decimal {
    loan.data.amount - instalments(runs, loan.id, false).map(|(_, a)| a).sum::<Decimal>()
}

/// The instalments a new run for `month` suggests for an employee: each consented loan due by then, up to what
/// other runs, drafts included, have not taken yet.
pub fn due(loans: &[Loan], runs: &[Run], employee: Uuid, month: Date) -> Vec<Deduction> {
    loans
        .iter()
        .filter(|l| l.employee_id == employee && l.data.consent_file.is_some())
        .filter(|l| l.data.recoverable(super::month_bounds(month).1, false))
        .filter_map(|l| {
            let left = l.data.amount - instalments(runs, l.id, true).map(|(_, a)| a).sum::<Decimal>();
            let amount = round2(l.data.instalment.min(left));
            (amount > Decimal::ZERO).then(|| Deduction {
                kind: l.data.kind.clone(),
                amount,
                loan_id: Some(l.id),
                note: None,
            })
        })
        .collect()
}

/// Every outstanding loan of a leaver, in full: those the final settlement deducts (`consented`), or those without the
/// signed consent, which it names only.
pub fn outstanding(loans: &[Loan], runs: &[Run], employee: Uuid, last: Date, consented: bool) -> Vec<Deduction> {
    loans
        .iter()
        .filter(|l| l.employee_id == employee && l.data.consent_file.is_some() == consented)
        .filter(|l| l.data.recoverable(last, true))
        .filter_map(|l| {
            let left = round2(balance(l, runs));
            (left > Decimal::ZERO).then(|| Deduction {
                kind: l.data.kind.clone(),
                amount: left,
                loan_id: Some(l.id),
                note: None,
            })
        })
        .collect()
}

/// The first day the run can be paid on: the last of the days the loans it recovers were lent; none: any day.
pub(super) async fn payable_from(st: &AppState, ctx: &CompanyCtx, run: &Run) -> AppResult<Option<Date>> {
    let ids: std::collections::HashSet<_> =
        run.data.lines.iter().flat_map(|l| &l.deduction_items).filter_map(|d| d.loan_id).collect();
    if ids.is_empty() {
        return Ok(None);
    }
    let loans = load(st, ctx, None).await?;
    Ok(loans.iter().filter(|l| ids.contains(&l.id)).filter_map(|l| v::parse_date(&l.data.date)).max())
}

/// Cash-basis recoveries are dated on the payment, which can precede the month-end posting.
pub(super) async fn check_payment(st: &AppState, ctx: &CompanyCtx, run: &Run, date: Date) -> AppResult<()> {
    if payable_from(st, ctx, run).await?.is_some_and(|lent| date < lent) {
        return Err(AppError::field("date", "before_loan"));
    }
    Ok(())
}

/// A run's instalments recover loans of their employee that have the worker's consent, never more than is left.
pub fn check(loans: &[Loan], runs: &[Run], run: &Run, e: &mut Errors) {
    for (i, line) in run.data.lines.iter().enumerate() {
        for (k, d) in line.deduction_items.iter().enumerate().filter(|(_, d)| d.loan_id.is_some()) {
            let field = |f: &str| format!("lines.{i}.deduction_items.{k}.{f}");
            let Some(loan) = loans.iter().find(|l| Some(l.id) == d.loan_id && l.employee_id == line.employee_id) else {
                e.add(field("loan_id"), "not_found");
                continue;
            };
            if loan.data.consent_file.is_none() {
                e.add(field("loan_id"), "consent_required");
            } else if !loan.data.recoverable(run.booked_on(), run.data.settlement.is_some()) {
                e.add(field("loan_id"), "not_due");
            }
            let others: Decimal =
                instalments(runs, loan.id, false).filter(|(r, _)| r.id != run.id).map(|(_, a)| a).sum();
            let mine: Decimal = run
                .data
                .lines
                .iter()
                .flat_map(|l| &l.deduction_items)
                .filter(|x| x.loan_id == d.loan_id)
                .map(|x| x.amount)
                .sum();
            if others + mine > loan.data.amount {
                e.add(field("amount"), "exceeds_balance");
            }
        }
    }
}

/// The money lent: Dr 1460 Employee advances and loans, Cr the account it was paid from, on its date (both bases).
pub(super) fn postings(loans: &[Loan], roles: &Roles) -> Vec<Posting> {
    loans
        .iter()
        .filter_map(|l| {
            Some(Posting {
                date: v::parse_date(&l.data.date)?,
                source: "payroll",
                source_id: Some(l.id),
                reference: if l.data.kind == "advance" { "Salary advance" } else { "Employee loan" }.into(),
                memo: "Paid to the employee".into(),
                lines: vec![
                    PostLine::debit(&roles.advances, l.data.amount),
                    PostLine::credit(&l.data.paid_from, l.data.amount),
                ],
            })
        })
        .collect()
}

fn to_json(l: &Loan, runs: &[Run], name: Option<&str>) -> Value {
    let recoveries: Vec<Value> = instalments(runs, l.id, true)
        .map(|(r, amount)| json!({ "run_id": r.id, "month": month_key(r.month), "kind": r.kind, "status": r.status, "amount": amount }))
        .collect();
    let mut o = serde_json::to_value(&l.data).expect("serialises");
    let left = round2(balance(l, runs));
    o["id"] = json!(l.id);
    o["updated_at"] = json!(crate::rfc3339(l.updated_at));
    o["employee_id"] = json!(l.employee_id);
    o["employee_name"] = json!(name);
    o["recovered"] = json!(round2(l.data.amount - left));
    o["balance"] = json!(left);
    o["recoveries"] = json!(recoveries);
    o
}

// ---------------------------------------------------------------------------
// Routes (owners and admins, like all of payroll)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    use axum::routing::get;
    Router::new()
        .route("/api/companies/{cid}/payroll/loans", get(list).post(create))
        .route("/api/companies/{cid}/payroll/loans/{id}", get(read).put(update).delete(remove))
}

#[derive(Deserialize)]
struct ListQuery {
    employee_id: Option<Uuid>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    let (runs, employees) = (super::load_runs(&st, &ctx).await?, super::load_employees(&st, &ctx).await?);
    let name = |id: Uuid| employees.iter().find(|e| e.id == id).map(|e| e.data.name.as_str());
    Ok(Json(load(&st, &ctx, q.employee_id).await?.iter().map(|l| to_json(l, &runs, name(l.employee_id))).collect()))
}

async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Loan> {
    let r = sqlx::query("SELECT employee_id, data, updated_at FROM employee_loans WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let data = open_doc(&ctx.dek, "employee_loans", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    Ok(Loan { id, employee_id: r.get("employee_id"), data, updated_at: r.get("updated_at") })
}

/// Holds a loan until the transaction ends, as an approval taking its instalments does (`approve_run`).
async fn lock(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    sqlx::query("SELECT 1 FROM employee_loans WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(())
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let loan = load_one(&st, &ctx, id).await?;
    let name = super::load_employee(&st, &ctx, loan.employee_id).await?.data.name;
    Ok(Json(to_json(&loan, &super::load_runs(&st, &ctx).await?, Some(&name))))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LoanIn {
    employee_id: Option<Uuid>,
    #[serde(flatten)]
    data: LoanData,
}

/// Checks a loan; `None` for `paid_from`: the payroll payment account. `old`: the loan an edit changes.
async fn checked(st: &AppState, ctx: &CompanyCtx, d: &mut LoanData, old: Option<&LoanData>) -> AppResult<()> {
    if d.paid_from.is_empty() {
        let s = super::load_settings(st, ctx).await?;
        d.paid_from = s.payment_account.unwrap_or_else(|| crate::ledger::acct::BANK.into());
    }
    let mut e = Errors::default();
    if !["loan", "advance"].contains(&d.kind.as_str()) {
        e.add("kind", "invalid");
    }
    let date = v::parse_date(&d.date);
    if date.is_none() {
        e.add("date", if d.date.is_empty() { "required" } else { "invalid_date" });
    }
    let max = Decimal::from(10_000_000);
    e.decimal("amount", d.amount, Decimal::new(1, 2), max, 2);
    e.decimal("instalment", d.instalment, Decimal::new(1, 2), d.amount.max(Decimal::new(1, 2)), 2);
    match (parse_month(&d.start_month), date) {
        (None, _) => e.add("start_month", if d.start_month.is_empty() { "required" } else { "invalid" }),
        (Some(s), Some(date)) if s < super::month_bounds(date).0 => e.add("start_month", "before_loan"),
        _ => {}
    }
    e.opt_text("note", &d.note, 500);
    // Money lent leaves the cash or a bank account (10xx) of the chart.
    let ledger = crate::ledger::settings(st, ctx).await?;
    let chart = crate::ledger::full_chart(st, ctx, &ledger).await?;
    if !d.paid_from.starts_with("10") || !chart.iter().any(|a| a.code == d.paid_from) {
        e.add("paid_from", "invalid");
    }
    for f in v::new_refs(d.consent_file, old.and_then(|o| o.consent_file)) {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM files WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL)",
        )
        .bind(f)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
        if !live {
            e.add("consent_file", "not_found");
        }
    }
    e.finish()?;
    // Lent into 1460, which needs a code of its own (`ledger::role_code`).
    crate::ledger::role_code_for(&ledger.accounts, crate::ledger::acct::EMPLOYEE_ADVANCES).map(drop)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut req): Input<LoanIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let employee = req.employee_id.ok_or_else(|| AppError::field("employee_id", "required"))?;
    checked(&st, &ctx, &mut req.data, None).await?;
    crate::filings::ensure_books_open(&st.db, ctx.id, [v::parse_date(&req.data.date).expect("checked")]).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    super::keep_employees(&mut tx, &ctx, &[employee]).await?;
    sqlx::query("INSERT INTO employee_loans (id, company_id, employee_id, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(employee)
        .bind(seal_doc(&ctx.dek, "employee_loans", id, &req.data))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "payroll.loan_created", json!({ "loan_id": id, "employee_id": employee })).await?;
    tx.commit().await?;
    let loan = load_one(&st, &ctx, id).await?;
    let name = super::load_employee(&st, &ctx, employee).await?.data.name;
    Ok((StatusCode::CREATED, Json(to_json(&loan, &super::load_runs(&st, &ctx).await?, Some(&name)))).into_response())
}

/// A loan an approved or paid run took instalments of keeps its terms (409 `loan_recovered`); its consent and
/// note stay editable.
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut req, seen): Edit<LoanIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let old = load_one(&st, &ctx, id).await?;
    checked(&st, &ctx, &mut req.data, Some(&old.data)).await?;
    let mut tx = ctx.begin(&st.db).await?;
    // An approval taking instalments holds the loan (`approve_run`): wait for it, then see them.
    lock(&mut tx, &ctx, id).await?;
    let (old, runs) = (load_one(&st, &ctx, id).await?, super::load_runs(&st, &ctx).await?);
    v::check_seen(seen, old.updated_at)?;
    let terms = |d: &LoanData| {
        (d.kind.clone(), d.date.clone(), d.amount, d.paid_from.clone(), d.instalment, d.start_month.clone())
    };
    if terms(&old.data) != terms(&req.data) {
        if instalments(&runs, id, false).next().is_some() {
            return Err(AppError::conflict(
                "loan_recovered",
                "Instalments of this loan are in approved pay runs: its terms stay",
            ));
        }
        let dates: Vec<Date> = [&old.data.date, &req.data.date].into_iter().filter_map(|d| v::parse_date(d)).collect();
        crate::filings::ensure_books_open(&st.db, ctx.id, dates).await?;
    }
    sqlx::query("UPDATE employee_loans SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "employee_loans", id, &req.data))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "payroll.loan_updated", json!({ "loan_id": id, "employee_id": old.employee_id })).await?;
    tx.commit().await?;
    let name = super::load_employee(&st, &ctx, old.employee_id).await?.data.name;
    Ok(Json(to_json(&load_one(&st, &ctx, id).await?, &runs, Some(&name))))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let old = load_one(&st, &ctx, id).await?;
    if let Some(d) = v::parse_date(&old.data.date) {
        crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    lock(&mut tx, &ctx, id).await?;
    if instalments(&super::load_runs(&st, &ctx).await?, id, true).next().is_some() {
        return Err(AppError::conflict("loan_in_run", "Pay runs take instalments of this loan: take them out first"));
    }
    sqlx::query("DELETE FROM employee_loans WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "payroll.loan_deleted", json!({ "loan_id": id, "employee_id": old.employee_id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::{RunData, RunLine};
    use time::macros::date;

    fn run(month: Date, status: &str, items: Vec<Deduction>) -> Run {
        Run {
            id: Uuid::now_v7(),
            month,
            status: status.into(),
            kind: "regular".into(),
            data: RunData {
                lines: vec![RunLine { deduction_items: items, ..Default::default() }],
                ..Default::default()
            },
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn instalments_suggested_balance_and_limits() {
        let employee = Uuid::nil();
        let data = LoanData {
            kind: "advance".into(),
            date: "2026-09-20".into(),
            amount: Decimal::from(3_000),
            instalment: Decimal::from(1_000),
            start_month: "2026-10".into(),
            consent_file: Some(Uuid::now_v7()),
            ..Default::default()
        };
        let id = Uuid::now_v7();
        let take = |amount: i64| Deduction {
            kind: "advance".into(),
            amount: Decimal::from(amount),
            loan_id: Some(id),
            note: None,
        };
        let loans = [Loan { id, employee_id: employee, data, updated_at: time::OffsetDateTime::UNIX_EPOCH }];
        // Nothing before the start month; then the instalment.
        assert!(due(&loans, &[], employee, date!(2026 - 09 - 01)).is_empty());
        assert_eq!(due(&loans, &[], employee, date!(2026 - 10 - 01))[0].amount, Decimal::from(1_000));
        // October approved, November skipped (draft without it), December still owes two instalments' worth.
        let runs =
            [run(date!(2026 - 10 - 01), "approved", vec![take(1_000)]), run(date!(2026 - 11 - 01), "draft", vec![])];
        assert_eq!(balance(&loans[0], &runs), Decimal::from(2_000));
        assert_eq!(due(&loans, &runs, employee, date!(2026 - 12 - 01))[0].loan_id, Some(id));
        // The last instalment takes only what is left; nothing once repaid.
        let runs = [
            run(date!(2026 - 10 - 01), "paid", vec![take(1_000)]),
            run(date!(2026 - 11 - 01), "approved", vec![take(1_500)]),
        ];
        assert_eq!(due(&loans, &runs, employee, date!(2026 - 12 - 01))[0].amount, Decimal::from(500));
        assert_eq!(
            outstanding(&loans, &runs, employee, date!(2026 - 12 - 31), true)[0].amount,
            Decimal::new(50_000, 2)
        );
        assert!(outstanding(&loans, &[], employee, date!(2026 - 09 - 19), true).is_empty());
        assert_eq!(outstanding(&loans, &[], employee, date!(2026 - 09 - 20), true)[0].amount, Decimal::from(3000));
        let mut early = Errors::default();
        check(&loans, &[], &run(date!(2026 - 09 - 01), "draft", vec![take(100)]), &mut early);
        assert_eq!(early.0[0].1, "not_due");
        // More than is left is refused at approval.
        let mut e = Errors::default();
        check(&loans, &runs, &run(date!(2026 - 12 - 01), "draft", vec![take(501)]), &mut e);
        assert_eq!(e.0, vec![("lines.0.deduction_items.0.amount".to_string(), "exceeds_balance")]);
        // Without the worker's written consent nothing is suggested, and nothing is deducted.
        let mut loans = loans;
        loans[0].data.consent_file = None;
        assert!(due(&loans, &[], employee, date!(2026 - 12 - 01)).is_empty());
        assert!(outstanding(&loans, &[], employee, date!(2026 - 12 - 31), true).is_empty());
        assert_eq!(outstanding(&loans, &runs, employee, date!(2026 - 12 - 31), false)[0].amount, Decimal::from(500));
        let mut e = Errors::default();
        check(&loans, &[], &run(date!(2026 - 12 - 01), "draft", vec![take(100)]), &mut e);
        assert_eq!(e.0, vec![("lines.0.deduction_items.0.loan_id".to_string(), "consent_required")]);
    }
}
