//! Bank reconciliation statements (B078): as at a statement date, the bank's balance against the ledger balance of the
//! account's code, with the reconciling items in between: book entries the statement does not show yet (unpresented
//! payments, outstanding receipts) and statement lines the books do not hold (unreconciled or ignored lines). Saved
//! with a zero difference it is signed off and locks the account's lines up to its date until an owner reopens it.
use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use uuid::Uuid;

use super::{AED, Tx, load_account, load_txs, openers};
use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger;
use crate::validate::{self as v, Errors, Input};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Statement {
    account: String,
    code: String,
    date: String,
    /// The first day the statement covers: the account's opening date, else its first line's; its first line's too when
    /// what the books moved before it is in the balance the statement began with. Book entries before it are in that
    /// balance.
    start: Option<String>,
    statement_balance: Decimal,
    ledger_balance: Decimal,
    /// Book entries on the account's code the statement does not show (yet): positive a receipt, negative a payment.
    outstanding: Vec<Item>,
    /// Statement lines the books do not hold: to reconcile, or ignored.
    unmatched: Vec<Item>,
    /// What the statement should show: the ledger balance, less the outstanding entries, plus the unmatched lines.
    expected: Decimal,
    difference: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reopened_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reopened_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[serde(default)]
struct Item {
    date: String,
    /// The entry's source (`ledger::Posting::source`), or the line's status.
    kind: String,
    reference: String,
    description: String,
    amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Uuid>,
}

/// `409 reconciliation_locked` when a signed-off reconciliation of the account covers `date` (B078): its lines stay as
/// they were signed off until an owner reopens it.
pub(super) async fn ensure_open(st: &AppState, ctx: &CompanyCtx, account: Uuid, date: Date) -> AppResult<()> {
    // Under the company row's shared lock: a sign-off in progress (`save`, exclusive) is waited for and then seen.
    let mut tx = ctx.begin(&st.db).await?;
    ensure_open_in(&mut tx, ctx, account, date).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn ensure_open_in(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    account: Uuid,
    date: Date,
) -> AppResult<()> {
    if locked_until(db, ctx, account).await?.is_some_and(|u| date <= u) {
        return Err(AppError::conflict(
            "reconciliation_locked",
            "A signed-off bank reconciliation covers this date: ask an owner to reopen that reconciliation \
             (Bank → the account → Reconciliation statement), then try again",
        ));
    }
    Ok(())
}

/// The last day a signed-off reconciliation of the account covers, if any.
pub(super) async fn locked_until(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    account: Uuid,
) -> AppResult<Option<Date>> {
    Ok(sqlx::query_scalar(
        "SELECT max(statement_date) FROM bank_reconciliations WHERE company_id = $1 AND account_id = $2 AND status = 'locked'",
    )
    .bind(ctx.id)
    .bind(account)
    .fetch_one(db)
    .await?)
}

/// A document a booked line stands for (`compute`).
struct Stand {
    date: Date,
    /// Its entry is dated `date` (a payment the match recorded, moved or left on its day).
    exact: bool,
    aed: Decimal,
    used: bool,
    /// The line that booked it.
    line: Uuid,
}

/// The reconciliation of account `id` as at `date` (AED accounts: the ledger is in dirhams).
async fn compute(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    date: Date,
    statement_balance: Decimal,
) -> AppResult<(Statement, String)> {
    let a = load_account(st, ctx, id).await?;
    // shortcut: AED accounts only; a foreign-currency account needs the ledger in its currency on every bank code entry.
    if a.currency != AED {
        return Err(AppError::field("account", "aed_only"));
    }
    if a.cash() {
        return Err(AppError::field("account", "cash_count")); // a float is counted, not reconciled
    }
    let lines = load_txs(st, ctx, Some(id), None).await?;
    let start = a.opening_date.as_deref().and_then(v::parse_date).or_else(|| lines.iter().map(|t| t.date).min());
    let covered = |t: &&Tx| t.date <= date && start.is_none_or(|s| t.date >= s);
    let booked: Vec<&Tx> =
        lines.iter().filter(covered).filter(|t| matches!(t.data.status(), "matched" | "categorised")).collect();
    // What the booked lines stand for: the documents they paid, each with the line's day, whether the document's entry
    // for it is dated that day (a payment a match recorded) rather than its own (an expense paid earlier), and for such
    // an entry the AED it moved. Each of those stands for one entry only: two same-day payments of one invoice with
    // one line matched leave the other outstanding.
    let mut stands: HashMap<Uuid, Vec<Stand>> = HashMap::new();
    for t in &booked {
        let stand = Stand { date: t.date, exact: false, aed: Decimal::ZERO, used: false, line: t.id };
        stands.entry(t.id).or_default().push(stand);
        for l in &t.data.links {
            let exact = matches!(l.kind.as_str(), "invoice" | "payment" | "payroll_return")
                || (l.kind == "expense" && l.settled);
            let aed = l.rate.map_or(l.amount, |r| round2(l.amount * r)).abs();
            // A payment that stayed on its day (`stays`): the entry is dated there.
            let own = l.moved.as_ref().filter(|_| l.kept).and_then(|m| v::parse_date(&m.date));
            let date = own.unwrap_or(t.date);
            stands.entry(l.id).or_default().push(Stand { date, exact, aed, used: false, line: t.id });
        }
    }
    let basis = ledger::settings(st, ctx).await?.basis;
    let code = a.ledger_code.as_str();
    let postings = ledger::postings(st, ctx, basis).await?;
    let entries: Vec<(&ledger::Posting, Decimal)> = postings
        .iter()
        .filter(|p| p.date <= date)
        .map(|p| (p, p.lines.iter().filter(|l| l.account == code).map(|l| l.debit - l.credit).sum::<Decimal>()))
        .filter(|(_, amount)| !amount.is_zero())
        .collect();
    let ledger_balance: Decimal = entries.iter().map(|e| e.1).sum();
    // Two cheques against the same invoice can clear on the same day. Only the payment carrying this statement line is
    // reconciled, even on the cash basis.
    let clearing = |p: &ledger::Posting| p.lines.iter().filter(|l| l.account == code).find_map(|l| l.bank_line);
    let mut linked = Vec::with_capacity(entries.len());
    for (p, _) in &entries {
        let line = clearing(p).filter(|l| stands.contains_key(l));
        // The entry its line deposited is what that line stands for on the document: no other entry of it takes that.
        if let Some(line) = line
            && let Some(v) = p.source_id.and_then(|id| stands.get_mut(&id))
            && let Some(s) = v.iter_mut().find(|s| !s.used && s.line == line)
        {
            s.used = true;
        }
        linked.push(line.is_some());
    }
    // The other entries by their document: first those of the AED a line moved, then any other of that day.
    for same_amount in [true, false] {
        for (i, (p, amount)) in entries.iter().enumerate() {
            if linked[i] || clearing(p).is_some() {
                continue;
            }
            let Some(v) = p.source_id.and_then(|id| stands.get_mut(&id)) else { continue };
            if v.iter().any(|s| !s.exact) {
                linked[i] = true;
            } else if let Some(s) =
                v.iter_mut().find(|s| !s.used && s.date == p.date && (!same_amount || s.aed == amount.abs()))
            {
                (s.used, linked[i]) = (true, true);
            }
        }
    }
    let item = |p: &ledger::Posting, amount: Decimal| Item {
        date: p.date.to_string(),
        kind: p.source.into(),
        reference: p.reference.clone(),
        description: p.memo.clone(),
        amount,
        id: p.source_id,
    };
    let openers = openers(&a, &entries, start);
    // An entry only a line after `date` stands for: the bank had not seen it yet, also when it is older than the first line.
    let mut left: Vec<(Uuid, Date, Decimal)> = lines
        .iter()
        .filter(|t| t.date > date)
        .flat_map(|t| t.left_on_their_day().map(|(id, day, aed, _)| (id, day, aed)))
        .collect();
    let mut told_later = |p: &ledger::Posting, amount: Decimal| {
        let same = |x: &(Uuid, Date, Decimal)| (Some(x.0), x.1, x.2) == (p.source_id, p.date, amount);
        clearing(p).is_some_and(|line| !stands.contains_key(&line))
            || left.iter().position(same).map(|i| left.swap_remove(i)).is_some()
    };
    // What the books began with, and the last journal that brought it in: the opening day's, one of the days after, or of
    // the day before (books closed on 31 December, a bank account from 1 January).
    let (mut outstanding, mut began, mut opener) = (Vec::new(), Decimal::ZERO, None);
    for (((p, amount), linked), opens) in entries.into_iter().zip(linked).zip(openers) {
        let before = start.is_some_and(|s| p.date < s) && !told_later(p, amount);
        if before || opens {
            began += amount;
            opener = if opens { Some(p) } else { opener };
        } else if !linked {
            outstanding.push(item(p, amount));
        }
    }
    // The ledger began with another amount than the bank (a cheque not presented yet): that much is outstanding.
    if let Some(p) = opener.filter(|_| began != a.opening_balance) {
        outstanding.push(item(p, began - a.opening_balance));
    }
    let unmatched: Vec<Item> = lines
        .iter()
        .filter(covered)
        .filter(|t| matches!(t.data.status(), "unmatched" | "ignored"))
        .map(|t| Item {
            date: t.date.to_string(),
            kind: t.data.status().into(),
            reference: t.data.reference.clone().unwrap_or_default(),
            description: t.data.description.clone(),
            amount: t.data.amount,
            id: Some(t.id),
        })
        .collect();
    let mut expected = ledger_balance - outstanding.iter().map(|i| i.amount).sum::<Decimal>()
        + unmatched.iter().map(|i| i.amount).sum::<Decimal>();
    // What the books moved on the account before its first statement line (payments typed until the first import) is in the
    // balance the statement began with, when its closing balance says exactly that.
    let first = lines.iter().filter(|t| !t.data.manual && start.is_none_or(|s| t.date >= s)).map(|t| t.date).min();
    let early = |i: &Item| first.is_some_and(|first| i.date < first.to_string());
    let held: Decimal = outstanding.iter().filter(|i| early(i)).map(|i| i.amount).sum();
    let mut start = start;
    if !held.is_zero() && statement_balance - expected == held {
        outstanding.retain(|i| !early(i));
        (expected, start) = (expected + held, first);
    }
    // A second read can return same-day items in another order. Keep the preview and signed copy stable.
    outstanding.sort();
    let mut unmatched = unmatched;
    unmatched.sort_by(|a, b| b.cmp(a));
    let statement = Statement {
        account: a.name,
        code: a.ledger_code.clone(),
        date: date.to_string(),
        start: start.map(|s| s.to_string()),
        statement_balance,
        ledger_balance,
        outstanding,
        unmatched,
        expected,
        difference: statement_balance - expected,
        ..Default::default()
    };
    // Offset changes to already matched lines may leave both the difference and the lists unchanged.
    let mut versions: Vec<_> =
        lines.iter().filter(|t| t.date <= date).map(|t| (t.id, t.updated_at.unix_timestamp_nanos())).collect();
    versions.sort_unstable();
    let bytes = serde_json::to_vec(&(id, &statement, versions)).expect("serializable statement");
    Ok((statement, crate::crypto::hex(&crate::crypto::sha256(&bytes))))
}

#[derive(Deserialize)]
struct AsAt {
    date: String,
    statement_balance: Decimal,
    /// Optional for clients that sign directly without the preview step.
    preview_hash: Option<String>,
}

fn as_at(q: &AsAt) -> AppResult<Date> {
    let mut e = Errors::default();
    let date = v::parse_date(&q.date);
    if date.is_none() {
        e.add("date", "invalid_date");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    e.decimal("statement_balance", q.statement_balance, -max, max, 2);
    e.finish()?;
    Ok(date.expect("validated"))
}

/// GET /bank/accounts/:id/reconciliation?date&statement_balance: the statement as it would be signed off.
async fn preview(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<AsAt>,
) -> AppResult<Json<Value>> {
    let date = as_at(&q)?;
    let (s, hash) = compute(&st, &ctx, id, date, q.statement_balance).await?;
    let mut result = json!(s);
    result["preview_hash"] = json!(hash);
    result["account_id"] = json!(id);
    Ok(Json(result))
}

fn row_json(id: Uuid, account: Uuid, status: &str, s: &Statement) -> Value {
    let mut j = json!(s);
    (j["id"], j["account_id"], j["status"]) = (json!(id), json!(account), json!(status));
    j
}

/// POST /bank/accounts/:id/reconciliations {date, statement_balance, preview_hash?}: signs the statement off; only with no difference.
async fn save(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(q): Input<AsAt>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let date = as_at(&q)?;
    // As at books close, exclude writers (including imports) while the ledger's pooled
    // readers derive the statement and until its lock is visible.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    // One sign-off at a time per account, each after the last.
    sqlx::query("SELECT 1 FROM bank_accounts WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    let last: Option<Date> = sqlx::query_scalar(
        "SELECT max(statement_date) FROM bank_reconciliations WHERE company_id = $1 AND account_id = $2 AND status = 'locked'",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if last.is_some_and(|l| date <= l) {
        return Err(AppError::field("date", "not_after_last"));
    }
    // A line being matched or undone now (`bank::lock_line`) writes its documents before the line: signed off in
    // between, the line would keep what its documents no longer hold. Its writer re-checks the lock under its lease.
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM bank_transactions t JOIN job_leases l ON l.key = 'bank-line:' || t.id::text \
         WHERE t.company_id = $1 AND t.account_id = $2 AND t.date <= $3 AND l.until > now())",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(date)
    .fetch_one(&mut *tx)
    .await?;
    if busy {
        return Err(AppError::conflict(
            "line_in_progress",
            "A line of this statement is being reconciled right now; try again",
        ));
    }
    let (mut s, hash) = compute(&st, &ctx, id, date, q.statement_balance).await?;
    if q.preview_hash.is_some_and(|seen| seen != hash) {
        return Err(AppError::conflict("reconciliation_changed", "Check the updated statement before signing"));
    }
    if !s.difference.is_zero() {
        return Err(AppError::field("statement_balance", "difference"));
    }
    (s.by, s.at) = (Some(ctx.auth.name.clone()), Some(crate::rfc3339(time::OffsetDateTime::now_utc())));
    let rid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO bank_reconciliations (id, company_id, account_id, statement_date, status, data) VALUES ($1, $2, $3, $4, 'locked', $5)",
    )
    .bind(rid)
    .bind(ctx.id)
    .bind(id)
    .bind(date)
    .bind(seal_doc(&ctx.dek, "bank_reconciliations", rid, &s))
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "bank.reconciliation_signed_off", json!({ "reconciliation_id": rid, "account_id": id }))
        .await?;
    tx.commit().await?;
    Ok(Json(row_json(rid, id, "locked", &s)))
}

#[derive(Deserialize)]
struct ListQuery {
    account_id: Option<Uuid>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQuery>) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT id, account_id, status, data FROM bank_reconciliations WHERE company_id = $1 \
         AND ($2::uuid IS NULL OR account_id = $2) ORDER BY statement_date DESC, created_at DESC LIMIT 200",
    )
    .bind(ctx.id)
    .bind(q.account_id)
    .fetch_all(&st.db)
    .await?;
    let list: AppResult<Vec<Value>> = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let s: Statement = open_doc(&ctx.dek, "bank_reconciliations", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            let mut j = row_json(id, r.get("account_id"), r.get("status"), &s);
            // The list is a summary; one reconciliation's items come with it alone.
            (j["outstanding"], j["unmatched"]) = (json!(s.outstanding.len()), json!(s.unmatched.len()));
            Ok(j)
        })
        .collect();
    Ok(Json(json!(list?)))
}

async fn load(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, id: Uuid) -> AppResult<(Uuid, String, Statement)> {
    let r = sqlx::query("SELECT account_id, status, data FROM bank_reconciliations WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = open_doc(&ctx.dek, "bank_reconciliations", id, r.get::<Vec<u8>, _>("data").as_slice())?;
    Ok((r.get("account_id"), r.get("status"), s))
}

#[derive(Deserialize)]
struct FormatQuery {
    format: Option<String>,
}

/// One reconciliation, or its statement for auditors (`format`: pdf, xlsx or csv).
async fn one(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<FormatQuery>,
) -> AppResult<Response> {
    let (account, status, s) = load(&st.db, &ctx, id).await?;
    let Some(format) = q.format else { return Ok(Json(row_json(id, account, &status, &s)).into_response()) };
    let money = |d: Decimal| d.round_dp(2).to_string();
    let row = |date: &str, what: &str, item: &Item| {
        vec![date.into(), what.into(), item.reference.clone(), item.description.clone(), money(item.amount)]
    };
    let total =
        |label: &str, amount: Decimal| vec![String::new(), label.into(), String::new(), String::new(), money(amount)];
    let mut rows = vec![total("Balance per bank statement", s.statement_balance)];
    rows.extend(
        s.unmatched.iter().map(|i| {
            row(&i.date, "Statement line not in the books (deducted)", &Item { amount: -i.amount, ..i.clone() })
        }),
    );
    rows.extend(s.outstanding.iter().map(|i| row(&i.date, "Book entry not on the statement (added)", i)));
    rows.push(total("Balance per ledger", s.ledger_balance));
    rows.push(total("Difference", s.statement_balance - s.expected));
    let mut notes = vec![format!("{} ({}) as at {}", s.account, s.code, s.date)];
    if let (Some(by), Some(at)) = (&s.by, &s.at) {
        notes.push(format!("Signed off by {by} at {at}"));
    }
    if let (Some(by), Some(at)) = (&s.reopened_by, &s.reopened_at) {
        notes.push(format!("Reopened by {by} at {at}"));
    }
    let header = ["Date", "Item", "Reference", "Description", "Amount (AED)"].map(String::from).to_vec();
    crate::io::table(
        &format,
        &format!("bank-reconciliation-{}-{}", s.code, s.date),
        "Bank reconciliation",
        notes,
        header,
        rows,
    )
    .await
}

/// POST /bank/reconciliations/:id/reopen: an owner unlocks the lines it covers (audited).
async fn reopen(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Owner)?;
    // Keep the company key version pinned through the read and the sealed write.
    let mut tx = ctx.begin(&st.db).await?;
    let (account, status, mut s) = load(&mut *tx, &ctx, id).await?;
    if status != "locked" {
        return Err(AppError::conflict("not_locked", "This reconciliation is already reopened"));
    }
    (s.reopened_by, s.reopened_at) =
        (Some(ctx.auth.name.clone()), Some(crate::rfc3339(time::OffsetDateTime::now_utc())));
    let n = sqlx::query(
        "UPDATE bank_reconciliations SET status = 'reopened', data = $3 WHERE id = $1 AND company_id = $2 AND status = 'locked'",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "bank_reconciliations", id, &s))
    .execute(&mut *tx)
    .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::conflict("not_locked", "This reconciliation is already reopened"));
    }
    ctx.audit_tx(&mut tx, "bank.reconciliation_reopened", json!({ "reconciliation_id": id, "account_id": account }))
        .await?;
    tx.commit().await?;
    Ok(Json(row_json(id, account, "reopened", &s)))
}

pub(super) fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/bank";
    Router::new()
        .route(&format!("{p}/accounts/{{id}}/reconciliation"), get(preview))
        .route(&format!("{p}/accounts/{{id}}/reconciliations"), post(save))
        .route(&format!("{p}/reconciliations"), get(list))
        .route(&format!("{p}/reconciliations/{{id}}"), get(one))
        .route(&format!("{p}/reconciliations/{{id}}/reopen"), post(reopen))
}
