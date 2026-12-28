//! People (HR): the HR profile of each payroll employee, the org chart, UAE documents with expiry reminders,
//! employee self-service, light onboarding/offboarding checklists and assigned assets (docs/PEOPLE.md).
//!
//! One employee record serves both areas: `employees.data` keeps the person and the pay (Payroll), the new
//! `employees.hr_enc` the HR profile. People shows and edits the person and the HR profile, never the pay;
//! an employee People adds has no pay yet, and Payroll refuses a pay run while someone employed in the month
//! lacks it (`payroll::create_run`). Owners and admins only, like Payroll (`access::role_level`).
//!
//! Expiry reminders run in the hourly housekeeping without any company key, from plaintext calendar metadata
//! (a document's kind, status and expiry date), like contract reminders: the email holds a count only.
use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::payroll::EmployeeData;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, crypto, rfc3339};

/// Document kinds. Residence visa, Emirates ID and work permit are what the law requires of every foreign
/// employee (docs/PEOPLE.md "Why these documents"), `iloe` the unemployment insurance every employee must hold
/// (Federal Decree-Law No. 13 of 2022); a newer document of a kind replaces the older, except `other`.
pub const KINDS: &[&str] = &[
    "passport",
    "residence_visa",
    "emirates_id",
    "work_permit",
    "health_insurance",
    "iloe",
    "driving_licence",
    "other",
];
/// Work patterns: Federal Decree-Law No. 33 of 2021, Art. 7(1) (full-time, part-time, temporary, flexible) and
/// those its Executive Regulation adds (Cabinet Resolution No. 1 of 2022, Art. 5: remote work, job sharing).
pub const CONTRACT_TYPES: &[&str] = &["full_time", "part_time", "temporary", "flexible", "remote", "job_sharing"];
const ASSET_KINDS: &[&str] = &["laptop", "phone", "car", "sim", "access_card", "other"];
const DEFAULT_REMINDERS: [i32; 3] = [60, 30, 7];
const DEFAULT_RETENTION: i32 = 180;

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/// The employee's own contacts, which they update themselves (self-service).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Contact {
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub emergency_name: Option<String>,
    pub emergency_relation: Option<String>,
    pub emergency_phone: Option<String>,
}

/// One onboarding or offboarding step. `settlement`: the final settlement step, which links to Payroll's
/// end-of-service gratuity for the last working day (computed there, never here).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Task {
    pub kind: String,
    pub title: String,
    pub done: bool,
    pub settlement: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Asset {
    pub kind: String,
    pub description: String,
    pub serial: Option<String>,
    pub assigned_on: Option<String>,
    pub returned_on: Option<String>,
}

/// The HR profile (`employees.hr_enc`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct HrData {
    pub manager_id: Option<Uuid>,
    pub work_email: Option<String>,
    pub work_phone: Option<String>,
    pub contract_type: Option<String>,
    pub contract_end: Option<String>,
    pub probation_end: Option<String>,
    pub notice_days: Option<u16>,
    /// A skilled job, as MoHRE classifies the work permit's occupation: the Emiratisation targets of companies of 50
    /// or more count these (`emiratisation`).
    pub skilled: bool,
    pub personal: Contact,
    pub checklist: Vec<Task>,
    pub assets: Vec<Asset>,
    /// Where the employee works, from each date on (the emirate, and whether in a Free Zone): a Qualifying Free Zone
    /// Person's employees located in a Free Zone and salaries per emirate (CT return fields 12.1.20-12.1.22, 12.1.39).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub work_locations: Vec<WorkLocation>,
}

/// Where an employee works from `from` on: where they spend most of their working time (FTA guide CTGTXR1 §12.1.20).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct WorkLocation {
    pub from: String,
    /// `validate::EMIRATES`.
    pub emirate: String,
    pub free_zone: bool,
}

impl HrData {
    /// The work location on `day`: the latest that started by then.
    pub fn location_on(&self, day: Date) -> Option<&WorkLocation> {
        let started = |w: &'_ WorkLocation| v::parse_date(&w.from).filter(|f| *f <= day);
        self.work_locations.iter().filter_map(|w| started(w).map(|f| (f, w))).max_by_key(|(f, _)| *f).map(|(_, w)| w)
    }
}

fn check_contact(c: &Contact, e: &mut Errors, p: &str) {
    e.opt(&format!("{p}email"), &c.email, v::is_email, "invalid_email");
    e.opt(&format!("{p}phone"), &c.phone, v::is_phone, "invalid");
    e.opt_text(&format!("{p}address"), &c.address, 300);
    e.opt_text(&format!("{p}emergency_name"), &c.emergency_name, 120);
    e.opt_text(&format!("{p}emergency_relation"), &c.emergency_relation, 60);
    e.opt(&format!("{p}emergency_phone"), &c.emergency_phone, v::is_phone, "invalid");
}

fn date_after(e: &mut Errors, field: &str, value: &Option<String>, from: Option<Date>) -> Option<Date> {
    let d = value.as_deref().map(v::parse_date)?;
    match (d, from) {
        (None, _) => e.add(field, "invalid_date"),
        (Some(d), Some(f)) if d < f => e.add(field, "before_joining"),
        _ => {}
    }
    d
}

impl HrData {
    fn check(&self, joining: Option<Date>, e: &mut Errors) {
        e.opt("work_email", &self.work_email, v::is_email, "invalid_email");
        e.opt("work_phone", &self.work_phone, v::is_phone, "invalid");
        if self.contract_type.as_deref().is_some_and(|t| !CONTRACT_TYPES.contains(&t)) {
            e.add("contract_type", "invalid");
        }
        date_after(e, "contract_end", &self.contract_end, joining);
        // Probation may not exceed six months (Federal Decree-Law No. 33 of 2021, Art. 9(1)).
        let probation = date_after(e, "probation_end", &self.probation_end, joining);
        if let (Some(p), Some(j)) = (probation, joining.and_then(|j| crate::sales::add_months(j, 6))) {
            if p > j {
                e.add("probation_end", "probation_too_long");
            }
        }
        // Notice is at least 30 and at most 90 days (Art. 43(1)).
        if self.notice_days.is_some_and(|n| !(30..=90).contains(&n)) {
            e.add("notice_days", "out_of_range");
        }
        check_contact(&self.personal, e, "personal.");
        if self.checklist.len() > 100 {
            e.add("checklist", "too_long");
        }
        for (i, t) in self.checklist.iter().enumerate() {
            if !["onboarding", "offboarding"].contains(&t.kind.as_str()) {
                e.add(format!("checklist.{i}.kind"), "invalid");
            }
            e.text(&format!("checklist.{i}.title"), &t.title, 1, 200);
        }
        if self.work_locations.len() > 50 {
            e.add("work_locations", "too_long");
        }
        for (i, w) in self.work_locations.iter().enumerate() {
            if v::parse_date(&w.from).is_none() {
                e.add(format!("work_locations.{i}.from"), "invalid_date");
            }
            if !v::EMIRATES.contains(&w.emirate.as_str()) {
                e.add(format!("work_locations.{i}.emirate"), "invalid");
            }
        }
        if self.assets.len() > 50 {
            e.add("assets", "too_long");
        }
        for (i, a) in self.assets.iter().enumerate() {
            if !ASSET_KINDS.contains(&a.kind.as_str()) {
                e.add(format!("assets.{i}.kind"), "invalid");
            }
            e.text(&format!("assets.{i}.description"), &a.description, 1, 200);
            e.opt_text(&format!("assets.{i}.serial"), &a.serial, 100);
            let given = date_after(e, &format!("assets.{i}.assigned_on"), &a.assigned_on, None);
            if let Some(r) = date_after(e, &format!("assets.{i}.returned_on"), &a.returned_on, None) {
                if given.is_some_and(|g| r < g) {
                    e.add(format!("assets.{i}.returned_on"), "invalid_date");
                }
            }
        }
    }
}

pub(crate) struct Person {
    pub id: Uuid,
    pub data: EmployeeData,
    pub hr: HrData,
    pub user_id: Option<Uuid>,
    pub updated_at: OffsetDateTime,
}

impl Person {
    fn left(&self, today: Date) -> bool {
        self.data.end_date.as_deref().and_then(v::parse_date).is_some_and(|d| d < today)
    }

    /// The profile without the pay: People never shows wages or bank details.
    pub(crate) fn to_json(&self) -> Value {
        let d = &self.data;
        let mut o = serde_json::to_value(&self.hr).expect("serialises");
        let person = json!({
            "id": self.id, "user_id": self.user_id, "name": d.name, "nationality": d.nationality,
            "emirates_id": d.emirates_id, "person_id": Some(&d.person_id).filter(|p| !p.is_empty()),
            "designation": d.designation, "department": d.department, "joining_date": d.joining_date,
            "end_date": d.end_date, "payroll_ready": d.validate().is_ok(), "custom_fields": d.custom_fields,
            "off_payroll": d.off_payroll,
        });
        o.as_object_mut().expect("object").extend(person.as_object().expect("object").clone());
        o
    }
}

/// A profile as People edits it: the person (shared with Payroll) and the HR profile.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct ProfileIn {
    pub name: String,
    pub nationality: String,
    pub emirates_id: Option<String>,
    pub person_id: Option<String>,
    pub designation: Option<String>,
    pub department: Option<String>,
    pub joining_date: String,
    pub end_date: Option<String>,
    pub user_id: Option<Uuid>,
    /// The employee's custom fields (the same as Payroll's: docs/CUSTOMIZATION.md), checked by `checked_fields`.
    pub custom_fields: crate::custom_fields::Values,
    /// A new employee's pay terms, or `off_payroll`, from those who may change pay (docs/PEOPLE.md "Adding an
    /// employee"); on create only, later changes are Payroll's.
    pub pay: Option<PayIn>,
    pub off_payroll: bool,
    /// Of an edit: the version it started from (`payroll::unchanged`).
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub hr: HrData,
}

/// The pay terms asked when an employee is added: monthly, in AED, from the joining date. The bank details may
/// follow in Payroll.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct PayIn {
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other_allowances: Decimal,
    pub routing_code: String,
    pub iban: String,
    pub hours_per_week: Option<Decimal>,
}

impl ProfileIn {
    /// Writes the person's fields over `d`, keeping its pay.
    fn apply(&self, d: &mut EmployeeData) {
        d.name = self.name.clone();
        d.nationality = self.nationality.clone();
        d.emirates_id = self.emirates_id.clone();
        d.person_id = self.person_id.clone().unwrap_or_default();
        d.designation = self.designation.clone();
        d.department = self.department.clone();
        d.joining_date = self.joining_date.clone();
        d.end_date = self.end_date.clone();
        d.custom_fields.clone_from(&self.custom_fields);
        d.normalize();
    }

    /// A new employee: the person and the pay terms given.
    fn new_employee(&self) -> EmployeeData {
        let mut d = EmployeeData { off_payroll: self.off_payroll, ..Default::default() };
        if let Some(pay) = &self.pay {
            (d.basic, d.housing, d.transport, d.other_allowances) =
                (pay.basic, pay.housing, pay.transport, pay.other_allowances);
            (d.routing_code, d.iban, d.hours_per_week) =
                (pay.routing_code.clone(), pay.iban.clone(), pay.hours_per_week);
        }
        self.apply(&mut d);
        d
    }

    /// A new employee's pay terms, optional: only those who may change pay set them (a basic salary at least, the
    /// bank details may follow) or say the person is not on payroll (a partner, a contractor). Without them the
    /// employee shows "Pay details missing" to Payroll, and its owners and admins get a bell notice.
    fn check_pay(&self, ctx: &CompanyCtx, d: &EmployeeData, e: &mut Errors) -> AppResult<()> {
        if (self.pay.is_some() || self.off_payroll) && !ctx.reaches(crate::access::Area::Payroll, true) {
            return Err(crate::access::restricted());
        }
        match (&self.pay, self.off_payroll) {
            (Some(_), true) => e.add("off_payroll", "with_pay"),
            (Some(_), false) if d.basic.is_zero() => e.add("pay.basic", "required"),
            (Some(_), false) => d.check_pay(e, "pay.", false),
            (None, _) => {}
        }
        Ok(())
    }

    /// The audit's word for the pay terms of a new employee (never the amounts).
    pub(crate) fn pay_audit(&self) -> &'static str {
        match (&self.pay, self.off_payroll) {
            (_, true) => "off_payroll",
            (Some(_), _) => "set",
            (None, _) => "pending",
        }
    }
}

/// The employee custom fields of a profile as HR enters it (`id: None`, a new one: defaults, required
/// fields): People shows and checks them like Payroll does. Returns the keys that changed.
pub(crate) async fn checked_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
    p: &mut ProfileIn,
) -> AppResult<Vec<String>> {
    crate::custom_fields::check(st, ctx, "person", id, &mut p.custom_fields).await
}

/// An employee created or changed, from People, Payroll or a hire: rules on the HR profile (`person`) and on
/// the payroll employee (`employee`) both hear of it.
pub(crate) async fn emit(st: &AppState, ctx: &CompanyCtx, id: Uuid, event: &str, fields: &[String]) {
    for object in ["person", "employee"] {
        crate::rules::emit(st, ctx.id, object, id, event, fields, &[]).await;
    }
}

/// Employees as automation rules read them (`person`): the profile without the pay; one, or all.
pub async fn rule_json(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<Vec<Value>> {
    Ok(load_all(st, ctx).await?.iter().filter(|p| id.is_none_or(|i| i == p.id)).map(Person::to_json).collect())
}

/// Current employees with a current document expired or within the largest reminder stage (the
/// `document_expiring` automation rule event; leavers' documents no longer remind).
pub async fn expiring_employees(st: &AppState, ctx: &CompanyCtx) -> AppResult<std::collections::BTreeSet<Uuid>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT d.employee_id FROM employee_documents d LEFT JOIN people_settings s USING (company_id) \
         CROSS JOIN LATERAL (SELECT max(x) AS days FROM unnest(COALESCE(s.reminder_days, $3)) x) m \
         WHERE d.company_id = $1 AND d.status = 'current' AND d.reminded IS DISTINCT FROM 0 AND d.expires_on <= $2 + m.days",
    )
    .bind(ctx.id)
    .bind(crate::invoices::today())
    .bind(DEFAULT_REMINDERS.to_vec())
    .fetch_all(&st.db)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Employee documents with a file, for Files "From records" (members who reach People): opened through
/// People's own endpoint, never copied.
pub async fn document_files(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(OffsetDateTime, Value)>> {
    let names: HashMap<Uuid, String> = load_all(st, ctx).await?.into_iter().map(|p| (p.id, p.data.name)).collect();
    let base = format!("/api/companies/{}", ctx.id);
    Ok(load_docs(st, ctx, None)
        .await?
        .into_iter()
        .filter(|d| d.has_file && d.status != "rejected")
        .map(|d| {
            let who = names.get(&d.employee_id).cloned().unwrap_or_default();
            let row = json!({
                "source": "employee_document", "id": d.id, "name": format!("{} · {who}", d.kind.replace('_', " ")),
                "kind": d.kind, "filename": d.data.filename, "mime": d.data.mime,
                "date": d.data.issued_on.clone().unwrap_or_else(|| d.created_at.date().to_string()),
                "content": format!("{base}/people/documents/{}/file", d.id),
                "record": format!("/c/{}/people?person={}", ctx.id, d.employee_id),
            });
            (d.created_at, row)
        })
        .collect())
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Stage {
    pub id: String,
    pub name: String,
}

/// People settings: reminder stages and applicant retention are plaintext columns (the key-less housekeeping
/// reads them), the recruitment pipeline and the Emiratisation settings are sealed.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Days before expiry at which HR is reminded, largest first.
    pub reminder_days: Vec<i32>,
    /// Days after rejection at which an applicant is deleted (UAE PDPL Art. 5(7): kept no longer than needed).
    pub retention_days: i32,
    pub stages: Vec<Stage>,
    pub emiratisation: Emiratisation,
}

/// What the Emiratisation targets need besides the employees (`emiratisation`): the size band when the employees here
/// are not all the work permits MoHRE counts, whether a company of 20–49 is in one of the 14 sectors MoHRE named, and
/// the yearly contribution per Emirati short of the target.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Emiratisation {
    /// `large` (50 employees or more) or `small` (20–49); none: counted from the current employees.
    pub band: Option<String>,
    pub listed_sector: bool,
    /// AED a year per Emirati missing; none: AED 120,000, what MoHRE announced for 2026.
    pub fine: Option<Decimal>,
}

impl Default for Settings {
    fn default() -> Self {
        let stage = |id: &str, name: &str| Stage { id: id.into(), name: name.into() };
        Self {
            reminder_days: DEFAULT_REMINDERS.to_vec(),
            retention_days: DEFAULT_RETENTION,
            stages: vec![
                stage("new", "New"),
                stage("screening", "Screening"),
                stage("interview", "Interview"),
                stage("offer", "Offer"),
            ],
            emiratisation: Emiratisation::default(),
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Sealed {
    stages: Vec<Stage>,
    emiratisation: Emiratisation,
}

// ---------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------

/// The reminder stage a document reaches with `days_left` (negative once expired): the smallest configured
/// stage at or above it, if it is earlier than the stage already emailed. `reminded = 0`: no reminders (the
/// employee is leaving).
pub fn due_stage(days_left: i64, stages: &[i32], reminded: Option<i32>) -> Option<i32> {
    let stage = stages.iter().copied().filter(|s| i64::from(*s) >= days_left).min()?;
    reminded.is_none_or(|r| stage < r).then_some(stage)
}

/// Whether making `manager` the manager of `id` would close a loop (`managers`: each person's manager).
pub fn creates_cycle(managers: &HashMap<Uuid, Option<Uuid>>, id: Uuid, manager: Uuid) -> bool {
    let mut at = Some(manager);
    let mut seen = HashSet::new();
    while let Some(m) = at {
        if m == id || !seen.insert(m) {
            return true;
        }
        at = managers.get(&m).copied().flatten();
    }
    false
}

/// The org chart: each person (`(id, manager, card)`) under their manager; people whose manager is unknown
/// are at the top. Anyone left over from an older loop is put at the top too.
pub fn org_tree(people: &[(Uuid, Option<Uuid>, Value)]) -> Vec<Value> {
    let ids: HashSet<Uuid> = people.iter().map(|p| p.0).collect();
    let mut seen = HashSet::new();
    fn node(i: usize, people: &[(Uuid, Option<Uuid>, Value)], seen: &mut HashSet<Uuid>) -> Value {
        seen.insert(people[i].0);
        let reports: Vec<Value> = (0..people.len())
            .filter(|&k| people[k].1 == Some(people[i].0) && !seen.contains(&people[k].0))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|k| node(k, people, seen))
            .collect();
        let mut card = people[i].2.clone();
        card["reports"] = json!(reports);
        card
    }
    let mut out: Vec<Value> = Vec::new();
    for i in 0..people.len() {
        if people[i].1.is_none_or(|m| !ids.contains(&m)) {
            out.push(node(i, people, &mut seen));
        }
    }
    for i in 0..people.len() {
        if !seen.contains(&people[i].0) {
            out.push(node(i, people, &mut seen));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Person> {
    let id: Uuid = r.get("id");
    let hr: Option<Vec<u8>> = r.get("hr_enc");
    Ok(Person {
        id,
        data: open_doc(&ctx.dek, "employees", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        hr: hr.map(|h| open_doc(&ctx.dek, "employees-hr", id, &h)).transpose()?.unwrap_or_default(),
        user_id: r.get("user_id"),
        updated_at: r.get("updated_at"),
    })
}

pub(crate) async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Person>> {
    let rows = sqlx::query("SELECT id, data, hr_enc, user_id, updated_at FROM employees WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut all = rows.iter().map(|r| decode(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    all.sort_by_key(|p| p.data.name.to_lowercase());
    Ok(all)
}

async fn load_one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Person> {
    let r =
        sqlx::query("SELECT id, data, hr_enc, user_id, updated_at FROM employees WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// The employee record linked to this member's login.
async fn load_mine(st: &AppState, ctx: &CompanyCtx) -> AppResult<Person> {
    let r = sqlx::query(
        "SELECT id, data, hr_enc, user_id, updated_at FROM employees WHERE company_id = $1 AND user_id = $2",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "no_profile", "No employee profile is linked to you"))?;
    decode(ctx, &r)
}

pub async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let Some(r) = sqlx::query("SELECT reminder_days, retention_days, data FROM people_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
    else {
        return Ok(Settings::default());
    };
    let sealed: Option<Vec<u8>> = r.get("data");
    let (stages, emiratisation) = match sealed {
        Some(s) => {
            let s = open_doc::<Sealed>(&ctx.dek, "people_settings", ctx.id, &s)?;
            (s.stages, s.emiratisation)
        }
        None => (Settings::default().stages, Emiratisation::default()),
    };
    Ok(Settings {
        reminder_days: r.get("reminder_days"),
        retention_days: r.get("retention_days"),
        stages,
        emiratisation,
    })
}

/// Check personal details and the login link. The manager is checked when writing the profile.
pub(crate) async fn check_profile(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>, p: &ProfileIn) -> AppResult<()> {
    let d = p.new_employee();
    let mut e = Errors::default();
    d.check_person(&mut e);
    if id.is_none() {
        p.check_pay(ctx, &d, &mut e)?;
    }
    p.hr.check(v::parse_date(&d.joining_date), &mut e);
    // The login link decides whose record self-service and the clock show: for an API token a settings change,
    // as `PUT attendance/people/:id` is (integrations.rs).
    let linked: Option<Uuid> = match id {
        Some(id) => sqlx::query_scalar("SELECT user_id FROM employees WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .flatten(),
        None => None,
    };
    if linked != p.user_id {
        crate::integrations::require_full_scope(&ctx.auth)?;
        // Unlinking or linking oneself would let an admin approve their own time (attendance.rs): the owner only.
        let me = Some(ctx.auth.user_id);
        if ctx.role != Role::Owner && (linked == me || p.user_id == me) {
            return Err(AppError::conflict("own_request", "Another admin or the owner must change your own link"));
        }
    }
    if let Some(u) = p.user_id {
        let member: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1 AND user_id = $2)")
                .bind(ctx.id)
                .bind(u)
                .fetch_one(&st.db)
                .await?;
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM employees WHERE company_id = $1 AND user_id = $2 AND id IS DISTINCT FROM $3)",
        )
        .bind(ctx.id)
        .bind(u)
        .bind(id)
        .fetch_one(&st.db)
        .await?;
        if !member {
            e.add("user_id", "not_found");
        } else if taken {
            e.add("user_id", "taken");
        }
    }
    e.finish()
}

/// Writes a checked profile: a new employee (no pay yet), or the person and HR profile of an existing one,
/// whose pay is kept from the row as locked here, unless it was changed since `p` was read. A leaver's documents stop
/// reminding (`reminded = 0`).
pub(crate) async fn store_profile(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
    p: &ProfileIn,
) -> AppResult<Person> {
    let everyone = crate::payroll::lock_people(&mut *conn, ctx).await?;
    if let Some(manager) = p.hr.manager_id {
        // Manager links are sealed. Read the chart under ordered locks before locking a single
        // profile, in the same order as payroll. A concurrent change is visible after waiting.
        let rows = sqlx::query("SELECT id,hr_enc FROM employees WHERE company_id=$1 ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .fetch_all(&mut *conn)
            .await?;
        let mut managers = HashMap::with_capacity(rows.len());
        for row in rows {
            let key: Uuid = row.get("id");
            let hr: Option<Vec<u8>> = row.get("hr_enc");
            let parent = hr
                .map(|h| open_doc::<HrData>(&ctx.dek, "employees-hr", key, &h))
                .transpose()?
                .and_then(|h| h.manager_id);
            managers.insert(key, parent);
        }
        if !managers.contains_key(&manager) {
            return Err(AppError::field("manager_id", "not_found"));
        }
        if id.is_some_and(|me| creates_cycle(&managers, me, manager)) {
            return Err(AppError::field("manager_id", "cycle"));
        }
    }
    let existing = id.is_some();
    let (id, mut data) = match id {
        Some(id) => {
            crate::payroll::unchanged(&mut *conn, ctx, id, &p.updated_at).await?;
            let enc: Vec<u8> =
                sqlx::query_scalar("SELECT data FROM employees WHERE id = $1 AND company_id = $2 FOR UPDATE")
                    .bind(id)
                    .bind(ctx.id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(AppError::not_found)?;
            (id, open_doc::<EmployeeData>(&ctx.dek, "employees", id, &enc)?)
        }
        None => (Uuid::now_v7(), p.new_employee()),
    };
    data.preserve_service();
    let before = data.clone();
    p.apply(&mut data);
    crate::payroll::ensure_one_person(&everyone, existing.then_some(id), &data)?;
    if existing {
        crate::payroll::check_service_dates(&mut *conn, ctx, id, &before, &data).await?;
        // HR changes the WPS person ID and the end date too: kept with the pay's history (B046).
        crate::revisions::track(&mut *conn, ctx, "employees", id, &data).await?;
    }
    let updated_at = sqlx::query_scalar(
        "INSERT INTO employees (id, company_id, data, hr_enc, user_id) VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (id) DO UPDATE SET data = EXCLUDED.data, hr_enc = EXCLUDED.hr_enc, user_id = EXCLUDED.user_id, \
         updated_at = now() RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "employees", id, &data))
    .bind(seal_doc(&ctx.dek, "employees-hr", id, &p.hr))
    .bind(p.user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(d) if d.constraint() == Some("employees_user_idx") => AppError::field("user_id", "taken"),
        _ => e.into(),
    })?;
    sync_leaver(conn, id, data.end_date.is_some()).await?;
    Ok(Person { id, data, hr: p.hr.clone(), user_id: p.user_id, updated_at })
}

/// A leaver's documents stop reminding (`reminded = 0`), and start again when the end date is cleared; pending
/// uploads too, so an approval later keeps the right state. Every write of `end_date` (People, Payroll) calls it.
pub(crate) async fn sync_leaver(conn: &mut sqlx::PgConnection, employee: Uuid, leaver: bool) -> AppResult<()> {
    sqlx::query(
        "UPDATE employee_documents SET reminded = CASE WHEN $2 THEN 0 END \
         WHERE employee_id = $1 AND status IN ('current', 'pending') AND (reminded IS NOT DISTINCT FROM 0) <> $2",
    )
    .bind(employee)
    .bind(leaver)
    .execute(conn)
    .await?;
    Ok(())
}

/// Employees on a temporary contract of less than a year, who earn no end-of-service gratuity (Executive Regulation,
/// Cabinet Resolution No. 1 of 2022, Art. 30(2)): payroll's provision stays 0 for them. The service is the contract's
/// or longer: a worker kept on past the contract end (their end date, or still employed today) has served that long,
/// and a year of it earns gratuity (Decree-Law No. 33 of 2021, Art. 51(1)).
pub(crate) async fn short_temporary(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashSet<Uuid>> {
    let today = crate::invoices::today();
    Ok(load_all(st, ctx).await?.iter().filter(|p| short_temporary_on(p, today)).map(|p| p.id).collect())
}

fn short_temporary_on(p: &Person, today: Date) -> bool {
    let (Some(joining), Some(contract_end)) =
        (v::parse_date(&p.data.joining_date), p.hr.contract_end.as_deref().and_then(v::parse_date))
    else {
        return false;
    };
    let served = p.data.end_date.as_deref().and_then(v::parse_date).unwrap_or(today);
    p.hr.contract_type.as_deref() == Some("temporary") && under_a_year(joining, contract_end.max(served))
}

/// Whether a contract from `joining` to its last day `end` is shorter than a year of service, 365 days as the gratuity
/// counts it (`payroll::gratuity`).
fn under_a_year(joining: Date, end: Date) -> bool {
    (end - joining).whole_days() + 1 < 365
}

/// The probation ends set on the profiles, of one employee or all: Attendance pays no sick leave until then.
pub(crate) async fn probation_ends(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Option<Uuid>,
) -> AppResult<HashMap<Uuid, String>> {
    let people = match employee {
        Some(id) => vec![load_one(st, ctx, id).await?],
        None => load_all(st, ctx).await?,
    };
    Ok(people.into_iter().filter_map(|p| Some((p.id, p.hr.probation_end?))).collect())
}

/// Where an employee receives their own documents (payslips): their work email, else their personal one, else
/// their login's while they are a member.
pub(crate) async fn emails(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    let logins: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT e.id, u.email FROM employees e JOIN users u ON u.id = e.user_id \
         JOIN memberships m ON m.company_id = e.company_id AND m.user_id = e.user_id \
         WHERE e.company_id = $1 AND (m.valid_until IS NULL OR m.valid_until > now())",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    Ok(load_all(st, ctx)
        .await?
        .into_iter()
        .filter_map(|p| {
            let to = p.hr.work_email.or(p.hr.personal.email).or_else(|| logins.get(&p.id).cloned())?;
            Some((p.id, to))
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Documents
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct DocData {
    pub number: Option<String>,
    pub issued_on: Option<String>,
    /// The issuer (country or emirate) or, on a rejected upload, HR's reason.
    pub note: Option<String>,
    pub filename: Option<String>,
    pub mime: Option<String>,
    pub added_by: String,
    pub decided_by: Option<String>,
}

struct Doc {
    id: Uuid,
    employee_id: Uuid,
    kind: String,
    status: String,
    expires_on: Option<Date>,
    data: DocData,
    has_file: bool,
    created_at: OffsetDateTime,
}

impl Doc {
    fn to_json(&self, today: Date) -> Value {
        json!({
            "id": self.id, "employee_id": self.employee_id, "kind": self.kind, "status": self.status,
            "expires_on": self.expires_on.map(|d| d.to_string()), "days_left": self.expires_on.map(|d| (d - today).whole_days()),
            "number": self.data.number, "issued_on": self.data.issued_on, "note": self.data.note,
            "filename": self.data.filename, "mime": self.data.mime, "has_file": self.has_file,
            "added_by": self.data.added_by, "decided_by": self.data.decided_by, "created_at": rfc3339(self.created_at),
        })
    }
}

const DOC_COLS: &str = "id, employee_id, kind, status, expires_on, data, file_enc IS NOT NULL AS has_file, created_at";

fn decode_doc(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Doc> {
    let id: Uuid = r.get("id");
    Ok(Doc {
        id,
        employee_id: r.get("employee_id"),
        kind: r.get("kind"),
        status: r.get("status"),
        expires_on: r.get("expires_on"),
        data: open_doc(&ctx.dek, "employee_documents", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        has_file: r.get("has_file"),
        created_at: r.get("created_at"),
    })
}

/// Documents of the company, or of one employee; replaced ones only for one employee (their history).
async fn load_docs(st: &AppState, ctx: &CompanyCtx, employee: Option<Uuid>) -> AppResult<Vec<Doc>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DOC_COLS} FROM employee_documents WHERE company_id = $1 \
         AND ($2::uuid IS NULL AND status <> 'replaced' OR employee_id = $2) ORDER BY created_at DESC"
    )))
    .bind(ctx.id)
    .bind(employee)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode_doc(ctx, r)).collect()
}

async fn load_doc(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Doc> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DOC_COLS} FROM employee_documents WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_doc(ctx, &r)
}

type File = (Vec<u8>, &'static str);

#[derive(Deserialize, Default)]
#[serde(default)]
struct DocIn {
    kind: String,
    number: Option<String>,
    issued_on: Option<String>,
    expires_on: Option<String>,
    note: Option<String>,
    filename: Option<String>,
    /// A data URL (PDF, PNG, JPEG or WebP, up to 5 MB).
    file: Option<String>,
}

impl DocIn {
    /// The expiry date and the file (bytes, sniffed type), once valid.
    fn check(&self) -> AppResult<(Option<Date>, Option<File>)> {
        let mut e = Errors::default();
        if !KINDS.contains(&self.kind.as_str()) {
            e.add("kind", if self.kind.is_empty() { "required" } else { "invalid" });
        }
        e.opt_text("number", &self.number, 60);
        e.opt_text("note", &self.note, 500);
        e.opt_text("filename", &self.filename, 200);
        let issued = date_after(&mut e, "issued_on", &self.issued_on, None);
        let expires = self.expires_on.as_deref().map(v::parse_date);
        match (expires, issued) {
            (Some(None), _) => e.add("expires_on", "invalid_date"),
            (Some(Some(x)), Some(i)) if x < i => e.add("expires_on", "before_issue"),
            _ => {}
        }
        e.finish()?;
        let file = self.file.as_deref().map(crate::expenses::parse_file).transpose()?;
        // HR opens these in the browser: the same refusal as the careers form (`recruit::pdf_active`).
        if file.as_ref().is_some_and(|(b, m)| *m == "application/pdf" && crate::recruit::pdf_active(b)) {
            return Err(AppError::field("file", "active_content"));
        }
        Ok((expires.flatten(), file))
    }

    fn data(&self, mime: Option<&str>, by: &str) -> DocData {
        DocData {
            number: self.number.clone(),
            issued_on: self.issued_on.clone(),
            note: self.note.clone(),
            // Keep only the base name: clients may send a path.
            filename: self.filename.as_deref().map(crate::files::base_name).filter(|f| !f.is_empty()),
            mime: mime.map(str::to_string),
            added_by: by.to_string(),
            decided_by: None,
        }
    }
}

/// A newer document of a kind is the one that counts: the older ones of that kind are kept as history.
async fn replace_older(conn: &mut sqlx::PgConnection, employee: Uuid, kind: &str, keep: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE employee_documents SET status = 'replaced', updated_at = now() \
         WHERE employee_id = $1 AND kind = $2 AND kind <> 'other' AND status = 'current' AND id <> $3",
    )
    .bind(employee)
    .bind(kind)
    .bind(keep)
    .execute(conn)
    .await?;
    Ok(())
}

/// Adds a document: `current` when HR adds it, `pending` when the employee uploads it (HR approves it).
async fn add_doc(st: &AppState, ctx: &CompanyCtx, who: &Person, input: &DocIn, status: &str) -> AppResult<Doc> {
    let (expires, file) = input.check()?;
    if let Some((bytes, _)) = &file {
        crate::files::scan::ensure_clean(st, bytes, "file").await?;
    }
    if status == "pending" && file.is_none() {
        return Err(AppError::field("file", "required"));
    }
    let id = Uuid::now_v7();
    let data = input.data(file.as_ref().map(|f| f.1), &ctx.auth.name);
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO employee_documents (id, company_id, employee_id, kind, status, expires_on, reminded, data, file_enc) \
         VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $7 THEN 0 END, $8, $9)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(who.id)
    .bind(&input.kind)
    .bind(status)
    .bind(expires)
    .bind(who.data.end_date.is_some())
    .bind(seal_doc(&ctx.dek, "employee_documents", id, &data))
    .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("employee_documents-file:{id}").as_bytes(), b)))
    .execute(&mut *tx)
    .await?;
    if status == "current" {
        replace_older(&mut tx, who.id, &input.kind, id).await?;
    }
    tx.commit().await?;
    Ok(Doc {
        id,
        employee_id: who.id,
        kind: input.kind.clone(),
        status: status.into(),
        expires_on: expires,
        data,
        has_file: file.is_some(),
        created_at: OffsetDateTime::now_utc(),
    })
}

async fn doc_file(st: &AppState, ctx: &CompanyCtx, d: &Doc) -> AppResult<Response> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT file_enc FROM employee_documents WHERE id = $1")
        .bind(d.id)
        .fetch_one(&st.db)
        .await?;
    let enc = enc.ok_or_else(AppError::not_found)?;
    let bytes = crypto::decrypt(&ctx.dek, format!("employee_documents-file:{}", d.id).as_bytes(), &enc)?.to_vec();
    Ok((
        [
            (header::CONTENT_TYPE, d.data.mime.clone().unwrap_or_else(|| "application/octet-stream".into())),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
        ],
        bytes,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Reminders (hourly housekeeping, no company key) and the bell
// ---------------------------------------------------------------------------

/// Emails owners and admins (unless People is closed to them) once per document and stage: how many documents
/// reached a reminder stage. A count only: the server holds no key to read names.
pub async fn send_reminders(st: &AppState) -> AppResult<usize> {
    let today = crate::invoices::today();
    let rows = sqlx::query(
        "SELECT d.id, d.company_id, (d.expires_on - $1)::int8 AS days_left, d.reminded, \
                COALESCE(s.reminder_days, $2) AS stages \
         FROM employee_documents d LEFT JOIN people_settings s USING (company_id) \
         WHERE d.status = 'current' AND d.expires_on <= $1 + 366 AND d.reminded IS DISTINCT FROM 0",
    )
    .bind(today)
    .bind(DEFAULT_REMINDERS.to_vec())
    .fetch_all(&st.db)
    .await?;
    let mut due: HashMap<Uuid, Vec<(Uuid, i32)>> = HashMap::new();
    for r in &rows {
        let stages: Vec<i32> = r.get("stages");
        if let Some(stage) = due_stage(r.get("days_left"), &stages, r.get("reminded")) {
            due.entry(r.get("company_id")).or_default().push((r.get("id"), stage));
        }
    }
    let mut sent = 0;
    for (company, docs) in due {
        let to: Vec<String> = sqlx::query_scalar(
            "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 \
             AND (m.valid_until IS NULL OR m.valid_until > now()) \
             AND (m.role = 'owner' OR m.role = 'admin' AND m.access->>'people' IS DISTINCT FROM 'none')",
        )
        .bind(company)
        .fetch_all(&st.db)
        .await?;
        let n = docs.len();
        let body = format!(
            "{n} employee document(s) (passports, residence visas, Emirates IDs, work permits, insurance…) expire soon \
             or have expired. Open Fiscenvo → People → Documents to see which and to renew them.\n\n\
             {n} من مستندات الموظفين (جوازات السفر، الإقامات، الهويات الإماراتية، تصاريح العمل، التأمين…) تنتهي قريبًا \
             أو انتهت. افتح Fiscenvo ← الموظفون ← المستندات لمعرفتها وتجديدها.{}",
            crate::mail::FOOTER
        );
        // Without a mail server (or anyone to tell) the stage is not spent: it goes out once mail is set up.
        if to.is_empty()
            || !crate::mail::send_later(st, to, "Employee documents expiring / مستندات موظفين تنتهي".into(), body)
        {
            continue;
        }
        sent += 1;
        for (id, stage) in docs {
            sqlx::query("UPDATE employee_documents SET reminded = $2 WHERE id = $1")
                .bind(id)
                .bind(stage)
                .execute(&st.db)
                .await?;
        }
        crate::audit(&st.db, Some(company), None, "people.expiry_reminder", json!({ "documents": n }), "").await;
    }
    Ok(sent)
}

/// For the bell: documents within the largest reminder stage or expired, uploads and certificate requests waiting
/// for HR, and in May and November (before MoHRE's 30 June and 31 December deadlines) the Emiratis short of the
/// target, for those who also reach payroll (the count follows wages).
pub async fn bell(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Admin || !ctx.reaches(crate::access::Area::People, false) {
        return Ok(Value::Null);
    }
    let today = crate::invoices::today();
    let (expiring, pending): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE d.status = 'current' AND d.reminded IS DISTINCT FROM 0 AND d.expires_on <= $2 + m.days), \
                count(*) FILTER (WHERE d.status = 'pending' AND d.reminded IS DISTINCT FROM 0) \
         FROM employee_documents d LEFT JOIN people_settings s USING (company_id) \
         CROSS JOIN LATERAL (SELECT max(x) AS days FROM unnest(COALESCE(s.reminder_days, $3)) x) m \
         WHERE d.company_id = $1",
    )
    .bind(ctx.id)
    .bind(today)
    .bind(DEFAULT_REMINDERS.to_vec())
    .fetch_one(&st.db)
    .await?;
    let certificates: i64 =
        sqlx::query_scalar("SELECT count(*) FROM employee_certificates WHERE company_id = $1 AND status = 'requested'")
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    let season = [time::Month::May, time::Month::November].contains(&today.month());
    let emiratisation = match season && ctx.reaches(crate::access::Area::Payroll, false) {
        true => emiratisation_at(st, ctx, today).await?["shortfall"].as_u64().unwrap_or(0),
        false => 0,
    };
    Ok(
        json!({ "expiring": expiring, "pending": pending, "certificates": certificates, "emiratisation": emiratisation }),
    )
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}/people";
    Router::new()
        .route(p, get(list).post(create))
        .route(&format!("{p}/org-chart"), get(org_chart))
        .route(&format!("{p}/settings"), get(get_settings).put(put_settings))
        .route(&format!("{p}/documents"), get(list_docs))
        .route(&format!("{p}/documents/{{doc}}"), axum::routing::put(update_doc).delete(delete_doc))
        .route(&format!("{p}/documents/{{doc}}/file"), get(get_doc_file))
        .route(&format!("{p}/documents/{{doc}}/approve"), post(approve_doc))
        .route(&format!("{p}/documents/{{doc}}/reject"), post(reject_doc))
        .route(&format!("{p}/me"), get(read_me).put(update_me))
        .route(&format!("{p}/me/documents"), post(upload_mine))
        .route(&format!("{p}/me/documents/{{doc}}/file"), get(my_doc_file))
        .route(&format!("{p}/me/payslips/{{run}}"), get(my_payslip))
        .route(&format!("{p}/me/certificates"), post(request_certificate))
        .route(&format!("{p}/me/certificates/{{cert}}"), get(my_certificate))
        .route(&format!("{p}/emiratisation"), get(get_emiratisation))
        .route(&format!("{p}/{{id}}"), get(read).put(update).delete(remove))
        .route(&format!("{p}/{{id}}/documents"), post(add_document))
        .route(&format!("{p}/{{id}}/certificates"), get(list_certificates).post(issue_certificate))
        .route(&format!("{p}/{{id}}/certificates/{{cert}}/reject"), post(reject_certificate))
}

// --- Certificates -----------------------------------------------------------------------------------------

/// Certificates HR issues: `experience` (Federal Decree-Law No. 33 of 2021, Art. 13(11)) and `salary` (for a bank, an
/// embassy or a landlord). Employees ask for either in self-service; HR issues or refuses the request.
pub const CERTIFICATES: &[&str] = &["experience", "salary"];

#[derive(Deserialize)]
struct CertificateIn {
    kind: String,
    #[serde(default)]
    addressee: Option<String>,
    /// The employee's request this certificate answers.
    #[serde(default)]
    request_id: Option<Uuid>,
}

/// What a certificate keeps, sealed: the request, and once issued the letter as printed, which the employee downloads
/// again (certificates issued before requests existed kept only their rows and issuer).
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Letter {
    addressee: Option<String>,
    requested_by: Option<String>,
    /// HR's reason for refusing a request, which the employee sees.
    note: Option<String>,
    by: Option<String>,
    issued_at: Option<String>,
    title: Option<String>,
    intro: Vec<String>,
    rows: Vec<(String, String)>,
    outro: Vec<String>,
}

impl Letter {
    fn pdf(&self) -> AppResult<Vec<u8>> {
        let title = self.title.as_deref().ok_or_else(AppError::not_found)?;
        crate::pdf::letter(title, &self.intro, &self.rows, &self.outro).map_err(AppError::internal)
    }
}

/// An employee's certificates and requests, newest first.
async fn certificates(st: &AppState, ctx: &CompanyCtx, employee: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT id, kind, number, status, created_at, data FROM employee_certificates \
         WHERE company_id = $1 AND employee_id = $2 ORDER BY created_at DESC",
    )
    .bind(ctx.id)
    .bind(employee)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let l: Letter = open_doc(&ctx.dek, "employee_certificates", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            let created = rfc3339(r.get("created_at"));
            let status: String = r.get("status");
            let issued_at = (status == "issued").then(|| l.issued_at.clone().unwrap_or_else(|| created.clone()));
            Ok(json!({ "id": id, "kind": r.get::<String, _>("kind"), "number": r.get::<Option<i32>, _>("number"),
                       "status": status, "addressee": l.addressee, "note": l.note, "requested_at": l.requested_by.as_ref().map(|_| &created),
                       "issued_at": issued_at, "issued_by": l.by, "downloadable": l.title.is_some() }))
        })
        .collect()
}

/// Certificates issued to an employee and their requests: kind, number, status, when and by whom.
async fn list_certificates(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    load_one(&st, &ctx, id).await?;
    Ok(Json(certificates(&st, &ctx, id).await?))
}

/// The letter of a certificate `number` of `kind`: the experience certificate of Art. 13(11) (free of charge, at the
/// end of the contract, with the joining and end dates, the total service, the job, the last wage and how the contract
/// ended, nothing that could harm the worker) or a salary certificate (the job and contractual monthly pay of a
/// current employee). `rows` from payroll; `since` the joining date.
fn letter(
    kind: &str,
    number: i32,
    company: &crate::company::CompanyProfile,
    (name, since): (&str, &str),
    rows: Vec<(String, String)>,
    addressee: Option<String>,
    by: &str,
) -> Letter {
    use crate::pdf::bi;
    let employer = company
        .legal_name_ar
        .as_deref()
        .map_or(company.legal_name.clone(), |ar| format!("{} · {ar}", company.legal_name));
    let (en, ar) = (&company.legal_name, company.legal_name_ar.as_deref().unwrap_or(&company.legal_name));
    let today = crate::invoices::today();
    let to = match &addressee {
        Some(a) => bi(&format!("To: {a}"), &format!("إلى: {a}")),
        None => bi("To whom it may concern", "إلى من يهمه الأمر"),
    };
    let sign = String::new();
    let signatory = format!("{}: ____________________", bi("Authorised signatory", "المفوض بالتوقيع"));
    let (title, prefix, sentence, outro) = match kind {
        "experience" => (
            bi("Experience certificate", "شهادة خبرة"),
            "EXP",
            [
                format!("This is to certify that {name} was employed by {en} as stated below."),
                format!("يُثبت هذا أن {name} كان موظفًا لدى {ar} على النحو المبين أدناه."),
            ],
            vec![
                "Issued free of charge at the employee's request (Federal Decree-Law No. 33 of 2021, Art. 13(11)).".into(),
                "تصدر مجانًا بناءً على طلب الموظف (المرسوم القانوني الاتحادي رقم 33 لعام 2021، المادة 13(11)).".into(),
                sign,
                signatory,
            ],
        ),
        _ => (
            bi("Salary certificate", "شهادة الراتب"),
            "SAL",
            [
                format!(
                    "This is to certify that {name} has been employed by {en} since {since} and is currently working \
                     with us, with the monthly salary below."
                ),
                format!(
                    "نؤكد بموجب هذا أن {name} يعمل لدى {ar} منذ {since} وما زال يعمل معنا حالياً، براتب شهري محدد أدناه."
                ),
            ],
            vec![
                "This certificate is issued at the employee's request, without any liability on the part of the company."
                    .into(),
                "يتم إصدار هذه الشهادة بناءً على طلب الموظف، دون أي مسؤولية من جانب الشركة.".into(),
                sign,
                signatory,
            ],
        ),
    };
    let [en_line, ar_line] = sentence;
    Letter {
        addressee,
        by: Some(by.to_string()),
        issued_at: Some(rfc3339(OffsetDateTime::now_utc())),
        intro: vec![format!("{employer} · No. {prefix}-{number:04} · {today}"), to, en_line, ar_line],
        title: Some(title),
        rows,
        outro,
        ..Default::default()
    }
}

/// Issues a certificate (`kind` experience or salary, numbered per company and kind, audited as
/// `people.certificate_issued`), answering the employee's request when `request_id` names one. It shows pay, so it
/// needs payroll as well as People (`access.rs`).
async fn issue_certificate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CertificateIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    if !CERTIFICATES.contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    e.opt_text("addressee", &req.addressee, 200);
    e.finish()?;
    let (rows, since) = match req.kind.as_str() {
        "experience" => {
            let rows = crate::payroll::certificate_fields(&st, &ctx, id).await?;
            let since = rows.get(1).map(|r| r.1.clone()).unwrap_or_default();
            (rows, since)
        }
        _ => {
            let (rows, d) = crate::payroll::salary_fields(&st, &ctx, id).await?;
            (rows, d.joining_date)
        }
    };
    let name = rows.first().map(|r| r.1.clone()).unwrap_or_default();
    let company = ctx.profile(&st.db).await?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("certificates:{}", ctx.id))
        .execute(&mut *tx)
        .await?;
    // The request answered: still open, of this employee and kind; it keeps its addressee unless HR gives one.
    let request = match req.request_id {
        Some(r) => {
            let enc: Vec<u8> = sqlx::query_scalar(
                "SELECT data FROM employee_certificates WHERE id = $1 AND company_id = $2 AND employee_id = $3 \
                 AND kind = $4 AND status = 'requested' FOR UPDATE",
            )
            .bind(r)
            .bind(ctx.id)
            .bind(id)
            .bind(&req.kind)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::conflict("not_requested", "This request was already answered"))?;
            Some((r, open_doc::<Letter>(&ctx.dek, "employee_certificates", r, &enc)?))
        }
        None => None,
    };
    let number: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(number), 0) + 1 FROM employee_certificates WHERE company_id = $1 AND kind = $2",
    )
    .bind(ctx.id)
    .bind(&req.kind)
    .fetch_one(&mut *tx)
    .await?;
    let addressee = req.addressee.or_else(|| request.as_ref().and_then(|(_, l)| l.addressee.clone()));
    let mut stored = letter(&req.kind, number, &company, (&name, &since), rows, addressee, &ctx.auth.name);
    let cert = match request {
        Some((r, asked)) => {
            stored.requested_by = asked.requested_by;
            sqlx::query("UPDATE employee_certificates SET status = 'issued', number = $2, data = $3 WHERE id = $1")
                .bind(r)
                .bind(number)
                .bind(seal_doc(&ctx.dek, "employee_certificates", r, &stored))
                .execute(&mut *tx)
                .await?;
            r
        }
        None => {
            let cert = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO employee_certificates (id, company_id, employee_id, kind, number, status, data) \
                 VALUES ($1, $2, $3, $4, $5, 'issued', $6)",
            )
            .bind(cert)
            .bind(ctx.id)
            .bind(id)
            .bind(&req.kind)
            .bind(number)
            .bind(seal_doc(&ctx.dek, "employee_certificates", cert, &stored))
            .execute(&mut *tx)
            .await?;
            cert
        }
    };
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "people.certificate_issued",
        json!({ "employee_id": id, "certificate_id": cert, "kind": req.kind, "number": number }),
    )
    .await;
    let prefix = if req.kind == "experience" { "experience" } else { "salary" };
    Ok(crate::io::download("application/pdf", format!("{prefix}-certificate-{number:04}.pdf"), stored.pdf()?))
}

/// Refuses an employee's request for a certificate, with a reason they see.
async fn reject_certificate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, cert)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    e.opt_text("note", &req.note, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let enc: Vec<u8> = sqlx::query_scalar(
        "SELECT data FROM employee_certificates WHERE id = $1 AND company_id = $2 AND employee_id = $3 \
         AND status = 'requested' FOR UPDATE",
    )
    .bind(cert)
    .bind(ctx.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("not_requested", "This request was already answered"))?;
    let mut l: Letter = open_doc(&ctx.dek, "employee_certificates", cert, &enc)?;
    (l.note, l.by) = (req.note, Some(ctx.auth.name.clone()));
    sqlx::query("UPDATE employee_certificates SET status = 'rejected', data = $2 WHERE id = $1")
        .bind(cert)
        .bind(seal_doc(&ctx.dek, "employee_certificates", cert, &l))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "people.certificate_rejected", json!({ "employee_id": id, "certificate_id": cert })).await;
    Ok(Json(json!({ "id": cert, "status": "rejected" })))
}

#[derive(Deserialize)]
struct RequestIn {
    kind: String,
    #[serde(default)]
    addressee: Option<String>,
}

/// Self-service: the employee asks HR for a certificate, one open request of a kind at a time.
async fn request_certificate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<RequestIn>,
) -> AppResult<Response> {
    let mut e = Errors::default();
    if !CERTIFICATES.contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    e.opt_text("addressee", &req.addressee, 200);
    e.finish()?;
    st.guard.hit(&format!("people-certificate:{}", ctx.auth.user_id), 10, 3600).await?;
    let me = load_mine(&st, &ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    // Two requests at once: the second waits here, then sees the first.
    sqlx::query("SELECT 1 FROM employees WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(me.id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM employee_certificates WHERE employee_id = $1 AND kind = $2 AND status = 'requested')",
    )
    .bind(me.id)
    .bind(&req.kind)
    .fetch_one(&mut *tx)
    .await?;
    if open {
        return Err(AppError::conflict("already_requested", "You already asked for this certificate"));
    }
    let id = Uuid::now_v7();
    let asked = Letter { addressee: req.addressee, requested_by: Some(ctx.auth.name.clone()), ..Default::default() };
    sqlx::query(
        "INSERT INTO employee_certificates (id, company_id, employee_id, kind, status, data) \
         VALUES ($1, $2, $3, $4, 'requested', $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(me.id)
    .bind(&req.kind)
    .bind(seal_doc(&ctx.dek, "employee_certificates", id, &asked))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "people.certificate_requested",
        json!({ "employee_id": me.id, "certificate_id": id, "kind": req.kind }),
    )
    .await;
    let out = json!({ "id": id, "kind": req.kind, "status": "requested", "addressee": asked.addressee });
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// Self-service: an issued certificate of the employee's own, as it was issued.
async fn my_certificate(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, cert)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let me = load_mine(&st, &ctx).await?;
    let (kind, enc): (String, Vec<u8>) = sqlx::query_as(
        "SELECT kind, data FROM employee_certificates WHERE id = $1 AND company_id = $2 AND employee_id = $3 \
         AND status = 'issued'",
    )
    .bind(cert)
    .bind(ctx.id)
    .bind(me.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let pdf = open_doc::<Letter>(&ctx.dek, "employee_certificates", cert, &enc)?.pdf()?;
    Ok(crate::io::download("application/pdf", format!("{kind}-certificate.pdf"), pdf))
}

/// Self-service: the employee's own payslip of an approved or paid run.
async fn my_payslip(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, run)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let me = load_mine(&st, &ctx).await?;
    let (name, pdf) = crate::payroll::payslip::own(&st, &ctx, me.id, run).await?;
    Ok(crate::io::download("application/pdf", name, pdf))
}

// --- Emiratisation --------------------------------------------------------------------------------------------

/// A current employee as the Emiratisation targets see them: in a skilled job or not, and for a UAE national whether
/// they are insured with the pension fund and paid the minimum wage for nationals (`payroll::emiratis`).
pub struct Staff {
    pub id: Uuid,
    pub name: String,
    pub skilled: bool,
    pub emirati: Option<(bool, bool)>,
}

/// MoHRE's Emiratisation targets at `as_of` (docs/PEOPLE.md "Emiratisation"; not verified against the resolutions'
/// text). Companies of 50 employees or more: Emiratis in 2% of their skilled jobs by 31 December 2022, one percentage
/// point more each half-year after (30 June and 31 December), 10% by 31 December 2026, a fraction of a person counted
/// as one. Companies of 20–49 in the listed sectors: one Emirati in 2024, two from 2025. An Emirati counts when insured
/// with the pension fund and paid at least the minimum wage for nationals (in a skilled job, in the larger band). The
/// shortfall costs the yearly contribution per Emirati missing.
pub fn emiratisation(as_of: Date, staff: &[Staff], s: &Emiratisation) -> Value {
    use time::Month;
    let skilled = staff.iter().filter(|x| x.skilled).count();
    let band = s.band.clone().or_else(|| {
        match staff.len() {
            50.. => Some("large"),
            20..=49 => Some("small"),
            _ => None,
        }
        .map(String::from)
    });
    let large = band.as_deref() == Some("large");
    let applies = large || (band.as_deref() == Some("small") && s.listed_sector);
    let year = as_of.year();
    let day = |m: Month, d: u8| Date::from_calendar_date(year, m, d).expect("a date");
    let deadline = if large && as_of <= day(Month::June, 30) { day(Month::June, 30) } else { day(Month::December, 31) };
    let (rate, target) = match (applies, large) {
        (false, _) => (None, 0),
        (true, true) => {
            let halves = (year - 2022) * 2 - i32::from(deadline.month() == Month::June);
            let rate = if halves < 0 { 0 } else { (2 + halves).min(10) };
            (Some(Decimal::from(rate)), (skilled * rate as usize).div_ceil(100))
        }
        (true, false) => (None, (year - 2023).clamp(0, 2) as usize),
    };
    let counts = |x: &Staff| x.emirati.is_some_and(|(insured, paid)| insured && paid) && (!large || x.skilled);
    let counted = staff.iter().filter(|x| counts(x)).count();
    let not_counted: Vec<Value> = staff
        .iter()
        .filter_map(|x| {
            let (insured, paid) = x.emirati.filter(|_| !counts(x))?;
            let reason = if !insured {
                "no_pension"
            } else if !paid {
                "below_minimum_wage"
            } else {
                "not_skilled"
            };
            Some(json!({ "employee_id": x.id, "name": x.name, "reason": reason }))
        })
        .collect();
    let shortfall = target.saturating_sub(counted);
    let fine = s.fine.unwrap_or(Decimal::from(120_000));
    json!({
        "as_of": as_of.to_string(), "employees": staff.len(), "skilled": skilled, "band": band, "applies": applies,
        "deadline": deadline.to_string(), "rate": rate, "target": target,
        "emiratis": staff.iter().filter(|x| x.emirati.is_some()).count(), "counted": counted, "not_counted": not_counted,
        "shortfall": shortfall, "fine_per_emirati": fine, "fine": crate::calc::round2(fine * Decimal::from(shortfall)),
    })
}

async fn emiratisation_at(st: &AppState, ctx: &CompanyCtx, as_of: Date) -> AppResult<Value> {
    let emiratis = crate::payroll::emiratis(st, ctx, as_of).await?;
    let employed = |p: &Person| {
        v::parse_date(&p.data.joining_date).is_some_and(|j| j <= as_of)
            && p.data.end_date.as_deref().and_then(v::parse_date).is_none_or(|end| end >= as_of)
    };
    // Partners and contractors marked not on payroll are no employees of the company (docs/PAYROLL.md "Pay terms").
    let staff: Vec<Staff> = load_all(st, ctx)
        .await?
        .into_iter()
        .filter(|p| !p.data.off_payroll && employed(p))
        .map(|p| Staff { id: p.id, skilled: p.hr.skilled, emirati: emiratis.get(&p.id).copied(), name: p.data.name })
        .collect();
    Ok(emiratisation(as_of, &staff, &load_settings(st, ctx).await?.emiratisation))
}

#[derive(Deserialize)]
struct AsOfQuery {
    as_of: Option<String>,
}

/// GET /people/emiratisation?as_of=: the targets, the Emiratis counted and the shortfall at that date.
async fn get_emiratisation(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AsOfQuery>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let as_of = match q.as_of.as_deref() {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("as_of", "invalid_date"))?,
        None => crate::invoices::today(),
    };
    Ok(Json(emiratisation_at(&st, &ctx, as_of).await?))
}

/// A profile as People shows it to this member: to who reaches payroll also the first day of a change of pay still to
/// come, never its amounts. An employee's own profile (`read_me`) says nothing of it. `updated_at`: the version an edit
/// sends back.
fn shown(ctx: &CompanyCtx, p: &Person) -> Value {
    let mut o = p.to_json();
    o["updated_at"] = json!(crate::rfc3339(p.updated_at));
    if ctx.reaches(crate::access::Area::Payroll, false) {
        o["pay_changes_on"] = json!(p.data.coming(crate::invoices::today()).map(|d| d.to_string()));
    }
    o
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    // Certificates employees asked for, which HR answers on their profile.
    let asked: HashMap<Uuid, i64> = sqlx::query_as::<_, (Uuid, i64)>(
        "SELECT employee_id, count(*) FROM employee_certificates WHERE company_id = $1 AND status = 'requested' \
         GROUP BY employee_id",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    let people = load_all(&st, &ctx).await?;
    Ok(Json(
        people
            .iter()
            .map(|p| {
                let mut o = shown(&ctx, p);
                o["certificate_requests"] = json!(asked.get(&p.id).copied().unwrap_or(0));
                o
            })
            .collect(),
    ))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut out = shown(&ctx, &load_one(&st, &ctx, id).await?);
    let today = crate::invoices::today();
    out["documents"] =
        json!(load_docs(&st, &ctx, Some(id)).await?.iter().map(|d| d.to_json(today)).collect::<Vec<_>>());
    Ok(Json(out))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut p): Input<ProfileIn>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    check_profile(&st, &ctx, None, &p).await?;
    checked_fields(&st, &ctx, None, &mut p).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let person = store_profile(&mut tx, &ctx, None, &p).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "people.profile_created", json!({ "employee_id": person.id, "pay": p.pay_audit() })).await;
    emit(&st, &ctx, person.id, "created", &[]).await;
    Ok((StatusCode::CREATED, Json(shown(&ctx, &person))).into_response())
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut p): Input<ProfileIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    check_profile(&st, &ctx, Some(id), &p).await?;
    let fields = checked_fields(&st, &ctx, Some(id), &mut p).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let person = store_profile(&mut tx, &ctx, Some(id), &p).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "people.profile_updated", json!({ "employee_id": id, "user_id": p.user_id })).await;
    emit(&st, &ctx, id, "updated", &fields).await;
    Ok(Json(shown(&ctx, &person)))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    crate::payroll::remove_employee(&st, &ctx, id).await?;
    ctx.audit(&st.db, "people.profile_deleted", json!({ "employee_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn org_chart(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let today = crate::invoices::today();
    let people: Vec<(Uuid, Option<Uuid>, Value)> = load_all(&st, &ctx)
        .await?
        .into_iter()
        .filter(|p| !p.left(today))
        .map(|p| {
            let card = json!({ "id": p.id, "name": p.data.name, "designation": p.data.designation,
                               "department": p.data.department });
            (p.id, p.hr.manager_id, card)
        })
        .collect();
    Ok(Json(json!({ "roots": org_tree(&people) })))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_settings(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<Settings>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    s.reminder_days.sort_unstable_by(|a, b| b.cmp(a));
    s.reminder_days.dedup();
    let mut e = Errors::default();
    if !(1..=5).contains(&s.reminder_days.len()) || s.reminder_days.iter().any(|d| !(1..=365).contains(d)) {
        e.add("reminder_days", "invalid");
    }
    // At least a month, so a rejected applicant can still be reached; three years at most (PDPL Art. 5(7)).
    if !(30..=1095).contains(&s.retention_days) {
        e.add("retention_days", "out_of_range");
    }
    if !(2..=12).contains(&s.stages.len()) {
        e.add("stages", "invalid");
    }
    let mut ids = HashSet::new();
    for (i, x) in s.stages.iter().enumerate() {
        let ok = (1..=30).contains(&x.id.len())
            && x.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok || !ids.insert(x.id.clone()) {
            e.add(format!("stages.{i}.id"), "invalid");
        }
        e.text(&format!("stages.{i}.name"), &x.name, 1, 60);
    }
    let em = &s.emiratisation;
    e.opt("emiratisation.band", &em.band, |b| ["large", "small"].contains(&b), "invalid");
    if let Some(f) = em.fine {
        e.decimal("emiratisation.fine", f, Decimal::ZERO, Decimal::from(10_000_000), 2);
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // Active applicants keep a stage that still exists.
    let used: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT stage FROM applicants WHERE company_id = $1 AND status = 'active' AND stage <> ''",
    )
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    if used.iter().any(|u| !ids.contains(u)) {
        return Err(AppError::field("stages", "stage_has_applicants"));
    }
    sqlx::query(
        "INSERT INTO people_settings (company_id, reminder_days, retention_days, data) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id) DO UPDATE SET reminder_days = $2, retention_days = $3, data = $4",
    )
    .bind(ctx.id)
    .bind(&s.reminder_days)
    .bind(s.retention_days)
    .bind(seal_doc(
        &ctx.dek,
        "people_settings",
        ctx.id,
        &Sealed { stages: s.stages.clone(), emiratisation: s.emiratisation.clone() },
    ))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "people.settings_updated",
        json!({ "reminder_days": s.reminder_days, "retention_days": s.retention_days }),
    )
    .await;
    crate::recruit::refresh_careers(&st, &ctx).await; // the consent text names the retention period
    Ok(Json(s))
}

/// Every document that counts (current and pending), with its employee, for the expiry report and approvals.
async fn list_docs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(docs_report(&st, &ctx, None).await?))
}

/// Current and pending documents with the employee's name, soonest expiry first; `within`: only those
/// expiring within that many days (or expired). Leavers' documents are left out once a last working day is set,
/// as in the bell (`reminded = 0`).
async fn docs_report(st: &AppState, ctx: &CompanyCtx, within: Option<i64>) -> AppResult<Vec<Value>> {
    let today = crate::invoices::today();
    let people: HashMap<Uuid, Person> = load_all(st, ctx).await?.into_iter().map(|p| (p.id, p)).collect();
    let mut docs: Vec<Doc> = load_docs(st, ctx, None)
        .await?
        .into_iter()
        .filter(|d| d.status == "current" || d.status == "pending")
        .filter(|d| people.get(&d.employee_id).is_some_and(|p| p.data.end_date.is_none()))
        .filter(|d| within.is_none_or(|w| d.expires_on.is_some_and(|x| (x - today).whole_days() <= w)))
        .collect();
    docs.sort_by_key(|d| d.expires_on.unwrap_or(Date::MAX));
    Ok(docs
        .iter()
        .map(|d| {
            let mut o = d.to_json(today);
            o["employee_name"] = json!(people[&d.employee_id].data.name);
            o
        })
        .collect())
}

async fn add_document(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DocIn>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let who = load_one(&st, &ctx, id).await?;
    let d = add_doc(&st, &ctx, &who, &req, "current").await?;
    ctx.audit(&st.db, "people.document_added", json!({ "employee_id": id, "document_id": d.id, "kind": d.kind })).await;
    Ok((StatusCode::CREATED, Json(d.to_json(crate::invoices::today()))).into_response())
}

async fn update_doc(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
    Input(req): Input<DocIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut d = load_doc(&st, &ctx, doc).await?;
    let input = DocIn { kind: d.kind.clone(), ..req }; // the kind stays
    let (expires, file) = input.check()?;
    if let Some((bytes, _)) = &file {
        crate::files::scan::ensure_clean(&st, bytes, "file").await?;
    }
    let mut data = input.data(file.as_ref().map(|f| f.1).or(d.data.mime.as_deref()), &d.data.added_by);
    data.decided_by = d.data.decided_by.clone();
    if file.is_none() {
        data.filename = d.data.filename.clone();
    }
    let mut tx = ctx.begin(&st.db).await?;
    // A new expiry date starts the reminders again (none for a leaver's: `store_profile`).
    sqlx::query(
        "UPDATE employee_documents SET data = $3, expires_on = $4, file_enc = COALESCE($5, file_enc), updated_at = now(), \
         reminded = CASE WHEN expires_on IS NOT DISTINCT FROM $4 OR reminded = 0 THEN reminded END \
         WHERE id = $1 AND company_id = $2",
    )
    .bind(doc)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "employee_documents", doc, &data))
    .bind(expires)
    .bind(file.as_ref().map(|(b, _)| crypto::encrypt(&ctx.dek, format!("employee_documents-file:{doc}").as_bytes(), b)))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "people.document_updated", json!({ "document_id": doc })).await;
    (d.data, d.expires_on, d.has_file) = (data, expires, d.has_file || file.is_some());
    Ok(Json(d.to_json(crate::invoices::today())))
}

async fn delete_doc(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let done = sqlx::query("DELETE FROM employee_documents WHERE id = $1 AND company_id = $2")
        .bind(doc)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "people.document_deleted", json!({ "document_id": doc })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_doc_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let d = load_doc(&st, &ctx, doc).await?;
    doc_file(&st, &ctx, &d).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    note: Option<String>,
}

/// HR accepts (`approve`) or refuses an upload of the employee's; an accepted one replaces the older of its kind.
async fn decide(st: &AppState, ctx: &CompanyCtx, doc: Uuid, approve: bool, note: Option<String>) -> AppResult<Value> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    e.opt_text("note", &note, 500);
    e.finish()?;
    let mut d = load_doc(st, ctx, doc).await?;
    if d.status != "pending" {
        return Err(AppError::conflict("not_pending", "This document was already decided"));
    }
    d.status = if approve { "current" } else { "rejected" }.into();
    d.data.decided_by = Some(ctx.auth.name.clone());
    if !approve {
        d.data.note = note;
    }
    let mut tx = ctx.begin(&st.db).await?;
    let done = sqlx::query(
        "UPDATE employee_documents SET status = $3, data = $4, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND status = 'pending'",
    )
    .bind(doc)
    .bind(ctx.id)
    .bind(&d.status)
    .bind(seal_doc(&ctx.dek, "employee_documents", doc, &d.data))
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::conflict("not_pending", "This document was already decided"));
    }
    if approve {
        replace_older(&mut tx, d.employee_id, &d.kind, doc).await?;
    }
    tx.commit().await?;
    let action = if approve { "people.document_approved" } else { "people.document_rejected" };
    ctx.audit(&st.db, action, json!({ "document_id": doc, "employee_id": d.employee_id })).await;
    Ok(d.to_json(crate::invoices::today()))
}

async fn approve_doc(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, doc, true, None).await?))
}

async fn reject_doc(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    Ok(Json(decide(&st, &ctx, doc, false, req.note).await?))
}

// --- Self-service: a member linked to an employee sees and updates their own record only --------------------

async fn read_me(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let me = load_mine(&st, &ctx).await?;
    let mut out = me.to_json();
    out["updated_at"] = json!(rfc3339(me.updated_at));
    // HR's own notes on the person: the on/offboarding checklist and a planned end date (an exit not yet
    // announced), the admin-only custom fields, Payroll's readiness.
    if let Some(o) = out.as_object_mut() {
        for k in ["checklist", "end_date", "custom_fields", "payroll_ready", "off_payroll"] {
            o.remove(k);
        }
    }
    let manager = match me.hr.manager_id {
        Some(m) => load_one(&st, &ctx, m).await.ok().map(|p| p.data.name),
        None => None,
    };
    out["manager_name"] = json!(manager);
    let today = crate::invoices::today();
    out["documents"] =
        json!(load_docs(&st, &ctx, Some(me.id)).await?.iter().map(|d| d.to_json(today)).collect::<Vec<_>>());
    // Their own payslips and certificates (B136): approved and paid runs only.
    out["payslips"] = json!(crate::payroll::payslip::list(&st, &ctx, me.id).await?);
    out["certificates"] = json!(certificates(&st, &ctx, me.id).await?);
    Ok(Json(out))
}

/// The contacts as the employee sends them, with `updated_at` of the version they started from (`payroll::unchanged`).
#[derive(Deserialize)]
struct MeIn {
    #[serde(flatten)]
    contact: Contact,
    updated_at: Option<String>,
}

async fn update_me(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(MeIn { contact: c, updated_at }): Input<MeIn>,
) -> AppResult<Json<Value>> {
    let mut e = Errors::default();
    check_contact(&c, &mut e, "");
    e.finish()?;
    let id = load_mine(&st, &ctx).await?.id;
    let mut tx = ctx.begin(&st.db).await?;
    let enc: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT hr_enc FROM employees WHERE id = $1 AND company_id = $2 AND user_id = $3 FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    crate::payroll::unchanged(&mut tx, &ctx, id, &updated_at).await?;
    let mut hr: HrData = enc.map(|h| open_doc(&ctx.dek, "employees-hr", id, &h)).transpose()?.unwrap_or_default();
    hr.personal = c;
    sqlx::query("UPDATE employees SET hr_enc = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(seal_doc(&ctx.dek, "employees-hr", id, &hr))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "people.self_updated", json!({ "employee_id": id })).await;
    read_me(State(st), ctx).await
}

async fn upload_mine(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<DocIn>) -> AppResult<Response> {
    st.guard.hit(&format!("people-upload:{}", ctx.auth.user_id), 30, 3600).await?;
    let me = load_mine(&st, &ctx).await?;
    let d = add_doc(&st, &ctx, &me, &req, "pending").await?;
    ctx.audit(
        &st.db,
        "people.document_submitted",
        json!({ "employee_id": me.id, "document_id": d.id, "kind": d.kind }),
    )
    .await;
    Ok((StatusCode::CREATED, Json(d.to_json(crate::invoices::today()))).into_response())
}

async fn my_doc_file(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, doc)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let me = load_mine(&st, &ctx).await?;
    let d = load_doc(&st, &ctx, doc).await?;
    if d.employee_id != me.id {
        return Err(AppError::not_found());
    }
    doc_file(&st, &ctx, &d).await
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_people",
        description: "Employees' HR profiles: job title, department, manager, contract type and dates, probation end, \
                      notice period, work contacts. No pay (that is payroll). Admins only.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || json!({ "type": "object", "properties": { "include_leavers": { "type": "boolean" } }, "required": [] }),
    },
    Tool {
        name: "list_expiring_documents",
        description: "Employee documents (passport, residence visa, Emirates ID, work permit, health insurance, driving \
                      licence) that expire within a number of days or have expired, soonest first, plus uploads waiting \
                      for HR approval.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || json!({ "type": "object", "properties": { "days": { "type": "integer", "description": "Default 60" } }, "required": [] }),
    },
    Tool {
        name: "list_applicants",
        description: "Recruitment: job positions and their applicants with stage, status, rating and next interview.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || json!({ "type": "object", "properties": { "status": { "type": "string", "enum": ["active", "hired", "rejected"] } }, "required": [] }),
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "employees.hr_enc",
        aad: "employees-hr",
        select: "SELECT id, hr_enc AS data FROM employees WHERE company_id = $1 AND hr_enc IS NOT NULL",
        update: "UPDATE employees SET hr_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "employee_documents.data",
        aad: "employee_documents",
        select: "SELECT id, data FROM employee_documents WHERE company_id = $1",
        update: "UPDATE employee_documents SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "employee_documents.file_enc",
        aad: "employee_documents-file",
        select: "SELECT id, file_enc AS data FROM employee_documents WHERE company_id = $1 AND file_enc IS NOT NULL",
        update: "UPDATE employee_documents SET file_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "employee_certificates.data",
        aad: "employee_certificates",
        select: "SELECT id, data FROM employee_certificates WHERE company_id = $1",
        update: "UPDATE employee_certificates SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "people_settings.data",
        aad: "people_settings",
        select: "SELECT company_id AS id, data FROM people_settings WHERE company_id = $1 AND data IS NOT NULL",
        update: "UPDATE people_settings SET data = $2 WHERE company_id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    match name {
        "list_people" => {
            let today = crate::invoices::today();
            let all = load_all(st, ctx).await?;
            let names: HashMap<Uuid, String> = all.iter().map(|p| (p.id, p.data.name.clone())).collect();
            let list: Vec<Value> = all
                .iter()
                .filter(|p| input["include_leavers"] == true || !p.left(today))
                .map(|p| {
                    let h = &p.hr;
                    json!({ "id": p.id, "name": p.data.name, "designation": p.data.designation, "department": p.data.department,
                            "manager": h.manager_id.and_then(|m| names.get(&m)), "nationality": p.data.nationality,
                            "joining_date": p.data.joining_date, "end_date": p.data.end_date, "contract_type": h.contract_type,
                            "contract_end": h.contract_end, "probation_end": h.probation_end, "notice_days": h.notice_days,
                            "work_email": h.work_email, "work_phone": h.work_phone })
                })
                .collect();
            Ok((json!({ "people": list }), None))
        }
        "list_expiring_documents" => {
            let days = input["days"].as_i64().unwrap_or(60).clamp(0, 3650);
            let expiring = docs_report(st, ctx, Some(days)).await?;
            let pending: Vec<Value> =
                docs_report(st, ctx, None).await?.into_iter().filter(|d| d["status"] == "pending").collect();
            Ok((json!({ "within_days": days, "expiring": expiring, "pending_approval": pending }), None))
        }
        "list_applicants" => Ok((crate::recruit::summary(st, ctx, input["status"].as_str()).await?, None)),
        _ => Ok((json!({ "error": "unknown tool" }), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminders_fire_once_per_stage() {
        let stages = [60, 30, 7];
        assert_eq!(due_stage(90, &stages, None), None, "not yet");
        assert_eq!(due_stage(60, &stages, None), Some(60));
        assert_eq!(due_stage(45, &stages, Some(60)), None, "60 was sent");
        assert_eq!(due_stage(30, &stages, Some(60)), Some(30));
        assert_eq!(due_stage(5, &stages, Some(60)), Some(7), "a missed stage is not sent twice");
        assert_eq!(due_stage(-3, &stages, None), Some(7), "added already expired: one reminder");
        assert_eq!(due_stage(-3, &stages, Some(7)), None);
        assert_eq!(due_stage(10, &stages, Some(0)), None, "a leaver's documents stay quiet");
    }

    #[test]
    fn managers_form_a_tree() {
        let [a, b, c, d] = [1u128, 2, 3, 4].map(Uuid::from_u128);
        let managers = HashMap::from([(a, None), (b, Some(a)), (c, Some(b)), (d, None)]);
        assert!(creates_cycle(&managers, a, c), "a under its own report");
        assert!(creates_cycle(&managers, a, a));
        assert!(!creates_cycle(&managers, d, c));
        let card = |id: Uuid| json!({ "id": id });
        let tree = org_tree(&[
            (a, None, card(a)),
            (b, Some(a), card(b)),
            (c, Some(b), card(c)),
            (d, Some(Uuid::nil()), card(d)),
        ]);
        assert_eq!(tree.len(), 2, "the top and someone whose manager is gone");
        assert_eq!(tree[0]["reports"][0]["reports"][0]["id"], json!(c));
        let looped = org_tree(&[(a, Some(b), card(a)), (b, Some(a), card(b))]);
        assert_eq!(looped.len(), 1, "a loop still shows everyone once");
        assert_eq!(looped[0]["reports"][0]["id"], json!(b));
    }

    /// B140: MoHRE's targets for companies of 50 or more and of 20–49 in the listed sectors.
    #[test]
    fn emiratisation_targets() {
        let staff = |n: usize, skilled: usize, emiratis: &[(bool, bool)]| -> Vec<Staff> {
            (0..n)
                .map(|i| Staff {
                    id: Uuid::from_u128(i as u128 + 1),
                    name: format!("E{i}"),
                    skilled: i < skilled,
                    emirati: emiratis.get(i).copied(),
                })
                .collect()
        };
        // 60 employees, 40 skilled, 2 Emiratis, one paid AED 5,500: 1 counted, 4 due by 31 December 2026, 3 short.
        let s = Emiratisation::default();
        let r = emiratisation(time::macros::date!(2026 - 12 - 31), &staff(60, 40, &[(true, true), (true, false)]), &s);
        assert_eq!(
            (&r["band"], &r["target"], &r["counted"], &r["shortfall"], &r["fine"]),
            (&json!("large"), &json!(4), &json!(1), &json!(3), &json!("360000.00"))
        );
        assert_eq!(r["not_counted"][0]["reason"], "below_minimum_wage");
        // 9% by 30 June 2026; a fraction of a person counts as one (41 × 9% = 3.69: 4).
        let r = emiratisation(time::macros::date!(2026 - 06 - 30), &staff(60, 41, &[]), &s);
        assert_eq!((&r["rate"], &r["target"], &r["deadline"]), (&json!("9"), &json!(4), &json!("2026-06-30")));
        // 20–49 employees in a listed sector: two Emiratis from 2025; one counted leaves one missing.
        let small = Emiratisation { listed_sector: true, ..Default::default() };
        let r = emiratisation(time::macros::date!(2026 - 03 - 01), &staff(25, 0, &[(true, true)]), &small);
        assert_eq!((&r["band"], &r["target"], &r["shortfall"]), (&json!("small"), &json!(2), &json!(1)));
        assert_eq!(emiratisation(time::macros::date!(2024 - 05 - 01), &staff(25, 0, &[]), &small)["target"], 1);
        // Outside the sectors, or below 20 employees: no target.
        assert_eq!(emiratisation(time::macros::date!(2026 - 03 - 01), &staff(25, 0, &[]), &s)["applies"], false);
        assert_eq!(emiratisation(time::macros::date!(2026 - 03 - 01), &staff(12, 12, &[]), &s)["target"], 0);
        // An uninsured Emirati in a skilled job does not count either.
        let r = emiratisation(time::macros::date!(2026 - 12 - 31), &staff(50, 10, &[(false, true)]), &s);
        assert_eq!((&r["counted"], &r["not_counted"][0]["reason"]), (&json!(0), &json!("no_pension")));
    }

    /// B138: a temporary contract earns no gratuity when shorter than a year (Executive Regulation Art. 30(2)).
    #[test]
    fn a_temporary_contract_under_a_year() {
        use time::macros::date;
        let joining = date!(2026 - 01 - 01);
        assert!(under_a_year(joining, date!(2026 - 10 - 31)), "ten months");
        assert!(under_a_year(joining, date!(2026 - 12 - 30)), "a day short of a year");
        assert!(!under_a_year(joining, date!(2026 - 12 - 31)), "a full year");
        assert!(!under_a_year(joining, date!(2027 - 06 - 30)));
        let leap = |end| under_a_year(date!(2028 - 01 - 01), end);
        assert!(leap(date!(2028 - 12 - 29)) && !leap(date!(2028 - 12 - 30)), "365 days, 29 February among them");
        // A six-month contract the worker was kept on past: their actual service decides.
        let worker = |end: Option<&str>| Person {
            id: Uuid::nil(),
            data: crate::payroll::EmployeeData {
                joining_date: "2026-01-01".into(),
                end_date: end.map(Into::into),
                ..Default::default()
            },
            hr: HrData {
                contract_type: Some("temporary".into()),
                contract_end: Some("2026-06-30".into()),
                ..Default::default()
            },
            user_id: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let early = date!(2026 - 09 - 01);
        assert!(short_temporary_on(&worker(None), early), "still under a year of service");
        assert!(!short_temporary_on(&worker(None), date!(2027 - 01 - 01)), "still employed after a year");
        assert!(short_temporary_on(&worker(Some("2026-06-30")), date!(2028 - 01 - 01)), "left at the contract end");
        assert!(!short_temporary_on(&worker(Some("2027-03-31")), early), "end date 15 months in");
    }

    #[test]
    fn contract_terms_follow_the_labour_law() {
        let mut e = Errors::default();
        let hr = HrData {
            probation_end: Some("2026-08-02".into()),
            notice_days: Some(20),
            contract_type: Some("full_time".into()),
            ..Default::default()
        };
        hr.check(v::parse_date("2026-02-01"), &mut e);
        let fields: Vec<&str> = e.0.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(fields, ["probation_end", "notice_days"]);
        let mut e = Errors::default();
        let hr = HrData { probation_end: Some("2026-08-01".into()), notice_days: Some(90), ..Default::default() };
        hr.check(v::parse_date("2026-02-01"), &mut e);
        assert!(e.0.is_empty(), "six months and 90 days are the limits");
    }
}
