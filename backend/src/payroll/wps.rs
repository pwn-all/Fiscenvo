//! When pay is due (docs/PAYROLL.md "WPS payday and the 85% rule"). Ministerial Resolution No. 340 of 2026 on the
//! Wage Protection System (in force from 1 June 2026): a month's wages are due on the 1st of the next month, without
//! a grace period, and a worker transferred less than 85% of the wage due counts as unpaid; a final settlement is
//! due within 14 days of the contract's end, 10 for a death (Federal Decree-Law No. 33 of 2021, Arts. 53, 15). Reminders in the bell
//! (owners and admins who reach payroll) and by email from the hourly housekeeping, which holds no company key:
//! those are built from the runs' plaintext month, kind, status and due date, and name no one and no amount.
use std::collections::BTreeMap;

use axum::extract::{Query, State};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, Month};
use uuid::Uuid;

use super::{Employee, Run, left_unpaid, load_employees, load_runs, month_bounds, month_key, salary_period};
use crate::AppState;
use crate::access::Area;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};

/// Ministerial Resolution 340/2026: a month's wages are due on the 1st of the next month.
pub fn payday(month: Date) -> Date {
    month_bounds(month).1.next_day().expect("valid date")
}

/// Reminders start this many days before pay is due.
const AHEAD: i64 = 3;

/// The months whose payday is near or passed (`today` within 3 days of it, or after): the one that ended and this one.
fn months_due(today: Date) -> Vec<Date> {
    let this = month_bounds(today).0;
    let previous = month_bounds(this.previous_day().expect("valid date")).0;
    [previous, this].into_iter().filter(|m| today + Duration::days(AHEAD) >= payday(*m)).collect()
}

/// A final settlement carries its own deadline. Check the same remaining days as a regular run.
fn regular_workers<'a>(employees: &'a [Employee], runs: &'a [Run], month: Date) -> impl Iterator<Item = &'a Employee> {
    let (from, to) = month_bounds(month);
    // Partners and contractors marked not on payroll earn no WPS wage.
    employees.iter().filter(move |e| !e.data.off_payroll && salary_period(e, runs, from, to).is_some())
}

fn regular_unpaid(run: Option<&Run>, due: impl FnOnce() -> bool) -> bool {
    match run {
        Some(r) if r.status != "draft" => !r.all_paid(),
        _ => due(),
    }
}

/// The bell: wages of a month whose regular run is not paid when payday is near or passed (once payroll runs here),
/// and final settlements not paid near or after their due date.
fn due_notices(cid: Uuid, runs: &[Run], employed: impl Fn(Date) -> bool, today: Date) -> Vec<Value> {
    let mut out = Vec::new();
    let notice = |code: &str, due: Date, key: String, n: i64| {
        let late = today > due;
        json!({ "code": format!("{code}{}", if late { "_late" } else { "_due" }), "date": due.to_string(), "n": n,
                "key": format!("{key}:{}", if late { "late" } else { "due" }), "href": format!("/c/{cid}/payroll"),
                "tone": if late { "danger" } else { "warn" } })
    };
    // A company that never ran payroll here pays salaries elsewhere, as it did before its first run (`compliance`): no
    // reminder for such a month.
    let first = runs.iter().filter(|r| r.kind == "regular").map(|r| r.month).min();
    for month in months_due(today) {
        let run = runs.iter().find(|r| r.kind == "regular" && r.month == month);
        if !regular_unpaid(run, || first.is_some_and(|f| month >= f) && employed(month)) {
            continue;
        }
        let due = payday(month);
        out.push(notice("payroll", due, format!("payroll:{}", month_key(month)), (today - due).whole_days().max(0)));
    }
    for r in runs.iter().filter(|r| r.kind == "settlement" && !r.all_paid()) {
        let due = r.due_on();
        if today + Duration::days(AHEAD) >= due {
            out.push(notice("settlement", due, format!("settlement:{}", r.id), (today - due).whole_days().max(0)));
        }
    }
    out
}

pub(crate) async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Admin || !ctx.reaches(Area::Payroll, false) {
        return Ok(Vec::new());
    }
    let (runs, employees) = (load_runs(st, ctx).await?, load_employees(st, ctx).await?);
    let employed = |m| regular_workers(&employees, &runs, m).any(|e| e.data.validate().is_ok());
    let today = crate::invoices::today();
    let mut out = due_notices(ctx.id, &runs, employed, today);
    out.extend(pay_missing(ctx.id, &employees, today));
    out.extend(wages_unpaid(ctx.id, &employees, &runs, today));
    Ok(out)
}

/// Wages of the last twelve months that no run paid, as the employee was registered after the month's run was approved: one
/// notice with their count, until a run pays them (the next draft offers them).
fn wages_unpaid(cid: Uuid, employees: &[Employee], runs: &[Run], today: Date) -> Option<Value> {
    let recent = runs.iter().filter(|r| (today - r.month).whole_days() <= 366);
    let owed: Vec<(Date, Uuid)> =
        recent.flat_map(|r| late_joiners(r, runs, employees).map(|x| (payday(r.month), x.0))).collect();
    let (due, newest) = (owed.iter().map(|x| x.0).min()?, owed.iter().map(|x| x.1).max()?);
    Some(json!({ "code": "wages_unpaid", "n": owed.len(), "date": due.to_string(),
                 "key": format!("wages_unpaid:{newest}:{}", owed.len()), "href": format!("/c/{cid}/payroll?tab=wps"),
                 "tone": "danger" }))
}

/// Whose wage of the month of run `r` no run pays yet, each with its amount (`left_unpaid`).
fn late_joiners(r: &Run, runs: &[Run], employees: &[Employee]) -> impl Iterator<Item = (Uuid, Decimal)> {
    left_unpaid(r, runs, employees, &Default::default()).into_iter().map(|(e, l)| (e.id, l.fixed_paid()))
}

/// The wages of `month` that approved runs hold as arrears: whose, how much and the day they had it.
fn paid_late(month: Date, runs: &[Run]) -> Vec<(Uuid, Decimal, Option<Date>)> {
    let of = month_key(month);
    let lines = runs.iter().filter(|r| r.status != "draft").flat_map(|r| r.data.lines.iter().map(move |l| (r, l)));
    lines
        .flat_map(|(r, l)| {
            l.arrears.iter().filter(|a| a.month == of).map(move |a| (l.employee_id, a.amount, r.paid_to(l.employee_id)))
        })
        .collect()
}

/// Employees not yet paid here whose pay or bank details are missing (People added them without, docs/PEOPLE.md): one
/// notice with their count. Dismissed, it comes back once someone else is added without pay.
fn pay_missing(cid: Uuid, employees: &[Employee], today: Date) -> Option<Value> {
    let missing: Vec<Uuid> = employees
        .iter()
        .filter(|e| !e.data.off_payroll && e.data.validate().is_err())
        .filter(|e| e.data.end_date.as_deref().and_then(crate::validate::parse_date).is_none_or(|end| end >= today))
        .map(|e| e.id)
        .collect();
    let newest = missing.iter().max()?;
    Some(json!({ "code": "pay_missing", "n": missing.len(), "date": today.to_string(),
                 "key": format!("pay_missing:{newest}"), "href": format!("/c/{cid}/payroll?tab=employees"), "tone": "warn" }))
}

#[derive(Deserialize)]
struct YearQuery {
    year: Option<i32>,
}

/// GET /payroll/wps-compliance?year=: per month, when the wages were due and paid, how late, what is still owed
/// (salaries the bank returned included) and the workers paid below 85% of their wage; the final settlements of the year
/// likewise.
async fn compliance(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<YearQuery>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let today = crate::invoices::today();
    let year = q.year.unwrap_or(today.year());
    if !(2000..=2100).contains(&year) {
        return Err(AppError::field("year", "out_of_range"));
    }
    let (runs, employees) = (load_runs(&st, &ctx).await?, load_employees(&st, &ctx).await?);
    // The ministry's own reading of each month, when the bank connection was asked (`bank.rs`).
    let (checked_at, ministry) = super::bank::ministry_months(&st, &ctx).await?.unzip();
    // Months before the first regular run were paid outside the app: not overdue here.
    let first = runs.iter().filter(|r| r.kind == "regular").map(|r| r.month).min();
    let mut months = Vec::new();
    for m in Month::January as u8..=Month::December as u8 {
        let month = Date::from_calendar_date(year, Month::try_from(m).expect("a month"), 1).expect("a date");
        if month > today {
            break;
        }
        let run = runs.iter().find(|r| r.kind == "regular" && r.month == month);
        let employed = match run {
            Some(r) if r.status != "draft" => r.data.lines.len(),
            _ => regular_workers(&employees, &runs, month).count(),
        };
        let due = payday(month);
        // Registered since the run was approved, they are owed the month as well, until the run that took it is paid.
        let later = paid_late(month, &runs);
        let mut missing: Vec<(Uuid, Decimal)> =
            run.map_or_else(Vec::new, |r| late_joiners(r, &runs, &employees).collect());
        let workers = employed + missing.len() + later.len();
        missing.extend(later.iter().filter(|x| x.2.is_none()).map(|x| (x.0, x.1)));
        let owed: Decimal = missing.iter().map(|x| x.1).sum();
        let last = later.iter().filter_map(|x| x.2).max();
        let last = last.map_or(0, |d| (d - due).whole_days().max(0));
        let late = run.filter(|r| r.all_paid() && missing.is_empty()).map(|r| r.late_days().max(last));
        let open = !missing.is_empty() || regular_unpaid(run, || employed > 0 && first.is_some_and(|f| month >= f));
        let overdue = open && today > due;
        let under: Vec<Uuid> =
            run.map(Run::under_85).unwrap_or_default().into_iter().chain(missing.iter().map(|x| x.0)).collect();
        months.push(json!({
            "month": month_key(month), "due_on": due.to_string(), "employees": workers,
            "missing": missing.len(), "missing_amount": owed, "run_id": run.map(|r| r.id),
            "status": run.map(|r| r.status.as_str()), "paid_on": run.and_then(|r| r.data.paid_on.as_deref()),
            "outstanding": run.filter(|r| r.status != "draft").map(|r| r.outstanding() + owed),
            "late_days": late, "overdue_days": if overdue { (today - due).whole_days() } else { 0 },
            "under_85": under, "wps_ratio": run.and_then(|r| r.wps_ratio(owed)),
            "ministry": ministry.as_ref().and_then(|m| m.get(&month_key(month))),
        }));
    }
    let settlements: Vec<Value> = runs
        .iter()
        .filter(|r| r.data.settlement.is_some() && r.month.year() == year)
        .map(|r| {
            let s = r.data.settlement.as_ref().expect("filtered");
            let overdue = if r.all_paid() { 0 } else { (today - r.due_on()).whole_days().max(0) };
            json!({ "run_id": r.id, "employee_id": s.employee_id, "name": r.data.lines.first().map(|l| &l.name),
                    "last_day": s.last_day, "due_on": r.due_on().to_string(), "status": r.status, "paid_on": r.data.paid_on,
                    "outstanding": r.outstanding(), "late_days": r.late_days(), "overdue_days": overdue })
        })
        .collect();
    Ok(Json(json!({ "year": year, "months": months, "settlements": settlements, "ministry_checked_at": checked_at })))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/payroll/wps-compliance", axum::routing::get(compliance))
}

/// Emails owners and admins (unless payroll is closed to them) once per stage: three days before payday and on
/// payday while the month's regular run is not paid, for companies that ran payroll in the last three months; and
/// once for each final settlement not paid three days before its due date. Counts and dates only.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = crate::invoices::today();
    let mut due: BTreeMap<Uuid, Vec<(String, String)>> = BTreeMap::new();
    let since = months_due(today).first().map_or(today, |m| *m) - Duration::days(92);
    let active: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT company_id FROM payroll_runs WHERE kind = 'regular' AND month >= $1")
            .bind(since)
            .fetch_all(&st.db)
            .await?;
    for company in active {
        for month in months_due(today) {
            let status: Option<String> = sqlx::query_scalar(
                "SELECT status FROM payroll_runs WHERE company_id = $1 AND kind = 'regular' AND month = $2",
            )
            .bind(company)
            .bind(month)
            .fetch_optional(&st.db)
            .await?;
            if status.as_deref() == Some("paid") {
                continue;
            }
            let pay = payday(month);
            let stage = if today >= pay { 0 } else { AHEAD };
            let m = format!("{:02}/{}", u8::from(month.month()), month.year());
            // Housekeeping cannot read sealed employee dates or final salary coverage.
            let text = if status.is_none() {
                format!(
                    "Please check any regular wages still due for {m} by {pay}. Exclude wages already settled on departure.\nيرجى التحقق من أي أجور متبقية لشهر {m} بحلول {pay}، باستثناء الأجور التي سُوّيت عند انتهاء الخدمة."
                )
            } else {
                format!(
                    "Under the Wage Protection System (Ministerial Resolution No. 340 of 2026), the wages of {} {} must be paid \
                 on {pay}. The pay run is not marked as paid yet.\nبموجب نظام حماية الأجور (القرار الوزاري رقم 340 لعام 2026)، يجب دفع أجور {m} في {pay}. لم يتم وضع علامة «مدفوع» على دفعة الأجور هذه بعد.",
                    month.month(),
                    month.year(),
                )
            };
            due.entry(company).or_default().push((format!("payday:{}:{stage}", month_key(month)), text));
        }
    }
    let settlements = sqlx::query(
        "SELECT id, company_id, due_on FROM payroll_runs WHERE kind = 'settlement' AND status <> 'paid' AND due_on <= $1",
    )
    .bind(today + Duration::days(AHEAD))
    .fetch_all(&st.db)
    .await?;
    for r in &settlements {
        let (id, on): (Uuid, Date) = (r.get("id"), r.get("due_on"));
        let text = format!(
            "A final settlement is due by {on} (Federal Decree-Law No. 33 of 2021, Arts. 15 and 53) and is not marked as paid yet.\n\
             التسوية النهائية مستحقة بحلول {on} (المرسوم القانوني الاتحادي رقم 33 لعام 2021، المادتان 15 و53) ولم يتم وضع علامة «مدفوع» عليها بعد."
        );
        due.entry(r.get("company_id")).or_default().push((format!("settlement:{id}"), text));
    }
    let mut sent = 0;
    for (company, items) in due {
        let done: Vec<String> = sqlx::query_scalar("SELECT stage FROM payroll_reminders WHERE company_id = $1")
            .bind(company)
            .fetch_all(&st.db)
            .await?;
        // A payday reminder on the day itself replaces the one three days before.
        let fresh: Vec<&(String, String)> = items
            .iter()
            .filter(|(k, _)| {
                !done.contains(k) && !(k.ends_with(":3") && done.contains(&format!("{}0", &k[..k.len() - 1])))
            })
            .collect();
        if fresh.is_empty() {
            continue;
        }
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'payroll' IS DISTINCT FROM 'none')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let body = format!(
            "{}\n\nOpen Fiscenvo, then Payroll. / افتح برنامج Fiscenvo، ثم اختر «Payroll» (كشوف الرواتب).{}",
            fresh.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n\n"),
            crate::mail::FOOTER
        );
        // Without a mail server (or anyone to tell) the stage is not spent: it goes out once mail is set up.
        if to.is_empty() || !crate::mail::send_later(st, to, "Payroll due / مستحقات الرواتب".into(), body)
        {
            continue;
        }
        sent += 1;
        let keys: Vec<String> = fresh
            .iter()
            .flat_map(|(k, _)| {
                // The day's reminder also spends the one before it.
                let earlier = k.strip_suffix(":0").map(|m| format!("{m}:{AHEAD}"));
                std::iter::once(k.clone()).chain(earlier)
            })
            .collect();
        sqlx::query(
            "INSERT INTO payroll_reminders (company_id, stage) SELECT $1, unnest($2::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(company)
        .bind(&keys)
        .execute(&st.db)
        .await?;
        crate::audit(&st.db, Some(company), None, "payroll.due_reminder", json!({ "reminders": fresh.len() }), "")
            .await;
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::{Returned, RunData, RunLine};
    use rust_decimal::Decimal;
    use time::macros::date;

    fn run(month: Date, status: &str) -> Run {
        Run {
            id: Uuid::nil(),
            month,
            status: status.into(),
            kind: "regular".into(),
            data: RunData::default(),
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn codes(v: &[Value]) -> Vec<&str> {
        v.iter().map(|n| n["code"].as_str().unwrap()).collect()
    }

    #[test]
    fn payday_is_the_first_of_the_next_month() {
        assert_eq!(payday(date!(2026 - 11 - 01)), date!(2026 - 12 - 01));
        assert_eq!(payday(date!(2026 - 12 - 01)), date!(2027 - 01 - 01));
        // October's wages were due on 1 November; November's four days before 1 December are not yet.
        assert_eq!(months_due(date!(2026 - 11 - 27)), vec![date!(2026 - 10 - 01)]);
        assert_eq!(months_due(date!(2026 - 11 - 28)), vec![date!(2026 - 10 - 01), date!(2026 - 11 - 01)]);
        assert_eq!(months_due(date!(2026 - 12 - 03)), vec![date!(2026 - 11 - 01)]);
    }

    #[test]
    fn a_returned_salary_is_owed_until_it_is_paid_again() {
        // Two workers due 10,000 each, paid on 28 November; one salary comes back and goes out again on 4 December.
        let ids = [Uuid::now_v7(), Uuid::now_v7()];
        let ten = Decimal::from(10_000);
        let line = |id: Uuid| RunLine {
            employee_id: id,
            paid_fixed: Some(ten),
            start: "2026-11-01".into(),
            end: "2026-11-30".into(),
            ..Default::default()
        };
        let moved = |date: &str, amount: Decimal| Returned {
            employee_id: ids[0],
            date: date.into(),
            amount,
            ..Default::default()
        };
        let mut r = run(date!(2026 - 11 - 01), "paid");
        r.data.lines = ids.map(line).to_vec();
        r.data.paid_on = Some("2026-11-28".into());
        let state = |r: &Run| (r.under_85(), r.wps_ratio(Decimal::ZERO), r.outstanding(), r.late_days(), r.all_paid());
        let whole = (Vec::new(), Some(Decimal::ONE_HUNDRED), Decimal::ZERO, 0, true);
        assert_eq!(state(&r), whole);
        r.data.returns.push(moved("2026-11-30", ten));
        assert_eq!(state(&r), (vec![ids[0]], Some(Decimal::from(50)), ten, 0, false));
        let n = due_notices(Uuid::nil(), std::slice::from_ref(&r), |_| false, date!(2026 - 12 - 03));
        assert_eq!((codes(&n), n[0]["n"].as_i64()), (vec!["payroll_late"], Some(2)));
        // Paid again three days after 1 December; the replacement undone, the salary is owed as before.
        r.data.returns.push(moved("2026-12-04", -ten));
        assert_eq!(state(&r), (Vec::new(), Some(Decimal::ONE_HUNDRED), Decimal::ZERO, 3, true));
        r.data.returns.pop();
        assert_eq!(state(&r), (vec![ids[0]], Some(Decimal::from(50)), ten, 0, false));
    }

    #[test]
    fn the_bell_reminds_until_the_run_is_paid() {
        let cid = Uuid::nil();
        let (oct, nov) = (date!(2026 - 10 - 01), date!(2026 - 11 - 01));
        // An approved November run still unpaid on 28 November: due on 1 December (October was paid).
        let n = due_notices(cid, &[run(oct, "paid"), run(nov, "approved")], |_| true, date!(2026 - 11 - 28));
        assert_eq!((codes(&n), n[0]["date"].as_str()), (vec!["payroll_due"], Some("2026-12-01")));
        // Nobody employed in October: only November's.
        let history = [run(date!(2026 - 09 - 01), "paid")];
        assert_eq!(codes(&due_notices(cid, &history, |m| m >= nov, date!(2026 - 11 - 28))), vec!["payroll_due"]);
        // No November run while people are employed; after payday it is late, by the days since.
        let n = due_notices(cid, &[run(oct, "paid")], |_| true, date!(2026 - 12 - 03));
        assert_eq!((codes(&n), n[0]["n"].as_i64()), (vec!["payroll_late"], Some(2)));
        // Paid, nobody employed, or payroll never run here: nothing.
        assert!(due_notices(cid, &[run(nov, "paid")], |_| true, date!(2026 - 12 - 03)).is_empty());
        assert!(due_notices(cid, &[run(oct, "paid")], |_| false, date!(2026 - 12 - 03)).is_empty());
        assert!(due_notices(cid, &[], |_| true, date!(2026 - 12 - 03)).is_empty());
        // The first run here is December's: November was paid elsewhere.
        assert!(due_notices(cid, &[run(date!(2026 - 12 - 01), "paid")], |_| true, date!(2026 - 12 - 29)).is_empty());
    }
}
