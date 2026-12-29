//! Payslips (docs/PAYROLL.md "Payslips"): one employee's line of an approved or paid run as a bilingual statement,
//! made from the line as it was booked (no pay is stored twice). Payroll downloads them and emails each employee an
//! encrypted share link (`sales::new_share`: the key is only in the link); employees download their own in
//! self-service (`people/me/payslips`).
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::settlement::aed;
use super::{EmployeeData, Run, RunLine, load_employees, load_run, load_runs, month_key};
use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::pdf::bi;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payroll/runs/{id}/payslips/send", post(send))
        .route("/api/companies/{cid}/payroll/runs/{id}/payslips/{employee_id}", get(download))
}

fn deduction_label(kind: &str) -> String {
    match kind {
        "loan" => bi("Loan instalment", "أقساط القرض"),
        "advance" => bi("Salary advance recovered", "استرداد سلفة الراتب"),
        "absence" => bi("Absence", "الغياب"),
        "penalty" => bi("Penalty", "الغرامة"),
        "overpayment" => bi("Overpaid wages recovered", "استرداد الأجور الزائدة المدفوعة"),
        "damage" => bi("Damage", "الأضرار"),
        "iloe_fine" => bi("Unemployment insurance (ILOE) fine", "غرامة التأمين ضد البطالة (ILOE)"),
        _ => bi("Other deduction", "خصم آخر"),
    }
}

/// The wages of earlier months line `l` pays, a row each.
pub(super) fn earlier_wages(l: &RunLine) -> impl Iterator<Item = (String, String)> {
    l.arrears.iter().map(|a| (bi(&format!("Wages of {}", a.month), &format!("أجور {}", a.month)), aed(a.amount)))
}

/// The payslip of line `l` of `run`: the period, every earning and deduction, net pay, how and when it is paid, and
/// the leave balance its approval counted. Earnings add up to the line's gross pay and deductions to its deductions.
/// `e`: the employee as now, for what the line does not keep.
fn rows(company: &str, run: &Run, l: &RunLine, e: Option<&EmployeeData>) -> Vec<(String, String)> {
    let gap = || (String::new(), String::new());
    // Below 0: a pension share given back.
    let less = |d: Decimal| format!("{} {}", if d < Decimal::ZERO { "+" } else { "-" }, aed(d.abs()));
    let mut r = vec![
        (bi("Employer", "صاحب العمل"), company.to_string()),
        (bi("Employee", "الموظف"), l.name.clone()),
        (bi("Labour card number", "رقم بطاقة العمل"), l.person_id.clone()),
    ];
    if let Some(title) = e.and_then(|e| e.designation.clone()) {
        r.push((bi("Job title", "المسمى الوظيفي"), title));
    }
    r.push((bi("Pay period", "فترة الدفع"), format!("{} – {}", l.start, l.end)));
    // A settlement pays only the days its salary covers: the month's own run paid the others.
    let paid_days = run.data.settlement.as_ref().map_or(l.days().saturating_sub(l.leave_days), |s| s.salary_days);
    if paid_days > 0 || run.data.settlement.is_none() {
        r.push((bi("Days paid", "الأيام المدفوعة"), paid_days.to_string()));
    }
    if l.leave_days > 0 {
        r.push((bi("Unpaid leave days", "أيام الإجازة غير المدفوعة الأجر"), l.leave_days.to_string()));
    }
    r.push(gap());
    match &run.data.settlement {
        Some(s) => r.extend(super::settlement::entitlements(s)),
        None => {
            let paid = l.fixed_paid();
            let pay = l.pay();
            let fixed = pay.fixed();
            let basic = if fixed.is_zero() { Decimal::ZERO } else { round2(paid * pay.basic / fixed) };
            r.push((bi("Basic salary", "الراتب الأساسي"), aed(basic)));
            // Lines from before the allowances were kept on them: the employee's, while their pay is still the line's.
            let allowances = match l.allowances {
                Some(_) => Some([pay.housing, pay.transport, pay.other_allowances]),
                None => e
                    .filter(|e| e.basic == l.basic && e.fixed() == l.fixed)
                    .map(|e| [e.housing, e.transport, e.other_allowances]),
            };
            let parts = allowances.map(|[housing, transport, other]| {
                [
                    (bi("Housing allowance", "بدل السكن"), housing),
                    (bi("Transport allowance", "بدل النقل"), transport),
                    (bi("Other allowances", "البدلات الأخرى"), other),
                ]
            });
            let mut left = paid - basic;
            match parts {
                Some(parts) => {
                    let parts: Vec<_> = parts.into_iter().filter(|p| !p.1.is_zero()).collect();
                    for (k, (label, monthly)) in parts.iter().enumerate() {
                        // The last allowance takes the rounding, so the rows add up to the fixed pay paid.
                        let x = if k + 1 == parts.len() { left } else { round2(paid * monthly / fixed) };
                        left -= x;
                        r.push((label.clone(), aed(x)));
                    }
                }
                None if !left.is_zero() => r.push((bi("Fixed allowances", "البدلات الثابتة"), aed(left))),
                None => {}
            }
            let overtime = l.attendance.as_ref().map_or(Decimal::ZERO, |a| a.overtime);
            if !overtime.is_zero() {
                let minutes = l.attendance.as_ref().map_or(0, |a| a.overtime_minutes);
                let hours = (Decimal::from(minutes) / Decimal::from(60)).round_dp(2).normalize();
                r.push((
                    bi(&format!("Overtime, {hours} hours"), &format!("ساعات العمل الإضافية، {hours} ساعة")),
                    aed(overtime),
                ));
            }
            let other = l.variable - overtime - l.arrears_paid();
            if !other.is_zero() {
                r.push((bi("Other variable pay", "الأجور المتغيرة الأخرى"), aed(other)));
            }
            if let Some(x) = &l.leave_encashment {
                let days = x.days.normalize();
                r.push((
                    bi(&format!("Leave encashment, {days} days"), &format!("تحويل الإجازات إلى أموال، {days} يومًا")),
                    aed(x.amount),
                ));
            }
            if !l.air_ticket.is_zero() {
                r.push((bi("Air ticket", "تذكرة طيران"), aed(l.air_ticket)));
            }
        }
    }
    r.extend(earlier_wages(l));
    r.push((bi("Gross pay", "الراتب الإجمالي"), aed(l.gross())));
    r.push(gap());
    let mut counted = Decimal::ZERO;
    for d in &l.deduction_items {
        let label = deduction_label(&d.kind);
        let label =
            d.note.as_deref().filter(|n| !n.trim().is_empty()).map_or(label.clone(), |n| format!("{label}: {n}"));
        r.push((label, less(d.amount)));
        counted += d.amount;
    }
    if let Some((_, _, p)) = l.contributions().next() {
        let taken = l.pension_share() - l.pension_carried.max(Decimal::ZERO);
        r.push((format!("{} ({})", bi("Pension contribution", "مساهمات التقاعد"), p.scheme), less(taken)));
        counted += taken;
    }
    if l.pension_carried < Decimal::ZERO {
        r.push((
            bi("Earlier pension contributions paid by the employer", "مساهمات تقاعد سابقة دفعها صاحب العمل"),
            less(-l.pension_carried),
        ));
        counted -= l.pension_carried;
    }
    if let Some(a) = l.attendance.as_ref().filter(|a| !a.deductions.is_zero()) {
        r.push((
            bi("Half-pay sick and maternity days", "أيام الإجازة المرضية وإجازة الأمومة بنصف الأجر"),
            less(a.deductions),
        ));
        counted += a.deductions;
    }
    if let Some(a) = l.attendance.as_ref().filter(|a| !a.overpaid.is_zero()) {
        r.push((
            bi("Unpaid and half-pay days of earlier months", "أيام غير مدفوعة وأيام بنصف الأجر من أشهر سابقة"),
            less(a.overpaid),
        ));
        counted += a.overpaid;
    }
    // Lines from before typed deductions hold only their total.
    if l.deductions != counted {
        r.push((deduction_label("other"), less(l.deductions - counted)));
    }
    r.push((bi("Total deductions", "إجمالي الخصومات"), less(l.deductions)));
    r.push((bi("Net pay", "الراتب الصافي"), aed(l.net())));
    if l.pension_carried > Decimal::ZERO {
        r.push((
            bi(
                "Pension contribution the employer paid for you, to give back",
                "مساهمة تقاعد دفعها صاحب العمل عنك، مستحقة الرد",
            ),
            aed(l.pension_carried),
        ));
    }
    r.push(gap());
    match &run.data.paid_on {
        Some(on) => r.push((bi("Paid on", "تم الدفع في"), on.clone())),
        None => r.push((bi("Due on", "مستحق في"), run.due_on().to_string())),
    }
    let account = l.iban.get(l.iban.len().saturating_sub(4)..).unwrap_or_default();
    r.push((bi("Paid to", "مدفوع إلى"), format!("{} · ****{account}", l.routing_code)));
    // Days earned in the first six months are provided for, but are no balance yet (Decree-Law 33/2021 Art. 29(1)(b)).
    // Unpaid days are none of those months (`Provision.waiting`).
    let half_year = l.service.and_then(|s| crate::sales::add_months(s.joining, 6));
    let balance = half_year.is_none_or(|d| l.period().1.next_day().is_some_and(|next| d <= next));
    if let Some(days) = l.provision.as_ref().filter(|p| balance && !p.waiting).and_then(|p| p.leave_days) {
        r.push((
            bi("Annual leave balance at the month end, days", "رصيد الإجازة السنوية في نهاية الشهر، بالأيام"),
            days.to_string(),
        ));
    }
    r
}

fn title(run: &Run) -> (String, Vec<String>) {
    let what = match run.data.settlement {
        Some(_) => bi("Final settlement", "التسوية النهائية"),
        None => bi("Salary month", "شهر الراتب"),
    };
    (bi("Salary slip", "كشوف الرواتب"), vec![format!("{what}: {}", month_key(run.month))])
}

/// The line of `employee` on an approved or paid run; a draft has no payslip (404, like a run they are not on).
fn line(run: &Run, employee: Uuid) -> AppResult<&RunLine> {
    run.data.lines.iter().find(|l| l.employee_id == employee && run.status != "draft").ok_or_else(AppError::not_found)
}

/// The payslip PDF of `employee` on `run`, with its file name.
async fn pdf(st: &AppState, ctx: &CompanyCtx, run: &Run, employee: Uuid) -> AppResult<(String, Vec<u8>)> {
    let l = line(run, employee)?;
    let e = super::load_employee(st, ctx, employee).await.ok().map(|e| e.data);
    let company = ctx.profile(&st.db).await?.legal_name;
    let (title, intro) = title(run);
    let pdf =
        crate::pdf::letter(&title, &intro, &rows(&company, run, l, e.as_ref()), &[]).map_err(AppError::internal)?;
    Ok((format!("payslip-{}-{}.pdf", month_key(run.month), l.person_id), pdf))
}

/// GET /payroll/runs/:id/payslips/:employee_id: one employee's payslip PDF.
async fn download(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, employee)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    let (name, pdf) = pdf(&st, &ctx, &run, employee).await?;
    ctx.audit(&st.db, "payroll.payslip_downloaded", json!({ "run_id": id, "employee_id": employee })).await;
    Ok(crate::io::download("application/pdf", name, pdf))
}

/// The approved and paid runs that pay `employee`, newest first, for self-service.
pub(crate) async fn list(st: &AppState, ctx: &CompanyCtx, employee: Uuid) -> AppResult<Vec<Value>> {
    Ok(load_runs(st, ctx)
        .await?
        .iter()
        .filter(|r| r.status != "draft")
        .filter_map(|r| {
            let l = r.data.lines.iter().find(|l| l.employee_id == employee)?;
            Some(json!({ "run_id": r.id, "month": month_key(r.month), "kind": r.kind, "status": r.status,
                         "paid_on": r.data.paid_on, "gross": l.gross(), "deductions": l.deductions, "net": l.net() }))
        })
        .collect())
}

/// An employee's own payslip of run `id` (self-service: 404 for a draft or a run that does not pay them).
pub(crate) async fn own(st: &AppState, ctx: &CompanyCtx, employee: Uuid, id: Uuid) -> AppResult<(String, Vec<u8>)> {
    let run = load_run(st, ctx, id).await?;
    pdf(st, ctx, &run, employee).await
}

/// POST /payroll/runs/:id/payslips/send: emails every employee of an approved or paid run a link to their payslip,
/// encrypted with a key only the link holds (90 days, like document links). Employees without an email address
/// (work, personal or their login's) are listed as skipped.
async fn send(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    // Mail leaves the company: an API token needs the full scope (`integrations::http_access`).
    let run = load_run(&st, &ctx, id).await?;
    if run.status == "draft" {
        return Err(AppError::conflict("not_approved", "Approve the run before sending payslips"));
    }
    let mailer = crate::smtp::mailer(&st, &ctx).await?.ok_or_else(|| {
        AppError::conflict("email_disabled", "No SMTP server is configured for this company or this server")
    })?;
    // Each send mails every employee of the run: a few an hour are plenty.
    st.guard.hit(&format!("payslips-send:{}", ctx.id), 10, 3600).await?;
    let to = crate::people::emails(&st, &ctx).await?;
    let employees = load_employees(&st, &ctx).await?;
    let profile = ctx.profile(&st.db).await?;
    let company = &profile.legal_name;
    let (title, intro) = title(&run);
    let month = month_key(run.month);
    // Every link is made before the first email leaves: a request that has to be retried mails nobody twice.
    let (mut letters, mut skipped) = (Vec::new(), Vec::new());
    for l in &run.data.lines {
        let Some(address) = to.get(&l.employee_id) else {
            skipped.push(json!({ "employee_id": l.employee_id, "name": l.name }));
            continue;
        };
        let e = employees.iter().find(|e| e.id == l.employee_id).map(|e| &e.data);
        let snapshot = json!({ "v": 1, "kind": "payslip", "title": title, "intro": intro,
                               "rows": rows(company, &run, l, e), "created_at": crate::rfc3339(OffsetDateTime::now_utc()) });
        let url = crate::sales::new_share(&st, &ctx, "payslip", run.id, &snapshot).await?;
        let body = format!(
            "Your salary slip from {company} for {month} is ready. Open it with this link, valid for 90 days. It is \
             encrypted, and only this link opens it:\n{url}\n\n\
             كشوف راتبك من {company} عن {month} جاهزة. افتحها عبر هذا الرابط، الذي يظل صالحًا لمدة 90 يومًا. وهي مشفرة، ولا يمكن فتحها إلا عبر هذا الرابط:\n{url}{}",
            crate::mail::FOOTER
        );
        let subject = format!("Your salary slip for {month} / كشوف راتبك لـ {month}");
        letters.push((address.clone(), subject, body));
    }
    let sent = letters.len();
    for (address, subject, body) in letters {
        let letter = crate::mail::Outgoing::from_company(&ctx, &profile, address, subject, body);
        crate::mail::send_later_full(Some(mailer.clone()), letter);
    }
    ctx.audit(&st.db, "payroll.payslips_sent", json!({ "run_id": id, "sent": sent, "skipped": skipped.len() })).await;
    Ok(Json(json!({ "sent": sent, "skipped": skipped })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::{Applied, Arrears, Deduction, RunData, pension, provisions};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn amount(v: &str) -> Decimal {
        let neg = v.starts_with("- ");
        let n = d(&v.trim_start_matches("- ").trim_start_matches("AED ").replace(',', ""));
        if neg { -n } else { n }
    }

    fn sample() -> (Run, EmployeeData) {
        let e = EmployeeData {
            name: "Ravi Kumar".into(),
            designation: Some("Accountant".into()),
            basic: d("6000"),
            housing: d("2000"),
            transport: d("500"),
            ..Default::default()
        };
        let mut l = RunLine {
            employee_id: Uuid::now_v7(),
            name: e.name.clone(),
            person_id: "12345678".into(),
            routing_code: "803320101".into(),
            iban: "AE070331234567890123456".into(),
            basic: e.basic,
            fixed: e.fixed(),
            variable: d("900"),
            arrears: vec![Arrears { month: "2026-10".into(), amount: d("200"), ..Default::default() }],
            leave_days: 1,
            start: "2026-11-01".into(),
            end: "2026-11-30".into(),
            attendance: Some(Applied { overtime: d("450.50"), overtime_minutes: 750, ..Default::default() }),
            leave_encashment: Some(provisions::Encashment { days: d("4"), amount: d("1133.33") }),
            air_ticket: d("2400"),
            pension: Some(pension::Contribution {
                scheme: "gpssa_2023".into(),
                employee: d("660"),
                ..Default::default()
            }),
            provision: Some(provisions::Provision { leave_days: Some(d("12.5")), ..Default::default() }),
            ..Default::default()
        };
        l.deduction_items = vec![Deduction {
            kind: "iloe_fine".into(),
            amount: d("400"),
            loan_id: None,
            note: Some("MoHRE 2026/123".into()),
        }];
        l.recompute();
        let run = Run {
            id: Uuid::now_v7(),
            month: time::macros::date!(2026 - 11 - 01),
            status: "approved".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![l], ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        (run, e)
    }

    #[test]
    fn a_payslip_adds_up_to_its_run_line() {
        let (run, e) = sample();
        let l = &run.data.lines[0];
        let rows = rows("Falcon Trading LLC", &run, l, Some(&e));
        let at =
            |en: &str| rows.iter().position(|(k, _)| k.starts_with(en)).unwrap_or_else(|| panic!("{en}: {rows:?}"));
        let (gross, total, net) = (at("Gross pay"), at("Total deductions"), at("Net pay"));
        // Earnings between the days and the gross; deductions between the gross and their total.
        let earnings: Decimal = rows[at("Basic salary")..gross].iter().map(|r| amount(&r.1)).sum();
        let deductions: Decimal = rows[gross + 2..total].iter().map(|r| amount(&r.1)).sum();
        assert_eq!(earnings, l.gross());
        assert_eq!(
            (amount(&rows[gross].1), -deductions, -amount(&rows[total].1)),
            (l.gross(), l.deductions, l.deductions)
        );
        assert_eq!(amount(&rows[net].1), l.net());
        // 8,500 × 29/30 = 8,216.67: basic 5,800.00, housing 1,933.33, transport the rest (483.34).
        assert_eq!(rows[at("Basic salary")].1, "AED 5,800.00");
        assert_eq!(rows[at("Transport allowance")].1, "AED 483.34");
        assert!(rows[at("Overtime, 12.5 hours")].1.ends_with("450.50"));
        assert_eq!(
            (rows[at("Wages of 2026-10")].1.as_str(), rows[at("Other variable pay")].1.as_str()),
            ("AED 200.00", "AED 249.50")
        );
        assert!(rows[at("Unemployment insurance (ILOE) fine")].0.ends_with(": MoHRE 2026/123"));
        assert_eq!(rows[at("Paid to")].1, "803320101 · ****3456");
        assert_eq!(rows[at("Annual leave balance")].1, "12.5");
        // Joined 1 June: a balance from six months on. A day later the days are provided for only.
        for (joined, shown) in [("2026-06-01", true), ("2026-06-02", false)] {
            let service = EmployeeData { joining_date: joined.into(), ..Default::default() }.service();
            let rows = super::rows("Falcon Trading LLC", &run, &RunLine { service, ..l.clone() }, Some(&e));
            assert_eq!(rows.iter().any(|(k, _)| k.starts_with("Annual leave balance")), shown, "{joined}");
        }
        // The SIF pays the net: its fixed and variable amounts add up to the payslip's net pay.
        let (fixed, variable) = l.sif_amounts();
        assert_eq!(fixed + variable, amount(&rows[net].1));
        // Within the six months once the unpaid days are left out: the days cannot be taken yet.
        let mut early = l.clone();
        early.provision.as_mut().unwrap().waiting = true;
        let rows = super::rows("Falcon Trading LLC", &run, &early, Some(&e));
        assert!(!rows.iter().any(|(k, _)| k.starts_with("Annual leave balance")), "{rows:?}");
        // Pay split otherwise since: a line keeps its own split; one from before it was kept shows the allowances together,
        // still adding up.
        let moved = EmployeeData { housing: d("2500"), transport: d("0"), ..e.clone() };
        let own = RunLine { allowances: Some([d("2000"), d("500"), d("0")]), ..l.clone() };
        let rows = super::rows("Falcon Trading LLC", &run, &own, Some(&moved));
        assert!(rows.iter().any(|(k, v)| k.starts_with("Housing") && v == "AED 1,933.33"), "{rows:?}");
        let raised = EmployeeData { housing: d("2500"), ..e };
        let rows = super::rows("Falcon Trading LLC", &run, l, Some(&raised));
        assert!(rows.iter().any(|(k, v)| k.starts_with("Fixed allowances") && v == "AED 2,416.67"), "{rows:?}");
    }

    /// Basic 10,000 and housing 4,000, the basic 16,000 from 16 December: 13,096.77 and 4,000 of 17,096.77.
    #[test]
    fn a_changed_pay_is_shown_by_its_days() {
        let (mut run, e) = sample();
        let pay = |from: &str, basic: &str| crate::payroll::pay::Pay {
            from: Some(from.into()),
            basic: d(basic),
            housing: d("4000"),
            ..Default::default()
        };
        let l = RunLine {
            basic: d("16000"),
            fixed: d("20000"),
            allowances: Some([d("4000"), d("0"), d("0")]),
            pay_parts: vec![pay("2026-12-01", "10000"), pay("2026-12-16", "16000")],
            start: "2026-12-01".into(),
            end: "2026-12-31".into(),
            leave_days: 0,
            ..run.data.lines[0].clone()
        };
        run.month = time::macros::date!(2026 - 12 - 01);
        let rows = rows("Falcon Trading LLC", &run, &l, Some(&e));
        let at = |en: &str| rows.iter().find(|(k, _)| k.starts_with(en)).map(|r| r.1.as_str());
        assert_eq!((at("Basic salary"), at("Housing")), (Some("AED 13,096.77"), Some("AED 4,000.00")));
    }

    /// A settlement states the days its own salary covers: none when the month's run paid them.
    #[test]
    fn a_settlements_payslip_counts_its_salary_days() {
        let (mut run, e) = sample();
        let days = |run: &Run| {
            let rows = rows("Falcon Trading LLC", run, &run.data.lines[0], Some(&e));
            rows.into_iter().find(|(k, _)| k.starts_with("Days paid")).map(|r| r.1)
        };
        assert_eq!(days(&run).as_deref(), Some("29"));
        let settlement = |salary_days| crate::payroll::settlement::Settlement {
            salary_days,
            last_day: "2026-10-15".into(),
            ..Default::default()
        };
        run.data.settlement = Some(settlement(0));
        assert_eq!(days(&run), None);
        run.data.settlement = Some(settlement(15));
        assert_eq!(days(&run).as_deref(), Some("15"));
    }

    /// The pension share the pay could not carry, and one given back, keep the slip's deductions adding up.
    #[test]
    fn a_payslip_shows_carried_pension_shares() {
        let (mut run, e) = sample();
        for carried in ["454.84", "-100"] {
            let l = &mut run.data.lines[0];
            l.pension_carried = d(carried);
            l.recompute();
            let l = &run.data.lines[0];
            let rows = rows("Falcon Trading LLC", &run, l, Some(&e));
            assert!(!rows.iter().any(|(k, _)| k.starts_with("Other deduction")), "{rows:?}");
            let owed = rows.iter().find(|(k, _)| k.contains("to give back")).map(|r| r.1.as_str());
            assert_eq!(owed, (carried == "454.84").then_some("AED 454.84"));
        }
    }

    #[test]
    fn a_payslip_pdf_carries_shaped_arabic() {
        let (run, e) = sample();
        let (title, intro) = title(&run);
        let pdf =
            crate::pdf::letter(&title, &intro, &rows("Falcon Trading LLC", &run, &run.data.lines[0], Some(&e)), &[])
                .unwrap();
        // The text is drawn as shaped glyph runs, and the font's map back to text holds the Arabic letters (meem,
        // alef, teh: U+0645, U+0627, U+062A).
        let mut budget = 50_000_000;
        let text: String = crate::pdf::streams(&pdf)
            .filter_map(|(d, data)| crate::pdf::decode(&d, data, &mut budget))
            .map(|b| String::from_utf8_lossy(&b).to_uppercase())
            .collect();
        for letter in ["0645", "0627", "062A"] {
            assert!(text.contains(&format!("<{letter}>")), "U+{letter} in a ToUnicode map");
        }
    }
}
