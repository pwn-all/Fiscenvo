//! A payroll register from another payroll system becomes a draft payroll run, so the usual approval,
//! WPS salary file and ledger postings apply. The browser parses the file (CSV or XLSX) and maps the
//! columns; here every row is matched to an employee and validated. Unknown people can be created
//! from the register when it carries their WPS details. See docs/PAYROLL.md, "Importing a register".
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Employee, EmployeeData, Run, RunData, RunLine, load_employees, month_bounds, month_key, parse_month,
    update_settings,
};
use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};

const MAX_ROWS: usize = 2000;

/// A saved column mapping: which register column feeds which field.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    /// Field → column header in the register.
    pub columns: BTreeMap<String, String>,
    /// How ambiguous dates are read: "DMY", "MDY" or "YMD".
    pub date_format: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct PresetsIn {
    presets: Vec<Preset>,
}

pub async fn put_presets(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<PresetsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if req.presets.len() > 20 {
        e.add("presets", "too_long");
    }
    for (i, p) in req.presets.iter().enumerate() {
        e.text(&format!("presets.{i}.name"), &p.name, 1, 60);
        if p.columns.len() > 40 || p.columns.iter().any(|(k, c)| k.len() > 40 || c.chars().count() > 100) {
            e.add(format!("presets.{i}.columns"), "invalid");
        }
        if !["", "DMY", "MDY", "YMD"].contains(&p.date_format.as_str()) {
            e.add(format!("presets.{i}.date_format"), "invalid");
        }
    }
    e.finish()?;
    let s = update_settings(&st, &ctx, |s| s.import_presets = req.presets).await?;
    ctx.audit(&st.db, "payroll.import_presets_saved", json!({ "presets": s.import_presets.len() })).await;
    Ok(Json(json!({ "presets": s.import_presets })))
}

/// One register line, already mapped to our fields by the browser. Amounts are what the payroll
/// system paid for the month (pro rata and net of unpaid leave).
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct RowIn {
    // Who: the first of these that matches an existing employee wins.
    employee_id: Option<Uuid>,
    person_id: Option<String>,
    emirates_id: Option<String>,
    iban: Option<String>,
    name: Option<String>,
    // Pay.
    basic: Decimal,
    housing: Decimal,
    transport: Decimal,
    other_allowances: Decimal,
    /// Overtime, bonus, commission.
    overtime: Decimal,
    deductions: Decimal,
    /// The register's net pay, checked against the components when given.
    net: Option<Decimal>,
    employer_costs: Decimal,
    leave_days: u32,
    start: Option<String>,
    end: Option<String>,
    // Only to create an employee the register does not match.
    nationality: Option<String>,
    joining_date: Option<String>,
    routing_code: Option<String>,
    designation: Option<String>,
    /// Contractual monthly fixed pay of a new employee whose row covers part of the month (joiner or
    /// leaver) or unpaid days: the row's amounts are what was paid, so they cannot be the contract.
    monthly_gross: Option<Decimal>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct ExpectedRun {
    month: String,
    id: Option<Uuid>,
    updated_at: Option<String>,
}

impl ExpectedRun {
    fn new(month: time::Date, draft: Option<(Uuid, time::OffsetDateTime)>) -> Self {
        Self {
            month: month_key(month),
            id: draft.map(|(id, _)| id),
            updated_at: draft.map(|(_, at)| crate::rfc3339(at)),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ImportIn {
    month: String,
    rows: Vec<RowIn>,
    dry_run: bool,
    expected_run: Option<ExpectedRun>,
    /// Create the employees the register names but the company does not have yet.
    create_unknown: bool,
}

fn clean(s: &Option<String>) -> Option<String> {
    s.as_deref().map(v::compact_upper).filter(|x| !x.is_empty())
}

/// The employee a row for the days `from`..=`to` means, by employee id, labour card (person) number, Emirates ID or IBAN;
/// by exact name only when the row has none of those. Someone hired again has a record of each service, so of several
/// records the ones employed in these days count first. Never a guess: identifiers that point at different
/// employees, or a name or identifier shared by several, are an error. `Ok(None)`: nobody matches, or only somebody who
/// left before and joined again on the row's joining date.
fn find(
    employees: &[Employee],
    r: &RowIn,
    (from, to): (time::Date, time::Date),
) -> Result<Option<(usize, &'static str)>, &'static str> {
    let active = |i: &usize| employees[*i].data.active_in(from, to).is_some();
    let all = |f: &dyn Fn(&Employee) -> bool| {
        let mut hits: Vec<usize> = employees.iter().enumerate().filter(|(_, e)| f(e)).map(|(i, _)| i).collect();
        if hits.iter().any(active) {
            hits.retain(active);
        }
        hits
    };
    let joined = r.joining_date.as_deref().and_then(v::parse_date);
    let again = |i: usize| {
        let end = employees[i].data.end_date.as_deref().and_then(v::parse_date);
        !active(&i) && end.zip(joined).is_some_and(|(end, joined)| end < joined)
    };
    if let Some(id) = r.employee_id {
        return Ok(employees.iter().position(|e| e.id == id).map(|i| (i, "employee_id")));
    }
    let person = clean(&r.person_id).map(|p| p.trim_start_matches('0').to_string());
    let eid = clean(&r.emirates_id).map(|x| x.replace('-', ""));
    let iban = clean(&r.iban);
    let mut hits: Vec<(Vec<usize>, &'static str)> = Vec::new();
    if let Some(p) = &person {
        hits.push((all(&|e| e.data.person_id.trim_start_matches('0') == p), "person_id"));
    }
    if let Some(x) = &eid {
        hits.push((all(&|e| e.data.emirates_id.as_deref() == Some(x.as_str())), "emirates_id"));
    }
    if let Some(x) = &iban {
        hits.push((all(&|e| &e.data.iban == x), "iban"));
    }
    if !hits.is_empty() {
        // An identifier only an earlier record of the same person has, an old IBAN say, says nothing against today's.
        let now = hits.iter().flat_map(|(m, _)| m).copied().find(|i| active(i));
        for (m, _) in &mut hits {
            m.retain(|i| active(i) || now.is_none_or(|n| employees[n].data.one_person(&employees[*i].data).is_none()));
        }
        let mut found = hits.iter().flat_map(|(m, _)| m).peekable();
        if found.peek().is_some() && found.all(|i| again(*i)) {
            return Ok(None);
        }
        if hits.iter().any(|(m, _)| m.len() > 1) {
            return Err("ambiguous");
        }
        let found: Vec<(usize, &'static str)> =
            hits.iter().filter_map(|(m, how)| m.first().map(|i| (*i, *how))).collect();
        return match found.first() {
            None => Ok(None), // identifiers given, none known: a new person, not a name guess
            Some(&(i, how)) if found.iter().all(|(j, _)| *j == i) => Ok(Some((i, how))),
            Some(_) => Err("conflicting_ids"),
        };
    }
    let Some(name) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { return Ok(None) };
    match all(&|e| e.data.name.trim().eq_ignore_ascii_case(name)).as_slice() {
        [] => Ok(None),
        some if some.iter().all(|i| again(*i)) => Ok(None),
        [i] => Ok(Some((*i, "name"))),
        _ => Err("ambiguous"),
    }
}

/// The employee a row would create, from the WPS details it carries.
fn new_employee(r: &RowIn) -> EmployeeData {
    let mut d = EmployeeData {
        name: r.name.clone().unwrap_or_default().trim().to_string(),
        emirates_id: clean(&r.emirates_id).map(|x| x.replace('-', "")),
        person_id: clean(&r.person_id).unwrap_or_default(),
        nationality: r.nationality.clone().unwrap_or_default().trim().to_string(),
        designation: r.designation.clone().filter(|x| !x.trim().is_empty()),
        joining_date: r.joining_date.clone().unwrap_or_default(),
        routing_code: clean(&r.routing_code).unwrap_or_default(),
        iban: clean(&r.iban).unwrap_or_default(),
        basic: r.basic,
        housing: r.housing,
        transport: r.transport,
        other_allowances: r.other_allowances,
        ..Default::default()
    };
    d.normalize();
    d
}

pub async fn import_register(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<ImportIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let first = parse_month(&req.month).ok_or_else(|| AppError::field("month", "invalid"))?;
    let (start, end) = month_bounds(first);
    crate::filings::ensure_books_open(&st.db, ctx.id, [end]).await?; // as a run created by hand
    if req.rows.is_empty() || req.rows.len() > MAX_ROWS {
        return Err(AppError::field("rows", if req.rows.is_empty() { "required" } else { "too_long" }));
    }
    let mut employees = load_employees(&st, &ctx).await?;
    let known = employees.len();
    let runs = super::load_runs(&st, &ctx).await?;
    let settled = super::left_out_settled(&employees, &runs, start, end).into_iter();
    let left_out: HashMap<Uuid, time::Date> = settled.map(|(id, _, last)| (id, last)).collect();
    let existing: Option<(Uuid, String, time::OffsetDateTime)> = sqlx::query_as(
        "SELECT id, status, updated_at FROM payroll_runs WHERE company_id = $1 AND month = $2 AND kind = 'regular'",
    )
    .bind(ctx.id)
    .bind(start)
    .fetch_optional(&st.db)
    .await?;
    let locked = existing.as_ref().is_some_and(|(_, status, _)| status != "draft");

    // Gratuity follows a part-time share and a short temporary contract as on a run made here (`new_line`).
    let terms = super::provisions::Terms::load(&st, &ctx).await?;
    let max = Decimal::from(10_000_000);
    let mut lines = Vec::new();
    let mut rows_out = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut problems = 0;
    for (i, r) in req.rows.iter().enumerate() {
        let mut e = Errors::default();
        for (k, val) in [
            ("basic", r.basic),
            ("housing", r.housing),
            ("transport", r.transport),
            ("other_allowances", r.other_allowances),
            ("overtime", r.overtime),
            ("deductions", r.deductions),
            ("employer_costs", r.employer_costs),
        ] {
            e.decimal(k, val, Decimal::ZERO, max, 2);
        }
        // An amount out of range is an error above; clamped here, the sums cannot overflow on it.
        let c = |x: Decimal| x.clamp(Decimal::ZERO, max);
        let fixed = c(r.basic) + c(r.housing) + c(r.transport) + c(r.other_allowances);
        let (gross, net) = (fixed + c(r.overtime), fixed + c(r.overtime) - c(r.deductions));
        if net < Decimal::ZERO {
            e.add("deductions", "exceeds_pay");
        }
        if r.net.is_some_and(|n| n.checked_sub(net).is_none_or(|d| d.abs() > Decimal::new(1, 2))) {
            e.add("net", "net_mismatch");
        }
        // Who.
        // The register's period, where it lies within the month, says which of two services in one month it pays.
        let day = |d: &Option<String>| d.as_deref().and_then(v::parse_date).filter(|d| start <= *d && *d <= end);
        let days = (day(&r.start).unwrap_or(start), day(&r.end).unwrap_or(end));
        let (idx, matched) = match find(&employees, r, days) {
            Err(code) => {
                e.add("employee", code);
                (None, "unknown")
            }
            Ok(Some((idx, how))) => (Some(idx), how),
            Ok(None) => {
                let d = new_employee(r);
                match d.validate() {
                    Ok(()) => {
                        employees.push(Employee { id: Uuid::now_v7(), data: d });
                        (Some(employees.len() - 1), "new")
                    }
                    Err(AppError::Validation(fields)) => {
                        for (k, c) in fields {
                            e.add(format!("employee.{k}"), c);
                        }
                        (None, "unknown")
                    }
                    Err(other) => return Err(other),
                }
            }
        };
        if matched == "new" && !req.create_unknown && !req.dry_run {
            e.add("employee", "unknown");
        }
        // When: the register's period, else the employee's days in the month.
        let emp = idx.map(|k| &employees[k]);
        // Someone who left before the month or joins after it is not paid in it.
        let active = emp.map(|x| x.data.active_in(start, end));
        if let Some(None) = active {
            e.add("employee", "not_active");
        }
        // Someone People (HR) added without pay: no WPS line without a labour card number and bank details; nor for
        // someone marked not on payroll.
        if matched != "new" && emp.is_some_and(|x| x.data.off_payroll) {
            e.add("employee", "not_on_payroll");
        } else if matched != "new" && emp.is_some_and(|x| x.data.validate().is_err()) {
            e.add("employee", "payroll_details_missing");
        }
        let active = active.flatten();
        let default = active.unwrap_or((start, end));
        let from = r.start.as_deref().filter(|x| !x.is_empty()).map(v::parse_date).unwrap_or(Some(default.0));
        let to = r.end.as_deref().filter(|x| !x.is_empty()).map(v::parse_date).unwrap_or(Some(default.1));
        let period = match (from, to) {
            (Some(f), Some(t)) if start <= f && f <= t && t <= end => {
                if active.is_some_and(|(a, b)| f < a || t > b) {
                    e.add("start", "outside_employment");
                }
                Some((f, t))
            }
            _ => {
                e.add("start", "outside_month");
                None
            }
        };
        // Nor for days after an approved final settlement paid the service out (`payroll::ensure_not_settled`).
        if let (Some(x), Some((_, to))) = (emp, period)
            && left_out.get(&x.id).is_some_and(|last| to > *last)
        {
            e.add("employee", "settled");
        }
        // A new employee paid for part of the month: the row is prorated, the contract comes separately.
        if let (Some(k), "new", Some(p)) = (idx, matched, period) {
            if p != (start, end) || r.leave_days > 0 {
                match r.monthly_gross.filter(|g| *g > Decimal::ZERO) {
                    None => e.add("employee.monthly_gross", "required"),
                    Some(g) if g > max => e.add("employee.monthly_gross", "out_of_range"),
                    Some(g) => {
                        let d = &mut employees[k].data;
                        let fixed = d.basic + d.housing + d.transport + d.other_allowances;
                        let share = |x: Decimal| {
                            if fixed.is_zero() { Decimal::ZERO } else { crate::calc::round2(x * g / fixed) }
                        };
                        let (housing, transport, other) =
                            (share(d.housing), share(d.transport), share(d.other_allowances));
                        // The basic takes the rounding, so the parts add up to the contract.
                        (d.basic, d.housing, d.transport, d.other_allowances) =
                            (g - housing - transport - other, housing, transport, other);
                        // A gross of a few fils can round the allowances up to all of it (or past it).
                        if d.basic < Decimal::new(1, 2) {
                            e.add("employee.monthly_gross", "out_of_range");
                        }
                    }
                }
            }
        }
        let emp = idx.map(|k| &employees[k]);
        if let Some((f, t)) = period {
            if i64::from(r.leave_days) > (t - f).whole_days() + 1 {
                e.add("leave_days", "out_of_range");
            }
        }
        if let Some(x) = emp {
            if !seen.insert(x.id) {
                e.add("employee", "duplicate");
            }
        }
        let errors = match e.finish() {
            Ok(()) => json!({}),
            Err(AppError::Validation(f)) => json!(f.into_iter().collect::<BTreeMap<_, _>>()),
            Err(other) => return Err(other),
        };
        let ok = errors.as_object().is_some_and(serde_json::Map::is_empty);
        problems += usize::from(!ok);
        rows_out.push(json!({
            "row": i, "match": matched, "employee_id": emp.map(|x| x.id), "name": emp.map_or_else(|| r.name.clone().unwrap_or_default(), |x| x.data.name.clone()),
            "gross": round2(gross), "deductions": round2(r.deductions), "net": round2(net), "employer_costs": round2(r.employer_costs),
            "errors": errors,
        }));
        if let (true, Some(x), Some((f, t))) = (ok, emp, period) {
            let pay = x.data.on(t);
            lines.push(RunLine {
                employee_id: x.id,
                name: x.data.name.clone(),
                nationality: x.data.nationality.clone(),
                person_id: x.data.person_id.clone(),
                routing_code: x.data.routing_code.clone(),
                iban: x.data.iban.clone(),
                // Gratuity accrues on the contractual basic, not on a month's pro-rata share.
                basic: if pay.basic.is_zero() { r.basic } else { pay.basic },
                // The contract's monthly pay too: encashed leave and the minimum wage follow it, not the month's share.
                fixed: if pay.fixed().is_zero() { fixed } else { pay.fixed() },
                paid_fixed: Some(fixed),
                variable: r.overtime,
                deductions: r.deductions,
                leave_days: r.leave_days,
                start: f.to_string(),
                end: t.to_string(),
                employer_costs: r.employer_costs,
                hours_ratio: terms.ratio(&x.data),
                temporary: terms.temporary.contains(&x.id),
                dims: x.data.dims.clone(),
                ..Default::default()
            });
        }
    }
    let new_employees = &employees[known..];
    let total = |f: fn(&RunLine) -> Decimal| round2(lines.iter().map(f).sum());
    let mut report = json!({
        "dry_run": req.dry_run, "month": month_key(start),
        "expected_run": ExpectedRun::new(start, existing.as_ref().map(|(id, _, at)| (*id, *at))),
        "existing_run": existing.as_ref().map(|(_, s, _)| s), "replaces_draft": existing.is_some() && !locked,
        "rows": rows_out, "problems": problems, "new_employees": new_employees.len(),
        "totals": { "employees": lines.len(), "gross": total(RunLine::gross), "deductions": total(|l| l.deductions),
                    "net": total(RunLine::net), "employer_costs": total(|l| l.employer_costs) },
    });
    if req.dry_run {
        return Ok(Json(report).into_response());
    }
    if locked {
        return Err(AppError::conflict("run_locked", "This month's payroll run is already approved or paid"));
    }
    if problems > 0 {
        report["imported"] = json!(false);
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(report)).into_response());
    }

    let (id, data) = (Uuid::now_v7(), RunData { lines, source: Some("imported".into()), ..Default::default() });
    // Serialise with attendance applications, including a new register with no draft row to lock.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let runs = super::load_runs_in(&mut *tx, &ctx).await?;
    let draft = runs.iter().find(|r| r.kind == "regular" && r.month == start);
    if draft.is_some_and(|r| r.status != "draft") {
        return Err(AppError::conflict("run_locked", "This month's payroll run is already approved or paid"));
    }
    // A client that supplied no preview may only insert into an empty month.
    let expected = req.expected_run.unwrap_or_else(|| ExpectedRun::new(start, None));
    let changed = || AppError::conflict("run_changed", "Check the register again before replacing this month's draft");
    if expected != ExpectedRun::new(start, draft.map(|r| (r.id, r.updated_at))) {
        return Err(changed());
    }
    let covered = data.lines.iter().map(|l| (l.employee_id, start)).collect();
    for other in runs.iter().filter(|r| r.month > start) {
        super::check_attendance(&other.data.lines, &covered)?;
    }
    // Someone entered the same person since the rows were matched: the register is matched again.
    let current = super::lock_people(&mut tx, &ctx).await?;
    for x in new_employees {
        super::ensure_one_person(&current, None, &x.data).map_err(|_| changed())?;
        sqlx::query("INSERT INTO employees (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(x.id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "employees", x.id, &x.data))
            .execute(&mut *tx)
            .await?;
    }
    super::keep_employees(&mut tx, &ctx, &data.lines.iter().map(|l| l.employee_id).collect::<Vec<_>>()).await?;
    let replaced = draft.is_some();
    if let Some(draft) = draft {
        sqlx::query(
            "DELETE FROM payroll_runs WHERE company_id = $1 AND month = $2 AND status = 'draft' \
             AND kind = 'regular' AND id = $3 AND updated_at = $4 RETURNING id",
        )
        .bind(ctx.id)
        .bind(start)
        .bind(draft.id)
        .bind(draft.updated_at)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(changed)?;
    }
    let updated_at = sqlx::query_scalar(
        "INSERT INTO payroll_runs (id, company_id, month, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         ON CONFLICT (company_id, month) WHERE kind = 'regular' DO NOTHING RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .bind(seal_doc(&ctx.dek, "payroll_runs", id, &data))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    let run = Run { id, month: start, status: "draft".into(), kind: "regular".into(), data, updated_at };
    ctx.audit_tx(
        &mut tx,
        "payroll.imported",
        json!({ "run_id": run.id, "month": month_key(start), "employees": run.data.lines.len(),
                "new_employees": new_employees.len(), "replaced": replaced }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "run": run.to_json(), "new_employees": new_employees.len(), "replaced": replaced })),
    )
        .into_response())
}
