//! Taking back what was approved or marked as paid by mistake (docs/PAYROLL.md "Taking a run back"). Everything an
//! approval does is derived from the approved runs (the entries, provisions, loan balances, leave encashed, pension shares
//! carried), so a run that is a draft again has done none of it, and approving it once it is right leaves exactly what
//! approving it right at once would have. That holds only for the last approval that touched its people, so approvals are
//! taken back in the reverse order (`counted_on_by`).
use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, State};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use super::{
    Employee, Run, bank, load_employees, load_run, load_runs, month_key, pension, run_json, save_run_in, settlement,
    totals,
};
use crate::company::{CompanyCtx, Role, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

/// An approval taken back: who took it back, when and why, and what it had given out.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct TakenBack {
    pub at: String,
    pub by: String,
    pub reason: String,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub net: Decimal,
    /// When its WPS file was first downloaded (its approval, for a file from before runs kept that) and its salary slips
    /// were last emailed; unset: never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sif_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slips_at: Option<String>,
}

impl Run {
    /// The draft it was before its approval: what the approval measured, took over and recorded goes.
    fn undo_approval(&mut self, by: TakenBack) {
        let d = &mut self.data;
        for l in &mut d.lines {
            (l.service, l.provision, l.taken_over) = (None, None, None);
        }
        (d.approved_by, d.approved_at, d.sif_at) = (None, None, None);
        (d.minimum_wage_override, d.left_over, d.ended, d.provisions_by_date) = (None, None, None, false);
        if let Some(s) = &mut d.settlement {
            s.particulars = None;
        }
        d.taken_back.push(by);
        self.status = "draft".into();
    }
}

/// The last run approved after `run` that counts on it: it pays someone `run` pays, it was made without the leaver `run`
/// settled, or one of the two took over provisions brought in, which every approval shares out (`provisions::take_over`).
/// Or it pays, for the same month, another record of someone `run` pays, `rehired` within it: the records owe the pension
/// contribution of the month once (`pension::Left`).
pub(super) fn counted_on_by<'a>(run: &Run, runs: &'a [Run], rehired: &[Employee]) -> Option<&'a Run> {
    let order = |r: &Run| (r.approved(), r.booked_on(), r.id);
    let staff: HashSet<Uuid> = run.data.lines.iter().map(|l| l.employee_id).collect();
    let theirs = rehired.iter().filter(|e| staff.contains(&e.id));
    let again: HashSet<Uuid> =
        theirs.flat_map(|e| rehired.iter().filter(|o| e.data.one_person(&o.data).is_some())).map(|o| o.id).collect();
    let took = |r: &Run| r.taken_over().is_some() || r.data.left_over.is_some();
    let counts = |r: &&Run| {
        r.data.lines.iter().any(|l| staff.contains(&l.employee_id))
            || (run.data.settlement.is_some() && r.kind == "regular" && r.month >= run.month)
            || (r.month == run.month && r.data.lines.iter().any(|l| again.contains(&l.employee_id)))
            || took(run)
            || took(r)
    };
    let later = runs.iter().filter(|r| r.status != "draft" && r.id != run.id && order(r) > order(run));
    later.filter(counts).max_by_key(|r| order(r))
}

/// The entries of `day` may change: no filed VAT return or closed books, and no approved or filed Corporate Tax return
/// counted them.
async fn ensure_open(st: &AppState, ctx: &CompanyCtx, day: Date) -> AppResult<()> {
    crate::filings::ensure_books_open(&st.db, ctx.id, [day]).await?;
    crate::filings::ensure_ct_open(st, ctx, &[(day, day)]).await
}

fn paid_by_bank() -> AppError {
    AppError::conflict(
        "paid_by_bank",
        "A bank line is matched to this run as its payment: undo the match on that line, under Bank, first",
    )
}

#[derive(Deserialize)]
pub(super) struct ReopenIn {
    updated_at: Option<String>,
    #[serde(default)]
    reason: String,
    /// The bank did not get the WPS file that was downloaded.
    #[serde(default)]
    confirm: bool,
}

/// POST /payroll/runs/:id/reopen: an approved run or final settlement becomes a draft again, for a reason, and gives back
/// all its approval took. Under the run's lease, as its salary file is made and sent.
pub(super) async fn post_reopen(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut req): Input<ReopenIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    req.reason = req.reason.trim().to_string();
    let mut e = Errors::default();
    e.text("reason", &req.reason, 3, 500);
    e.finish()?;
    let lease = bank::lease(&st, id).await?;
    let res = reopen(&st, &ctx, id, req).await;
    lease.release().await; // on errors too
    Ok(Json(run_json(&st, &ctx, &res?).await?))
}

async fn reopen(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ReopenIn) -> AppResult<Run> {
    let mut tx = ctx.begin(&st.db).await?;
    super::lock_approvals(&mut tx, ctx, &load_run(st, ctx, id).await?).await?;
    // Read again once the approvals before this one have committed.
    let mut run = load_run(st, ctx, id).await?;
    match run.status.as_str() {
        "draft" => return Err(AppError::conflict("not_approved", "Only an approved run can be taken back")),
        "paid" if run.data.bank.is_some() => return Err(paid_by_bank()),
        "paid" => {
            return Err(AppError::conflict(
                "run_paid",
                "This run is marked as paid: take the payment back first, then the approval",
            ));
        }
        _ => {}
    }
    if let Some(revision) = &req.updated_at {
        run.check_revision(revision)?;
    }
    if bank::with_bank(st, ctx, id).await? {
        return Err(AppError::conflict(
            "run_with_bank",
            "This run's salaries were sent through the bank, which may pay them: only a run whose file the bank \
             rejected can be taken back",
        ));
    }
    let rehired = pension::rehired(&load_employees(st, ctx).await?);
    if let Some(later) = counted_on_by(&run, &load_runs(st, ctx).await?, &rehired) {
        let message = format!("{} was approved later and counts on this one: take it back first", later.label());
        return Err(AppError::conflict("later_run", message));
    }
    ensure_open(st, ctx, run.booked_on()).await?;
    let downloaded = super::sif_downloaded(st, ctx, &run).await?;
    if downloaded && !req.confirm {
        return Err(AppError::conflict(
            "file_downloaded",
            "The WPS file of this run was downloaded: confirm that the bank did not get it. If it did, the salaries are \
             paid with it and the run stays",
        ));
    }
    let slips: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT max(created_at) FROM shares WHERE company_id = $1 AND doc_kind = 'payslip' AND doc_id = $2 \
         AND ($3::timestamptz IS NULL OR created_at >= $3)",
    )
    .bind(ctx.id)
    .bind(id)
    .bind(run.approved())
    .fetch_one(&mut *tx)
    .await?;
    let ended = run.data.ended;
    run.undo_approval(TakenBack {
        at: rfc3339(OffsetDateTime::now_utc()),
        by: ctx.auth.name.clone(),
        reason: req.reason,
        approved_by: run.data.approved_by.clone(),
        approved_at: run.data.approved_at.clone(),
        net: totals(&run.data.lines).2,
        sif_at: run.data.sif_at.clone().or_else(|| run.data.approved_at.clone().filter(|_| downloaded)),
        slips_at: slips.map(rfc3339),
    });
    crate::revisions::track(&mut tx, ctx, "payroll_runs", id, &run.data).await?;
    run.updated_at = save_run_in(&mut tx, ctx, &run, "approved").await?;
    if let Some(s) = &run.data.settlement {
        resume_employment(st, &mut tx, ctx, id, s, ended).await?;
    }
    // The run holds its unpaid claims again, as a draft does; one paid by its own transfer since is no longer its.
    crate::claims::leave_run(&mut tx, ctx, id, |status, _| status != "reimbursed").await?;
    let details =
        json!({ "run_id": id, "month": month_key(run.month), "kind": run.kind, "file_downloaded": downloaded });
    ctx.audit_tx(&mut tx, "payroll.run_reopened", details).await?;
    tx.commit().await?;
    Ok(run)
}

/// Takes away the end date a settlement's approval set (`settlement::end_employment`); one that stood before stays.
async fn resume_employment(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    run: Uuid,
    s: &settlement::Settlement,
    ended: Option<bool>,
) -> AppResult<()> {
    let ended = match ended {
        Some(ended) => ended,
        // Approved before runs kept that: only an approval that set the date changed the employee in its transaction,
        // whose entries all bear one time.
        None => {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM revisions r JOIN audit_log a ON a.company_id = r.company_id \
                 AND a.created_at = r.created_at WHERE r.company_id = $1 AND r.kind = 'employees' AND r.record_id = $2 \
                 AND a.action = 'payroll.run_approved' AND a.details->>'run_id' = $3)",
            )
            .bind(ctx.id)
            .bind(s.employee_id)
            .bind(run.to_string())
            .fetch_one(&mut *tx)
            .await?
        }
    };
    let mut data = super::lock_employee(&mut *tx, ctx, s.employee_id).await?;
    if !ended || data.end_date.as_ref() != Some(&s.last_day) {
        return Ok(());
    }
    data.end_date = None;
    // Hired again since as a new employee: both records would be at work at once.
    let staff = load_employees(st, ctx).await?;
    super::ensure_one_person(&staff, Some(s.employee_id), &data).map_err(|_| {
        AppError::conflict(
            "hired_again",
            format!("{} was hired again as a new employee since this settlement: it stays", data.name),
        )
    })?;
    crate::revisions::track(&mut *tx, ctx, "employees", s.employee_id, &data).await?;
    sqlx::query("UPDATE employees SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(s.employee_id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "employees", s.employee_id, &data))
        .execute(&mut *tx)
        .await?;
    crate::people::sync_leaver(tx, s.employee_id, false).await
}

/// DELETE /payroll/runs/:id/paid: takes back a payment marked by hand: the run is approved again and the claims it paid are
/// owed. One matched to a bank line is undone at that line (`settle_bank`).
pub(super) async fn delete_paid(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let lease = bank::lease(&st, id).await?;
    let res = unpay(&st, &ctx, id).await;
    lease.release().await; // on errors too
    Ok(Json(run_json(&st, &ctx, &res?).await?))
}

async fn unpay(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Run> {
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "paid" {
        return Err(AppError::conflict("not_paid", "This run is not marked as paid"));
    }
    if run.data.bank.is_some() {
        return Err(paid_by_bank());
    }
    if !run.data.returns.is_empty() {
        return Err(AppError::conflict(
            "salary_returned",
            "Undo the returned salaries of this run on their bank lines first",
        ));
    }
    if let Some(on) = run.data.paid_on.as_deref().and_then(v::parse_date) {
        ensure_open(st, ctx, on).await?;
    }
    run.status = "approved".into();
    (run.data.paid_on, run.data.paid_by, run.data.paid_from) = (None, None, None);
    let mut tx = ctx.begin(&st.db).await?;
    run.updated_at = save_run_in(&mut tx, ctx, &run, "paid").await?;
    let claims = crate::claims::unsettle_run(&mut tx, ctx, id).await?;
    let details = json!({ "run_id": id, "undone": true, "claims": claims });
    ctx.audit_tx(&mut tx, "payroll.run_paid", details).await?;
    tx.commit().await?;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;
    use crate::payroll::{RunData, RunLine, provisions, settlement::Settlement};

    fn run(n: u128, month: Date, approved: Option<&str>, staff: &[u128]) -> Run {
        let line = |id: &u128| RunLine {
            employee_id: Uuid::from_u128(*id),
            start: month.to_string(),
            end: super::super::month_bounds(month).1.to_string(),
            ..Default::default()
        };
        Run {
            id: Uuid::from_u128(n),
            month,
            status: if approved.is_some() { "approved" } else { "draft" }.into(),
            kind: "regular".into(),
            data: RunData {
                lines: staff.iter().map(line).collect(),
                approved_at: approved.map(Into::into),
                ..Default::default()
            },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// Approvals are taken back in the reverse order they were given: the last one that counts on a run is named, by when
    /// it was approved, not by its month; a run of other people, or a draft, does not count on it.
    #[test]
    fn the_last_approval_that_counts_on_a_run_goes_first() {
        let october = run(1, date!(2026 - 10 - 01), Some("2026-11-02T08:00:00Z"), &[1, 2]);
        let november = run(2, date!(2026 - 11 - 01), Some("2026-11-01T08:00:00Z"), &[1, 2]);
        let december = run(3, date!(2026 - 12 - 01), Some("2026-12-30T08:00:00Z"), &[2]);
        let others = run(4, date!(2027 - 01 - 01), Some("2027-01-30T08:00:00Z"), &[9]);
        let draft = run(5, date!(2027 - 02 - 01), None, &[1, 2]);
        let mut runs = vec![october, november, december, others, draft];
        let after = |runs: &[Run], k: usize| counted_on_by(&runs[k], runs, &[]).map(|r| r.id.as_u128());
        assert_eq!([after(&runs, 0), after(&runs, 1), after(&runs, 2)], [Some(3), Some(3), None]);
        // Without December, October, approved the day after November, is the one that saw November's figures.
        runs.remove(2);
        assert_eq!([after(&runs, 0), after(&runs, 1)], [None, Some(1)]);

        // January left out the leaver whom a settlement of December paid off, though it pays only others.
        let mut settled = run(6, date!(2026 - 12 - 01), Some("2026-12-20T08:00:00Z"), &[7]);
        settled.kind = "settlement".into();
        let s = Settlement { employee_id: Uuid::from_u128(7), last_day: "2026-12-31".into(), ..Default::default() };
        settled.data.settlement = Some(s);
        runs.push(settled);
        assert_eq!(after(&runs, 4), Some(4));
        // Provisions brought in are shared out among all: the one that took them over waits for every later approval.
        let mut took = run(7, date!(2026 - 09 - 01), Some("2026-09-30T08:00:00Z"), &[30]);
        took.data.lines[0].taken_over =
            Some(provisions::Amounts { gratuity: Decimal::ONE_HUNDRED, ..Default::default() });
        runs.push(took);
        assert_eq!(after(&runs, 5), Some(4));
    }

    /// Nothing the approval measured or recorded stays on the draft, and what it gave out is kept.
    #[test]
    fn a_draft_again_keeps_nothing_of_its_approval() {
        let mut r = run(1, date!(2026 - 10 - 01), Some("2026-11-02T08:00:00Z"), &[1]);
        let d = &mut r.data;
        (d.provisions_by_date, d.sif_at, d.ended) = (true, Some("2026-11-03T08:00:00Z".into()), Some(true));
        d.left_over = Some(provisions::Amounts::default());
        d.lines[0].provision = Some(provisions::Provision::default());
        d.lines[0].taken_over = Some(provisions::Amounts::default());
        r.undo_approval(TakenBack { sif_at: r.data.sif_at.clone(), ..Default::default() });
        let mut plain = run(1, date!(2026 - 10 - 01), None, &[1]);
        assert_eq!(r.data.taken_back[0].sif_at.as_deref(), Some("2026-11-03T08:00:00Z"));
        plain.data.taken_back.clone_from(&r.data.taken_back);
        assert_eq!((r.status.as_str(), json!(r.data)), ("draft", json!(plain.data)));
    }
}
