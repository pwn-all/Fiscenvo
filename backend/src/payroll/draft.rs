//! A regular draft against the staff as they are now (docs/PAYROLL.md "A draft made again"): its lines are made from the
//! employees of the day, so someone hired, a last working day set or an insurance registered since would be left out of
//! the pay, the WPS file and the contributions. Approval refuses such a draft (`outdated`), and `redraft` makes it again
//! with what was typed for those who stay on it.
use axum::Json;
use axum::extract::{Path, State};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use super::{
    Arrears, Deduction, Employee, Run, RunLine, arrears, imported, keep_employees, left_out_settled, load_employees,
    load_run, load_runs, loans, month_bounds, new_line, once, pension, pension_owed, provisions, salary_period,
    save_run_in, set_pension, settled, settled_half_pay, settlement,
};
use crate::AppState;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};

/// The lines of a regular run for the month from `start`, with the employees and the terms they were made from. `runs`:
/// the others.
pub(super) async fn lines(
    st: &AppState,
    ctx: &CompanyCtx,
    runs: &[Run],
    start: Date,
) -> AppResult<(Vec<RunLine>, Vec<Employee>, provisions::Terms)> {
    let end = month_bounds(start).1;
    // Those not on payroll (partners, contractors) were marked so on purpose and are never in a run.
    let employees: Vec<Employee> = load_employees(st, ctx).await?.into_iter().filter(|e| !e.data.off_payroll).collect();
    // People (HR) adds employees before their pay is set (docs/PEOPLE.md): nobody employed in the month is left
    // out unseen, paid zero, or paid without a labour card number and bank details. All of them are named.
    let missing: Vec<&str> = employees
        .iter()
        .filter(|e| e.data.active_in(start, end).is_some() && e.data.validate().is_err())
        .map(|e| e.data.name.as_str())
        .collect();
    if !missing.is_empty() {
        let more = if missing.len() > 20 { format!(" and {} more", missing.len() - 20) } else { String::new() };
        return Err(AppError::conflict(
            "payroll_details_missing",
            format!(
                "Not paid in a run until their salary and bank details are set in Payroll → Employees, or they are \
                 marked not on payroll: {}{more}",
                missing[..missing.len().min(20)].join(", ")
            ),
        ));
    }
    let loans = loans::load(st, ctx, None).await?;
    let mut terms = provisions::Terms::load(st, ctx).await?;
    terms.bases = pension::bases(st, ctx, &employees, runs, start).await?;
    let mut lines: Vec<RunLine> = employees
        .iter()
        .filter_map(|e| {
            let (from, to, leave_days) = salary_period(e, runs, start, end)?;
            let mut l = RunLine { leave_days, ..new_line(e, from, to, &terms) };
            if leave_days == l.days() {
                set_pension(&mut l, e, &terms);
            }
            Some(l)
        })
        .collect();
    if lines.is_empty() {
        let names: Vec<&str> = left_out_settled(&employees, runs, start, end).into_iter().map(|x| x.1).collect();
        if !names.is_empty() {
            return Err(AppError::conflict(
                "all_settled",
                format!(
                    "Nobody to pay: a final settlement already ended the service of {}. If they stay or came back, set \
                     their last working day to the one settled and add them as new employees",
                    names.join(", ")
                ),
            ));
        }
        return Err(AppError::conflict("no_employees", "No employees are employed in this month"));
    }
    for l in &mut lines {
        // The instalments due, suggested: an admin removes one to skip the month, which extends the schedule.
        l.deduction_items = loans::due(&loans, runs, l.employee_id, start);
        l.offered.clone_from(&l.deduction_items);
        if let Some(s) = settled(runs, l.employee_id).and_then(|r| r.data.settlement.as_ref()) {
            let (from, to) = l.period();
            l.settled_on = s.unpaid_dates(from, to);
            l.deduction_items.extend(settled_half_pay(s, l));
        }
        l.allocate(pension_owed(runs, l.employee_id, end), Decimal::ZERO);
    }
    once(&mut lines, runs, start, &terms);
    Ok((lines, employees, terms))
}

/// Whom a regular draft no longer fits, and why: `added` (employed in the month and not on it), `left` (not employed on
/// all its days, or for others too), `coverage` (another pension or savings scheme), `arrears` (an earlier month's wage on
/// it is not owed as it was) or `pay`. Approval refuses all but `pay`: a draft keeps the pay it was made with. A register pays whom the other payroll system paid.
pub(super) async fn outdated<'a>(
    st: &AppState,
    ctx: &CompanyCtx,
    run: &Run,
    runs: &[Run],
    employees: &'a [Employee],
) -> AppResult<Vec<(&'a Employee, &'static str)>> {
    if run.kind != "regular" || imported(run) {
        return Ok(Vec::new());
    }
    let mut terms = provisions::Terms::load(st, ctx).await?;
    // With the draft among the runs: in the year's base month its own pay is the base.
    terms.bases = pension::bases(st, ctx, employees, runs, run.month).await?;
    let now = insured_now(run, runs, employees, &terms);
    Ok(employees.iter().filter_map(|e| Some((e, differs(run, runs, e, &now, &terms)?))).collect())
}

/// The lines of the draft with the contributions they would have now.
fn insured_now(run: &Run, runs: &[Run], employees: &[Employee], terms: &provisions::Terms) -> Vec<RunLine> {
    let mut lines = run.data.lines.clone();
    for l in &mut lines {
        if let Some(e) = employees.iter().find(|e| e.id == l.employee_id) {
            set_pension(l, e, terms);
        }
    }
    once(&mut lines, runs, run.month, terms);
    lines
}

fn differs(run: &Run, runs: &[Run], e: &Employee, now: &[RunLine], terms: &provisions::Terms) -> Option<&'static str> {
    let (start, end) = month_bounds(run.month);
    let due = salary_period(e, runs, start, end).filter(|_| !e.data.off_payroll);
    let Some(l) = run.data.lines.iter().find(|l| l.employee_id == e.id) else { return due.map(|_| "added") };
    let (from, to) = l.period();
    // The days a settlement of the month pays are checked against the line's own (`overlaps_salary`).
    let fits = match settled(runs, e.id) {
        Some(s) => to <= s.booked_on() && e.data.active_in(from, to) == Some((from, to)),
        None => due.is_some_and(|(a, b, _)| (a, b) == (from, to)),
    };
    // Days a settlement left to this run, taken back since: they are on their timesheet again.
    let s = settled(runs, e.id).and_then(|r| r.data.settlement.as_ref());
    let left = s.map_or_else(Vec::new, |s| s.unpaid_dates(from, to));
    let half_pay = l.deduction_items.iter().any(left_half_pay) && s.and_then(|s| settled_half_pay(s, l)).is_none();
    if !fits || half_pay || l.settled_on.iter().any(|d| !left.contains(d)) {
        return Some("left");
    }
    let now = now.iter().find(|l| l.employee_id == e.id)?;
    let share = |l: &RunLine| l.pension.clone().map(|c| pension::Contribution { typed: false, ..c });
    if share(now) != share(l) || now.scheme != l.scheme {
        return Some("coverage");
    }
    if !l.arrears.is_empty() {
        let owed = arrears(run.month, runs, std::slice::from_ref(e), terms);
        if l.arrears.iter().any(|a| owed.iter().all(|x| x.1 != *a)) {
            return Some("arrears");
        }
    }
    let made = new_line(e, from, to, terms);
    ((made.basic, made.fixed, &made.pay_parts) != (l.basic, l.fixed, &l.pay_parts)).then_some("pay")
}

/// Half-pay days a settlement left to the run: worked out, not typed.
fn left_half_pay(d: &Deduction) -> bool {
    d.note.as_deref() == Some(settlement::HALF_PAY_NOTE)
}

/// Where the instalments of a draft are not those due now (`runs`: the others): `loan` (due and not on the line) or
/// `loan_amount`, with the amount due. An admin can skip or change one, so approval lets them be.
pub(super) fn instalments<'a>(
    run: &'a Run,
    runs: &[Run],
    loans: &[loans::Loan],
) -> Vec<(&'a RunLine, &'static str, Decimal)> {
    let differs = |l: &'a RunLine| {
        loans::due(loans, runs, l.employee_id, run.month).into_iter().filter_map(move |d| {
            let taken = l.deduction_items.iter().filter(|x| x.loan_id == d.loan_id).map(|x| x.amount).sum::<Decimal>();
            let why = if taken.is_zero() { "loan" } else { "loan_amount" };
            (taken != d.amount).then_some((l, why, d.amount))
        })
    };
    run.data.lines.iter().flat_map(differs).collect()
}

/// The deductions of a line made again, and what its loans were offered at. `due`: its instalments of now; `was`: the line
/// before. An instalment left as it was offered then is the one of now, and a loan not offered then is added; one changed
/// or taken out by hand stays so, as do the other deductions. What such a loan was offered at is kept: it can be due at
/// another amount, or not at all, while another draft has its rest, and would pass for untouched later.
fn typed_deductions(due: Vec<Deduction>, was: &RunLine) -> (Vec<Deduction>, Vec<Deduction>) {
    let of = |items: &[Deduction], loan: Option<Uuid>| -> Vec<Deduction> {
        items.iter().filter(|d| d.loan_id.is_some() && d.loan_id == loan).cloned().collect()
    };
    let amount = |items: &[Deduction]| items.iter().map(|d| d.amount).sum::<Decimal>();
    let untouched = |loan: Option<Uuid>| {
        let offered = of(&was.offered, loan);
        !offered.is_empty() && amount(&of(&was.deduction_items, loan)) == amount(&offered)
    };
    let mut out = Vec::new();
    for d in &due {
        let taken = of(&was.deduction_items, d.loan_id);
        let new = taken.is_empty() && of(&was.offered, d.loan_id).is_empty();
        if new || untouched(d.loan_id) {
            out.push(d.clone());
        } else {
            out.extend(taken);
        }
    }
    let rest = was.deduction_items.iter().filter(|d| !left_half_pay(d) && !untouched(d.loan_id));
    out.extend(rest.filter(|d| of(&due, d.loan_id).is_empty()).cloned());
    let changed = |loan: Option<Uuid>| !of(&was.offered, loan).is_empty() && !untouched(loan);
    let kept = was.offered.iter().filter(|d| changed(d.loan_id));
    let offered = due.iter().filter(|d| !changed(d.loan_id)).chain(kept).cloned().collect();
    (out, offered)
}

/// Takes what was typed on `was` into the line made again: variable pay, with the wages of earlier months still `owed`,
/// deductions (`typed_deductions`), unpaid days, encashed leave and the ticket. Its timesheets are added again by the
/// caller.
fn keep_typed(l: &mut RunLine, was: &RunLine, owed: &[(&Employee, Arrears)]) {
    let mut was = was.clone();
    was.itemise();
    was.take_attendance();
    let still = |a: &Arrears| owed.iter().any(|(e, x)| e.id == was.employee_id && x == a);
    l.arrears = was.arrears.iter().filter(|a| still(a)).cloned().collect();
    l.variable = was.variable - was.arrears_paid() + l.arrears_paid();
    let (left, due): (Vec<_>, Vec<_>) = std::mem::take(&mut l.deduction_items).into_iter().partition(left_half_pay);
    (l.deduction_items, l.offered) = typed_deductions(due, &was);
    l.deduction_items.extend(left);
    // Nor are the unpaid days a settlement had left to it; without them, days typed before it can be the ones it dates.
    l.leave_days = match was.settled_on.len() as u32 {
        0 => l.leave_days.max(was.leave_days),
        n => l.leave_days + was.leave_days.saturating_sub(n),
    };
    l.air_ticket = was.air_ticket;
    // At the wage of now, as saving the days would.
    l.leave_encashment = was
        .leave_encashment
        .map(|x| provisions::Encashment { days: x.days, amount: settlement::days_of(l.fixed, x.days) });
}

#[derive(Deserialize)]
pub(super) struct RedraftIn {
    updated_at: Option<String>,
}

/// POST /payroll/runs/:id/redraft: makes a regular draft again from the employees, their pay, insurance and loans as they
/// are now. The run stays the same one, with its claims and what was typed for those who are still on it.
pub(super) async fn redraft(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RedraftIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(&st, &ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be changed"));
    }
    if let Some(revision) = &req.updated_at {
        run.check_revision(revision)?;
    }
    if run.kind != "regular" {
        return Err(AppError::conflict(
            "settlement_run",
            "Delete the draft settlement and create it again to change it",
        ));
    }
    if imported(&run) {
        return Err(AppError::conflict(
            "imported_run",
            "An imported run pays what its register says: import the register again",
        ));
    }
    let mut tx = ctx.begin(&st.db).await?;
    // Every run locked, as `post_attendance` does: the timesheets taken again are taken by this run alone.
    sqlx::query("SELECT id FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    let mut runs = load_runs(&st, &ctx).await?;
    runs.retain(|r| r.id != id);
    let (lines, employees, terms) = lines(&st, &ctx, &runs, run.month).await?;
    let old = std::mem::replace(&mut run.data.lines, lines);
    let before = |id: Uuid| old.iter().find(|l| l.employee_id == id);
    let owed = arrears(run.month, &runs, &employees, &terms);
    for l in &mut run.data.lines {
        if let Some(was) = before(l.employee_id) {
            keep_typed(l, was, &owed);
        }
    }
    let suggested = super::attendance_suggestions(&st, &ctx, &run, &runs).await?;
    let booked_on = run.booked_on();
    let mut e = Errors::default();
    for (i, l) in run.data.lines.iter_mut().enumerate() {
        let Some(was) = before(l.employee_id) else { continue };
        if was.attendance.is_some()
            && let Some((_, a)) = suggested.iter().find(|(id, _)| *id == l.employee_id)
        {
            l.add_attendance(a.clone());
        }
        // The unpaid days decide whether the month is contribution time.
        if let Some(emp) = employees.iter().find(|x| x.id == l.employee_id) {
            set_pension(l, emp, &terms);
        }
        l.allocate(pension_owed(&runs, l.employee_id, booked_on), Decimal::ZERO);
        if l.leave_days > l.days() {
            e.add(format!("lines.{i}.leave_days"), "out_of_range");
        } else if l.net() < Decimal::ZERO {
            e.add(format!("lines.{i}.deductions"), "exceeds_pay");
        }
    }
    e.finish()?;
    once(&mut run.data.lines, &runs, run.month, &terms);
    let staff: Vec<Uuid> = run.data.lines.iter().map(|l| l.employee_id).collect();
    keep_employees(&mut tx, &ctx, &staff).await?;
    crate::revisions::track(&mut tx, &ctx, "payroll_runs", id, &run.data).await?;
    run.updated_at = save_run_in(&mut tx, &ctx, &run, "draft").await?;
    // Nobody left on the run has a claim paid with it.
    crate::claims::leave_run(&mut tx, &ctx, id, |_, employee| employee.is_none_or(|e| staff.contains(&e))).await?;
    ctx.audit_tx(&mut tx, "payroll.run_updated", json!({ "run_id": id, "made_again": true })).await?;
    tx.commit().await?;
    Ok(Json(super::run_json(&st, &ctx, &run).await?))
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;
    use time::macros::date;

    use super::*;
    use crate::payroll::{Applied, EmployeeData, RunData};

    fn staff(id: u128, joined: &str) -> Employee {
        let data = EmployeeData {
            name: format!("Employee {id}"),
            joining_date: joined.into(),
            nationality: "IN".into(),
            basic: Decimal::from(12_000),
            ..Default::default()
        };
        Employee { id: Uuid::from_u128(id), data }
    }

    /// November's draft of one employee against the staff as it is changed after: who joined, who left, a savings scheme
    /// registered (12,000 × 5.83% = 699.60 the draft lacks), and a new pay, which alone the draft may keep.
    #[test]
    fn a_draft_is_compared_with_the_staff_of_now() {
        let terms = provisions::Terms::default();
        let made = staff(1, "2024-01-01");
        let (from, to) = (date!(2026 - 11 - 01), date!(2026 - 11 - 30));
        let run = Run {
            id: Uuid::from_u128(9),
            month: from,
            status: "draft".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![new_line(&made, from, to, &terms)], ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let why =
            |e: &Employee| differs(&run, &[], e, &insured_now(&run, &[], std::slice::from_ref(e), &terms), &terms);
        assert_eq!(why(&made), None);
        assert_eq!(why(&staff(2, "2026-11-16")), Some("added"));
        assert_eq!(why(&staff(2, "2026-12-01")), None, "joins after the month");
        let mut partner = staff(2, "2020-01-01");
        partner.data.off_payroll = true;
        assert_eq!(why(&partner), None);
        let changed = |f: fn(&mut EmployeeData)| {
            let mut e = staff(1, "2024-01-01");
            f(&mut e.data);
            e
        };
        assert_eq!(why(&changed(|d| d.end_date = Some("2026-11-20".into()))), Some("left"));
        assert_eq!(why(&changed(|d| d.joining_date = "2026-11-05".into())), Some("left"));
        assert_eq!(why(&changed(|d| d.off_payroll = true)), Some("left"));
        let insured = changed(|d| {
            d.eos = Some(provisions::Eos { scheme: "savings".into(), from: "2026-11-01".into(), basic: None });
        });
        assert_eq!(why(&insured), Some("coverage"));
        let owed = new_line(&insured, from, to, &terms).scheme.map(|c| c.amount);
        assert_eq!(owed, Some(Decimal::new(69_960, 2)));
        assert_eq!(why(&changed(|d| d.basic = Decimal::from(13_000))), Some("pay"));
    }

    /// Made again at 15,000: the 500 of commission without the 200 of overtime its timesheet brought, the 2 unpaid days
    /// typed beside the timesheet's one, the deduction and the ticket stay; two days of leave are worth 15,000 × 2 / 30. The
    /// wage of October stays, that of September, paid since, goes.
    #[test]
    fn a_draft_made_again_keeps_what_was_typed() {
        let terms = provisions::Terms::default();
        let (from, to) = (date!(2026 - 11 - 01), date!(2026 - 11 - 30));
        let mut was = new_line(&staff(1, "2024-01-01"), from, to, &terms);
        let hundred = Decimal::ONE_HUNDRED;
        was.deduction_items = vec![Deduction { kind: "other".into(), amount: hundred, ..Default::default() }];
        (was.variable, was.leave_days, was.air_ticket) = (Decimal::from(1_000), 2, hundred);
        let wage =
            |month: &str, amount: i64| Arrears { month: month.into(), amount: amount.into(), ..Default::default() };
        was.arrears = vec![wage("2026-09", 200), wage("2026-10", 300)];
        was.leave_encashment =
            Some(provisions::Encashment { days: Decimal::TWO, amount: settlement::days_of(was.fixed, Decimal::TWO) });
        was.add_attendance(Applied { overtime: Decimal::from(200), unpaid_days: 1, ..Default::default() });
        was.recompute();
        let mut raised = staff(1, "2024-01-01");
        raised.data.basic = Decimal::from(15_000);
        let mut l = new_line(&raised, from, to, &terms);
        keep_typed(&mut l, &was, &[(&raised, wage("2026-10", 300))]);
        assert_eq!((l.fixed, l.variable, l.leave_days), (Decimal::from(15_000), Decimal::from(800), 2));
        assert_eq!(l.arrears, [wage("2026-10", 300)]);
        assert_eq!((&l.deduction_items, l.air_ticket), (&was.deduction_items, hundred));
        assert_eq!(l.leave_encashment.map(|x| (x.days, x.amount)), Some((Decimal::TWO, Decimal::from(1000))));
        assert!(l.attendance.is_none(), "its timesheets are added again");
    }

    /// The instalments of a line made again, by loan (1 to 6) and amount. Offered at 1,000 each: the first, left so, takes the
    /// 500 of now; the second, changed to 700, and the third, taken out, stay so; the fourth, not due any more, goes, unless
    /// changed by hand (the sixth). The fifth was recorded since. Of a line without the record of what was offered nobody
    /// knows whether 1,000 was typed: it stays, and is named.
    #[test]
    fn a_line_made_again_takes_the_instalments_of_now() {
        let of = |items: &[(u128, i64)]| -> Vec<Deduction> {
            let item = |&(loan, amount): &(u128, i64)| Deduction {
                kind: "loan".into(),
                amount: Decimal::from(amount),
                loan_id: Some(Uuid::from_u128(loan)),
                note: None,
            };
            items.iter().map(item).collect()
        };
        let other = Deduction { kind: "other".into(), amount: Decimal::from(50), ..Default::default() };
        let mut was = RunLine {
            offered: of(&[(1, 1000), (2, 1000), (3, 1000), (4, 1000), (6, 1000)]),
            deduction_items: [of(&[(1, 1000), (2, 700), (4, 1000), (6, 300)]), vec![other.clone()]].concat(),
            ..Default::default()
        };
        let due = of(&[(1, 500), (2, 1000), (3, 1000), (5, 200)]);
        let (made, offered) = typed_deductions(due.clone(), &was);
        assert_eq!(made, [of(&[(1, 500), (2, 700), (5, 200), (6, 300)]), vec![other]].concat());
        let kept = of(&[(1, 500), (5, 200), (2, 1000), (3, 1000), (6, 1000)]);
        assert_eq!(offered, kept, "what was changed keeps its offer; the fourth was left as offered");
        (was.offered, was.deduction_items) = (Vec::new(), of(&[(1, 1000)]));
        assert_eq!(typed_deductions(of(&[(1, 500), (5, 200)]), &was).0, of(&[(1, 1000), (5, 200)]));
    }

    /// An instalment of 1,000 taken off stays off while another draft has the rest of the loan, and after it; put back, it
    /// is the one of now again.
    #[test]
    fn an_instalment_taken_off_stays_off_however_often_the_draft_is_made_again() {
        let loan = |amount: i64| Deduction {
            kind: "loan".into(),
            amount: Decimal::from(amount),
            loan_id: Some(Uuid::from_u128(1)),
            note: None,
        };
        let mut l = RunLine { offered: vec![loan(1000)], ..Default::default() };
        for due in [Vec::new(), vec![loan(1000)], Vec::new(), vec![loan(1000)]] {
            (l.deduction_items, l.offered) = typed_deductions(due, &l);
            assert_eq!((&l.deduction_items, &l.offered), (&Vec::new(), &vec![loan(1000)]));
        }
        l.deduction_items = vec![loan(1000)];
        assert_eq!(typed_deductions(vec![loan(500)], &l).0, [loan(500)]);
        // Reduced to 500 by hand: 500 while another draft leaves that much of the loan, and when 1,000 is due again.
        l.deduction_items = vec![loan(500)];
        for due in [500, 1000] {
            (l.deduction_items, l.offered) = typed_deductions(vec![loan(due)], &l);
            assert_eq!((&l.deduction_items, &l.offered), (&vec![loan(500)], &vec![loan(1000)]));
        }
    }

    /// Two unpaid days a settlement had left to the run and one typed beside them: with the settlement there are three
    /// again, without it only the one.
    #[test]
    fn days_a_settlement_left_go_with_it() {
        let terms = provisions::Terms::default();
        let e = staff(1, "2024-01-01");
        let left = vec!["2026-11-19".to_string(), "2026-11-20".to_string()];
        let line = |leave_days: u32, settled_on: Vec<String>| RunLine {
            leave_days,
            settled_on,
            ..new_line(&e, date!(2026 - 11 - 01), date!(2026 - 11 - 30), &terms)
        };
        let was = line(3, left.clone());
        for (mut now, days) in [(line(2, left), 3), (line(0, Vec::new()), 1)] {
            keep_typed(&mut now, &was, &[]);
            assert_eq!(now.leave_days, days);
        }
    }
}
