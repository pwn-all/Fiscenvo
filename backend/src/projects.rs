//! Projects and time tracking: projects with billing terms and budgets, time entries with a server-
//! side timer and a weekly timesheet, expenses and invoice lines tagged to a project, invoicing of
//! unbilled time and expenses, and project profitability. Rules: docs/PROJECTS.md.
//!
//! Project details and time entries are encrypted with the company key; plaintext are only ids, the
//! project and member of an entry, the invoice that billed it and when a running timer started.
//! "Billed" is derived from that link: trashing the invoice releases its entries and expenses again.
use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::agent::{ChatAction, tool_decimal, tool_id};
use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceInput, Line};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, customers, expenses, items, rfc3339};

pub const BILLING: [&str; 4] = ["project_rate", "member_rate", "fixed_fee", "non_billable"];
pub const STATUSES: [&str; 3] = ["active", "completed", "archived"];
const MAX: i64 = 1_000_000_000;
/// One entry covers at most a day.
const DAY_MINUTES: u32 = 24 * 60;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct MemberRate {
    pub user_id: Uuid,
    /// Billing rate per hour in the project currency (`member_rate` projects).
    pub rate: Option<Decimal>,
    /// What an hour of this member costs the company, in AED.
    pub cost_rate: Option<Decimal>,
}

/// Fields a user edits (encrypted in `projects.data`).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct ProjectData {
    pub name: String,
    pub code: Option<String>,
    /// Who the project is invoiced to (not needed for non-billable projects).
    pub customer_id: Option<Uuid>,
    pub status: String,
    /// project_rate | member_rate | fixed_fee | non_billable
    pub billing: String,
    pub currency: String,
    /// Per hour; also the fallback for members without their own rate.
    pub hourly_rate: Option<Decimal>,
    pub fixed_fee: Option<Decimal>,
    pub budget_hours: Option<Decimal>,
    /// AED; compared with time (at its billing rate, else its cost rate) plus expenses.
    pub budget_amount: Option<Decimal>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub notes: Option<String>,
    /// VAT category of the invoice lines this project creates.
    pub tax_category: String,
    /// Exemption reason of an exempt (`E`) project's lines (`invoices::EXEMPTION_CODES`).
    pub exemption_code: Option<String>,
    pub members: Vec<MemberRate>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// An R&D Project the Emirates Research and Development Council pre-approved: its spend can earn the R&D Tax
    /// Credit (Cabinet Decision 215/2025 Art. 3(1)(b); Ministerial Decision 24/2026 Art. 4; docs/CORPORATE-TAX.md).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rd: Option<RdApproval>,
}

/// The Council's pre-approval of an R&D Project: the proof a claim is filed with (CD 215/2025 Art. 9(1)(a)).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RdApproval {
    pub council_ref: String,
    pub approved_on: String,
}

impl Default for ProjectData {
    fn default() -> Self {
        Self {
            name: String::new(),
            code: None,
            customer_id: None,
            status: "active".into(),
            billing: "project_rate".into(),
            currency: "AED".into(),
            hourly_rate: None,
            fixed_fee: None,
            budget_hours: None,
            budget_amount: None,
            start_date: None,
            end_date: None,
            notes: None,
            tax_category: "S".into(),
            exemption_code: None,
            members: Vec::new(),
            custom_fields: Default::default(),
            rd: None,
        }
    }
}

impl ProjectData {
    fn normalize(&mut self) {
        self.currency = self.currency.to_ascii_uppercase();
        self.tax_category = self.tax_category.to_ascii_uppercase();
        if self.tax_category != "E" {
            self.exemption_code = None;
        }
        if !self.hourly() {
            self.members.iter_mut().for_each(|m| m.rate = None);
        }
        if self.billing != "fixed_fee" {
            self.fixed_fee = None;
        }
        if let Some(rd) = &mut self.rd {
            rd.council_ref = rd.council_ref.trim().to_string();
        }
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 200);
        e.opt_text("code", &self.code, 32);
        e.opt_text("notes", &self.notes, 2000);
        if !STATUSES.contains(&self.status.as_str()) {
            e.add("status", "invalid");
        }
        if !BILLING.contains(&self.billing.as_str()) {
            e.add("billing", "invalid");
        }
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        // The domestic reverse charge covers listed goods only (Decree-Law Art. 48), never project work.
        if !calc::CATEGORIES.contains(&self.tax_category.as_str()) || self.tax_category == "AE" {
            e.add("tax_category", "invalid");
        }
        if self.tax_category == "E"
            && !self.exemption_code.as_deref().is_some_and(|c| invoices::EXEMPTION_CODES.contains(&c))
        {
            e.add("exemption_code", "required");
        }
        if self.billing != "non_billable" && self.customer_id.is_none() {
            e.add("customer_id", "required");
        }
        let max = Decimal::from(MAX);
        let mut money = |field: &str, value: Option<Decimal>, required: bool| match value {
            None if required => e.add(field, "required"),
            Some(x) => e.decimal(field, x, Decimal::ZERO, max, 2),
            None => {}
        };
        money("hourly_rate", self.hourly_rate, self.billing == "project_rate");
        money("fixed_fee", self.fixed_fee, self.billing == "fixed_fee");
        money("budget_hours", self.budget_hours, false);
        money("budget_amount", self.budget_amount, false);
        for (i, m) in self.members.iter().enumerate() {
            money(&format!("members.{i}.rate"), m.rate, false);
            money(&format!("members.{i}.cost_rate"), m.cost_rate, false);
        }
        for (i, m) in self.members.iter().enumerate() {
            if self.members[..i].iter().any(|o| o.user_id == m.user_id) {
                e.add(format!("members.{i}.user_id"), "duplicate");
            }
        }
        let start = date_field(&mut e, "start_date", &self.start_date);
        if let (Some(s), Some(end)) = (start, date_field(&mut e, "end_date", &self.end_date)) {
            if end < s {
                e.add("end_date", "out_of_range");
            }
        }
        if let Some(rd) = &self.rd {
            e.text("rd.council_ref", &rd.council_ref, 1, 50);
            match v::parse_date(&rd.approved_on) {
                None => e.add("rd.approved_on", if rd.approved_on.is_empty() { "required" } else { "invalid_date" }),
                Some(d) if d > invoices::today() => e.add("rd.approved_on", "out_of_range"),
                Some(_) => {}
            }
        }
        e.finish()
    }

    /// Time is invoiced by the hour.
    pub fn hourly(&self) -> bool {
        matches!(self.billing.as_str(), "project_rate" | "member_rate")
    }

    /// Billing rate and cost rate for an hour of `user` now (each entry keeps a snapshot).
    pub fn rates_for(&self, user: Option<Uuid>) -> (Option<Decimal>, Option<Decimal>) {
        let m = self.members.iter().find(|m| Some(m.user_id) == user);
        let rate = match self.billing.as_str() {
            "project_rate" => self.hourly_rate,
            "member_rate" => m.and_then(|m| m.rate).or(self.hourly_rate),
            _ => None,
        };
        (rate, m.and_then(|m| m.cost_rate))
    }
}

fn date_field(e: &mut Errors, field: &str, value: &Option<String>) -> Option<Date> {
    let s = value.as_deref()?;
    let d = v::parse_date(s);
    if d.is_none() {
        e.add(field, "invalid_date");
    }
    d
}

#[derive(Serialize, Clone, Debug)]
pub struct Project {
    pub id: Uuid,
    #[serde(flatten)]
    pub data: ProjectData,
    pub created_at: String,
    pub updated_at: String,
}

/// One time entry (encrypted in `time_entries.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct EntryData {
    pub date: String,
    pub minutes: u32,
    pub task: Option<String>,
    pub description: Option<String>,
    /// Invoiced by the hour (only on hourly projects).
    pub billable: bool,
    /// Billing rate per hour in the project currency when the time was logged.
    pub rate: Option<Decimal>,
    /// Cost per hour in AED when the time was logged.
    pub cost_rate: Option<Decimal>,
}

impl EntryData {
    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if v::parse_date(&self.date).is_none() {
            e.add("date", if self.date.is_empty() { "required" } else { "invalid_date" });
        }
        if self.minutes == 0 || self.minutes > DAY_MINUTES {
            e.add("minutes", "out_of_range");
        }
        e.opt_text("task", &self.task, 100);
        e.opt_text("description", &self.description, 1000);
        e.finish()
    }

    /// Billing value in the project currency.
    pub fn value(&self) -> Decimal {
        self.rate.map_or(Decimal::ZERO, |r| amount(self.minutes, r))
    }

    /// Cost in AED.
    pub fn cost(&self) -> Decimal {
        self.cost_rate.map_or(Decimal::ZERO, |r| amount(self.minutes, r))
    }
}

/// `minutes` at a rate per hour, to the fils.
fn amount(minutes: u32, rate: Decimal) -> Decimal {
    round2(Decimal::from(minutes) * rate / Decimal::from(60))
}

fn hours(minutes: u32) -> Decimal {
    (Decimal::from(minutes) / Decimal::from(60)).round_dp(2).normalize()
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Uuid,
    pub project_id: Uuid,
    pub user_id: Option<Uuid>,
    /// The live (not trashed) invoice that billed it.
    pub invoice_id: Option<Uuid>,
    pub running_since: Option<OffsetDateTime>,
    pub updated_at: OffsetDateTime,
    pub data: EntryData,
}

impl Entry {
    pub fn unbilled(&self) -> bool {
        self.data.billable && self.invoice_id.is_none() && self.running_since.is_none()
    }

    fn json(&self, projects: &HashMap<Uuid, &Project>, names: &HashMap<Uuid, String>) -> Value {
        let mut out = serde_json::to_value(&self.data).expect("entry serialises");
        let o = out.as_object_mut().expect("entry is an object");
        o.insert("id".into(), json!(self.id));
        o.insert("project_id".into(), json!(self.project_id));
        o.insert("project_name".into(), json!(projects.get(&self.project_id).map(|p| &p.data.name)));
        o.insert("user_id".into(), json!(self.user_id));
        o.insert("user_name".into(), json!(self.user_id.and_then(|u| names.get(&u))));
        o.insert("invoice_id".into(), json!(self.invoice_id));
        o.insert("running_since".into(), json!(self.running_since.map(rfc3339)));
        o.insert("updated_at".into(), json!(rfc3339(self.updated_at)));
        o.insert("value".into(), json!(self.data.value()));
        out
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn project_from_row(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Project> {
    let id: Uuid = r.get("id");
    Ok(Project {
        id,
        data: open_doc(&ctx.dek, "projects", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: rfc3339(r.get("created_at")),
        updated_at: rfc3339(r.get("updated_at")),
    })
}

/// Hold the terms used to price work until its entry or draft is saved. In particular a currency
/// edit and the first time entry cannot both commit from different versions of the project.
async fn hold_project(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, project: &Project) -> AppResult<()> {
    let updated: OffsetDateTime =
        sqlx::query_scalar("SELECT updated_at FROM projects WHERE id=$1 AND company_id=$2 FOR SHARE")
            .bind(project.id)
            .bind(ctx.id)
            .fetch_one(tx)
            .await?;
    if project.updated_at != rfc3339(updated) {
        return Err(AppError::conflict("project_changed", "Reload the project to use the latest terms"));
    }
    Ok(())
}

/// Every project of the company, sorted by name.
pub async fn load_projects(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Project>> {
    let rows = sqlx::query("SELECT id, data, created_at, updated_at FROM projects WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut out = rows.iter().map(|r| project_from_row(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    out.sort_by_key(|p| p.data.name.to_lowercase());
    Ok(out)
}

/// The company's R&D Projects pre-approved by the Council (`ProjectData::rd`).
pub async fn rd_project_ids(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Uuid>> {
    Ok(load_projects(st, ctx).await?.into_iter().filter(|p| p.data.rd.is_some()).map(|p| p.id).collect())
}

/// What the books hold for an R&D Project in `[start, end]`, AED, as a start for the return's claim: the adviser decides
/// what qualifies (CD 215/2025 Art. 5(3)). Staff costs from the time logged at its cost rates and purchases of salaries
/// and benefits; consumables from materials, utilities, software and other costs (MD 24/2026 Art. 9(2)); subcontracting
/// from professional fees; `other` is the rest tagged to it, capitalised or not deductible, which is not suggested.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct RdBooks {
    pub staff_costs: Decimal,
    pub consumables: Decimal,
    pub subcontracting: Decimal,
    pub other: Decimal,
}

pub fn rd_books(
    entries: &[Entry],
    purchases: &[expenses::StoredExpense],
    project: Uuid,
    start: Date,
    end: Date,
) -> RdBooks {
    let within = |d: &str| v::parse_date(d).is_some_and(|d| start <= d && d <= end);
    let mut out = RdBooks::default();
    for e in entries.iter().filter(|e| e.project_id == project && e.running_since.is_none() && within(&e.data.date)) {
        out.staff_costs += e.data.cost();
    }
    let kept = purchases.iter().filter(|e| e.data.category != "supplier_advance" && !e.data.customs_release);
    for part in kept.filter(|e| within(&e.data.date)).flat_map(|e| e.data.parts()) {
        if part.project_id != Some(project) {
            continue;
        }
        let net = part.totals().net_aed;
        let bucket = match part.category.as_str() {
            _ if part.capitalize || !["normal", "pension"].contains(&part.deductibility()) => &mut out.other,
            "salaries" | "employee_benefits" => &mut out.staff_costs,
            "cost_of_sales" | "utilities" | "software" | "other" => &mut out.consumables,
            "professional_fees" => &mut out.subcontracting,
            _ => &mut out.other,
        };
        *bucket += net;
    }
    out
}

pub async fn load_project(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Project> {
    let r = sqlx::query("SELECT id, data, created_at, updated_at FROM projects WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    project_from_row(ctx, &r)
}

/// Time entries, optionally of one project; billed only counts while the invoice is not trashed.
pub async fn load_entries(st: &AppState, ctx: &CompanyCtx, project: Option<Uuid>) -> AppResult<Vec<Entry>> {
    let rows = sqlx::query(
        "SELECT t.id, t.project_id, t.user_id, t.running_since, t.updated_at, t.data, \
                CASE WHEN i.deleted_at IS NULL THEN t.invoice_id END AS invoice_id \
         FROM time_entries t LEFT JOIN invoices i ON i.id = t.invoice_id \
         WHERE t.company_id = $1 AND ($2::uuid IS NULL OR t.project_id = $2)",
    )
    .bind(ctx.id)
    .bind(project)
    .fetch_all(&st.db)
    .await?;
    let mut out = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Entry {
                id,
                project_id: r.get("project_id"),
                user_id: r.get("user_id"),
                invoice_id: r.get("invoice_id"),
                running_since: r.get("running_since"),
                updated_at: r.get("updated_at"),
                data: open_doc(&ctx.dek, "time_entries", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    // Newest first; ids are v7, so creation order breaks ties.
    out.sort_by(|a, b| b.data.date.cmp(&a.data.date).then(b.id.cmp(&a.id)));
    Ok(out)
}

async fn load_entry(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Entry> {
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM time_entries WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    let project = project.ok_or_else(AppError::not_found)?;
    load_entries(st, ctx, Some(project)).await?.into_iter().find(|e| e.id == id).ok_or_else(AppError::not_found)
}

struct ExpenseShare {
    lines: Vec<i32>,
    net: Decimal,
    invoice_id: Option<Uuid>,
}

#[derive(Default)]
struct Billings {
    lines: HashMap<(Uuid, Uuid, i32), Uuid>,
    legacy: HashMap<(Uuid, Option<Uuid>), Uuid>,
}

impl Billings {
    fn invoice_for(&self, expense: Uuid, project: Uuid, line: i32) -> Option<Uuid> {
        self.lines
            .get(&(expense, project, line))
            .or_else(|| self.legacy.get(&(expense, Some(project))))
            .or_else(|| self.legacy.get(&(expense, None)))
            .copied()
    }

    /// Combine one project's lines by billing invoice. The unbilled share can still be selected by expense id.
    fn shares(&self, e: &expenses::StoredExpense, project: Uuid) -> Vec<ExpenseShare> {
        let mut shares: Vec<ExpenseShare> = Vec::new();
        for (line, net) in e.data.project_lines(project) {
            let invoice_id = self.invoice_for(e.id, project, line);
            if let Some(share) = shares.iter_mut().find(|s| s.invoice_id == invoice_id) {
                share.lines.push(line);
                share.net += net;
            } else {
                shares.push(ExpenseShare { lines: vec![line], net, invoice_id });
            }
        }
        shares
    }

    fn open(&self, e: &expenses::StoredExpense, project: Uuid) -> Option<ExpenseShare> {
        if e.data.credit_note || e.data.customs_release {
            return None;
        }
        self.shares(e, project).into_iter().find(|s| s.invoice_id.is_none())
    }
}

struct CostLink {
    expense: Uuid,
    invoice: Uuid,
    project: Option<Uuid>,
    lines: Option<Vec<i32>>,
    released: bool,
    invalidated: bool,
}

enum CostLinks {
    Live,
    Invoice(Uuid),
    Purchase(Uuid),
}

/// The live set determines what can be billed. Editing a purchase and restoring a draft
/// must also account for the original allocations released when the draft went into the trash.
async fn cost_links(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, scope: CostLinks) -> AppResult<Vec<CostLink>> {
    let (invoice, purchase) = match scope {
        CostLinks::Live => (None, None),
        CostLinks::Invoice(id) => (Some(id), None),
        CostLinks::Purchase(id) => (None, Some(id)),
    };
    let rows = sqlx::query(
        "SELECT b.expense_id, b.project_id, b.line_numbers, b.invoice_id, i.deleted_at IS NOT NULL AS released, \
         b.invalidated_at IS NOT NULL AS invalidated, CASE WHEN b.project_id IS NULL THEN i.data END AS legacy \
         FROM project_expense_billings b JOIN invoices i ON i.id = b.invoice_id AND i.company_id = b.company_id \
         WHERE b.company_id = $1 AND (($2::uuid IS NULL AND $3::uuid IS NULL AND i.deleted_at IS NULL) \
         OR b.invoice_id = $2 OR b.expense_id = $3)",
    )
    .bind(ctx.id)
    .bind(invoice)
    .bind(purchase)
    .fetch_all(db)
    .await?;
    let mut links = Vec::with_capacity(rows.len());
    for row in rows {
        let invoice = row.get("invoice_id");
        let mut project: Option<Uuid> = row.get("project_id");
        if project.is_none() {
            // Previous drafts billed a single project. If an edit made the project ambiguous,
            // keep the entire expense reserved.
            let doc: invoices::InvoiceDoc = open_doc(&ctx.dek, "invoices", invoice, &row.get::<Vec<u8>, _>("legacy"))?;
            let mut ids = doc.input.lines.iter().filter_map(|l| l.project_id);
            project = ids.next().filter(|p| ids.all(|id| id == *p));
        }
        links.push(CostLink {
            expense: row.get("expense_id"),
            invoice,
            project,
            lines: row.get("line_numbers"),
            released: row.get("released"),
            invalidated: row.get("invalidated"),
        });
    }
    Ok(links)
}

async fn billed_expenses(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx, except: Option<Uuid>) -> AppResult<Billings> {
    let mut billed = Billings::default();
    for link in cost_links(db, ctx, CostLinks::Live).await? {
        if Some(link.invoice) == except {
            continue;
        }
        if let (Some(project), Some(lines)) = (link.project, link.lines) {
            for line in lines {
                billed.lines.insert((link.expense, project, line), link.invoice);
            }
        } else {
            billed.legacy.insert((link.expense, link.project), link.invoice);
        }
    }
    Ok(billed)
}

/// Called with the purchase locked. A retag, reorder or price change must not release
/// a line already billed to another customer. Unbilled lines and notes stay editable.
pub(crate) async fn keep_billed_costs(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    purchase: &expenses::StoredExpense,
    next: &expenses::ExpenseData,
) -> AppResult<()> {
    let old = purchase.data.project_allocations();
    if old.is_empty() {
        return Ok(());
    }
    let now = if next.credit_note || next.customs_release { Vec::new() } else { next.project_allocations() };
    if old == now {
        return Ok(());
    }
    let removed: Vec<_> = old.into_iter().filter(|line| !now.contains(line)).collect();
    let mut stale = Vec::new();
    for link in cost_links(&mut *tx, ctx, CostLinks::Purchase(purchase.id)).await? {
        if link.invalidated
            || !removed.iter().any(|&(p, n, _)| {
                link.project.is_none_or(|id| id == p) && link.lines.as_ref().is_none_or(|lines| lines.contains(&n))
            })
        {
            continue;
        }
        if !link.released {
            return Err(AppError::conflict(
                "project_cost_billed",
                "A billed purchase line must keep its project, position and amount",
            ));
        }
        stale.push(link.invoice);
    }
    if !stale.is_empty() {
        // Keep the link as evidence. Restoring this draft would consume the corrected cost at its old amount.
        sqlx::query(
            "UPDATE project_expense_billings SET invalidated_at=now() \
             WHERE company_id=$1 AND expense_id=$2 AND invoice_id=ANY($3)",
        )
        .bind(ctx.id)
        .bind(purchase.id)
        .bind(stale)
        .execute(tx)
        .await?;
    }
    Ok(())
}

/// Recheck the original work before a draft can become live or be issued. Take the same locks in
/// the same order as billing. A released entry can be edited, deleted or billed by another invoice.
pub(crate) async fn check_sources(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, invoice: Uuid) -> AppResult<()> {
    let conflict = || AppError::conflict("project_work_changed", "Work on this draft changed or was billed elsewhere");
    let time: Vec<(Uuid, OffsetDateTime)> = sqlx::query_as(
        "SELECT entry_id, entry_version FROM project_time_billings WHERE company_id=$1 AND invoice_id=$2 ORDER BY entry_id"
    ).bind(ctx.id).bind(invoice).fetch_all(&mut *tx).await?;
    if !time.is_empty() {
        let ids: Vec<_> = time.iter().map(|(entry, _)| *entry).collect();
        let held: Vec<(Uuid, OffsetDateTime)> = sqlx::query_as(
            "SELECT id, updated_at FROM time_entries WHERE company_id=$1 AND invoice_id=$2 AND id=ANY($3) ORDER BY id FOR UPDATE"
        ).bind(ctx.id).bind(invoice).bind(&ids).fetch_all(&mut *tx).await?;
        if time != held {
            return Err(conflict());
        }
    }

    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT expense_id FROM project_expense_billings WHERE company_id=$1 AND invoice_id=$2")
            .bind(ctx.id)
            .bind(invoice)
            .fetch_all(&mut *tx)
            .await?;
    if ids.is_empty() {
        return Ok(());
    }
    let purchases = expenses::lock_for_billing(tx, ctx, &ids).await?;
    // The edit that last held a purchase lock may have invalidated this draft while we waited.
    let links = cost_links(&mut *tx, ctx, CostLinks::Invoice(invoice)).await?;
    if links.len() != ids.len() || links.iter().any(|link| link.invalidated) {
        return Err(conflict());
    }
    let other = billed_expenses(&mut *tx, ctx, Some(invoice)).await?;
    for link in links {
        let id = link.expense;
        let expense = purchases.iter().find(|e| e.id == id).ok_or_else(conflict)?;
        if let (Some(project), Some(lines)) = (link.project, link.lines) {
            let open = other.open(expense, project).ok_or_else(conflict)?;
            if !lines.iter().all(|n| open.lines.contains(n)) {
                return Err(conflict());
            }
        } else if other.lines.keys().any(|(e, p, _)| *e == id && link.project.is_none_or(|pid| *p == pid))
            || other.legacy.keys().any(|(e, _)| *e == id)
        {
            return Err(conflict());
        }
    }
    Ok(())
}

/// The work invoice `from` bills, noted for its re-issued draft `to` as well (`einvoices::reissue`): the draft takes it
/// over once `from` is credited in full ([`release_credited`]) and cannot be issued or restored before (`check_sources`).
pub(crate) async fn copy_links(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, from: Uuid, to: Uuid) -> AppResult<()> {
    for sql in [
        "INSERT INTO project_time_billings (invoice_id, company_id, entry_id, entry_version) \
         SELECT $3, company_id, id, updated_at FROM time_entries WHERE company_id = $1 AND invoice_id = $2 \
         ON CONFLICT (invoice_id, entry_id) DO UPDATE SET entry_version = EXCLUDED.entry_version",
        "INSERT INTO project_expense_billings (expense_id, company_id, invoice_id, project_id, line_numbers) \
         SELECT expense_id, company_id, $3, project_id, line_numbers FROM project_expense_billings \
         WHERE company_id = $1 AND invoice_id = $2 ON CONFLICT DO NOTHING",
    ] {
        sqlx::query(sql).bind(ctx.id).bind(from).bind(to).execute(&mut *tx).await?;
    }
    Ok(())
}

/// Work is billed as long as an invoice or its re-issued copy holds it: what an invoice credited in full billed passes to
/// that copy (`InvoiceDoc::reissued_as`), else it is open again. `credited`: the invoices a note just issued in `tx`
/// corrects; `None`: every invoice that still holds work (credited before this rule, or brought in with a note).
/// Returns how many invoices gave their work up.
pub(crate) async fn release_credited(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    credited: Option<&[Uuid]>,
) -> AppResult<usize> {
    let holding: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM invoices i WHERE i.company_id = $1 AND i.status = 'issued' \
         AND ($2::uuid[] IS NULL OR i.id = ANY($2)) \
         AND (EXISTS (SELECT 1 FROM time_entries t WHERE t.company_id = $1 AND t.invoice_id = i.id) \
              OR EXISTS (SELECT 1 FROM project_expense_billings b WHERE b.company_id = $1 AND b.invoice_id = i.id)) \
         AND EXISTS (SELECT 1 FROM invoices n WHERE n.company_id = $1 AND n.kind = 'credit_note' AND n.status = 'issued') \
         ORDER BY i.id",
    )
    .bind(ctx.id)
    .bind(credited)
    .fetch_all(&mut *tx)
    .await?;
    if holding.is_empty() {
        return Ok(0);
    }
    let docs = invoices::load_kinds(&mut *tx, ctx, false).await?;
    let copy_of = |id: Uuid| docs.iter().find(|s| s.id == id).and_then(|s| s.doc.reissued_as);
    let mut released = 0;
    for id in holding {
        // A copy may have been credited and re-issued in its turn.
        let mut holder = Some(id);
        for _ in 0..docs.len() {
            let Some(x) = holder.filter(|x| invoices::credits::in_full(&docs, *x)) else { break };
            holder = copy_of(x);
        }
        if holder == Some(id) {
            continue;
        }
        // One deleted from the trash is no holder; one still in it is, as any draft there (`check_sources`).
        if let Some(copy) = holder {
            let kept: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM invoices WHERE id = $1 AND company_id = $2)")
                    .bind(copy)
                    .bind(ctx.id)
                    .fetch_one(&mut *tx)
                    .await?;
            holder = holder.filter(|_| kept);
        }
        let entries = sqlx::query(
            "UPDATE time_entries SET invoice_id = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
             WHERE company_id = $1 AND invoice_id = $2",
        )
        .bind(ctx.id)
        .bind(id)
        .bind(holder)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if let Some(copy) = holder {
            // The entries are the copy's by now, the costs still this invoice's.
            copy_links(&mut *tx, ctx, copy, copy).await?;
            copy_links(&mut *tx, ctx, id, copy).await?;
        }
        let costs = sqlx::query("DELETE FROM project_expense_billings WHERE company_id = $1 AND invoice_id = $2")
            .bind(ctx.id)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let details = json!({ "invoice_id": id, "reissued_as": holder, "entries": entries, "expenses": costs });
        ctx.audit_tx(&mut *tx, "project.work_released", details).await?;
        released += 1;
    }
    Ok(released)
}

/// Member names of the company (also of people who left but still own entries).
pub(crate) async fn member_names(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    let rows = sqlx::query(
        "SELECT u.id, u.name FROM users u WHERE u.id IN \
         (SELECT user_id FROM memberships WHERE company_id = $1 UNION SELECT user_id FROM time_entries WHERE company_id = $1)",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().map(|r| (r.get("id"), r.get("name"))).collect())
}

async fn current_members(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT u.id, u.name FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND m.role NOT IN ('employee', 'cashier') ORDER BY u.name",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.iter().map(|r| json!({ "id": r.get::<Uuid, _>("id"), "name": r.get::<String, _>("name") })).collect())
}

/// Validates links that need the database: the customer and the members. `old`: the project an edit changes.
async fn check_links(st: &AppState, ctx: &CompanyCtx, p: &ProjectData, old: Option<&ProjectData>) -> AppResult<()> {
    for c in v::new_refs(p.customer_id, old.and_then(|o| o.customer_id)) {
        customers::of_document(&st.db, ctx, c).await?;
    }
    let held = old.iter().flat_map(|o| o.members.iter().map(|m| m.user_id));
    let ids = v::new_refs(p.members.iter().map(|m| m.user_id), held);
    let known: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM memberships WHERE company_id = $1 AND user_id = ANY($2) \
         AND role NOT IN ('employee', 'cashier')",
    )
    .bind(ctx.id)
    .bind(&ids)
    .fetch_all(&st.db)
    .await?;
    match p.members.iter().position(|m| ids.contains(&m.user_id) && !known.contains(&m.user_id)) {
        Some(i) => Err(AppError::field(format!("members.{i}.user_id"), "invalid")),
        None => Ok(()),
    }
}

pub async fn insert_project(st: &AppState, ctx: &CompanyCtx, mut data: ProjectData) -> AppResult<Project> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    check_links(st, ctx, &data, None).await?;
    crate::custom_fields::check(st, ctx, "project", None, &mut data.custom_fields).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let now: OffsetDateTime =
        sqlx::query_scalar("INSERT INTO projects (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "projects", id, &data))
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "project.created", json!({ "project_id": id })).await;
    crate::rules::emit(st, ctx.id, "project", id, "created", &[], &[]).await;
    Ok(Project { id, data, created_at: rfc3339(now), updated_at: rfc3339(now) })
}

/// What a request may log: own time for every member, anyone's time from Accountant up.
fn check_owner(ctx: &CompanyCtx, user: Option<Uuid>) -> AppResult<()> {
    if user == Some(ctx.auth.user_id) {
        Ok(())
    } else {
        ctx.require(Role::Accountant)?;
        ctx.need(crate::access::Area::Projects, true)
    }
}

/// SQL: entry `t` is on no live invoice (a trashed invoice releases it; one credited in full keeps no link,
/// `release_credited`).
macro_rules! open_entry {
    () => {
        "(t.invoice_id IS NULL OR EXISTS (SELECT 1 FROM invoices i WHERE i.id = t.invoice_id AND i.deleted_at IS NOT NULL))"
    };
}

fn billed() -> AppError {
    AppError::conflict(
        "billed",
        "This time is on an invoice: delete that draft, or credit the issued invoice in full, first",
    )
}

fn check_open(e: &Entry) -> AppResult<()> {
    if e.invoice_id.is_some() {
        return Err(billed());
    }
    if e.running_since.is_some() {
        return Err(AppError::conflict("running", "Stop the timer first"));
    }
    Ok(())
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct EntryIn {
    pub project_id: Option<Uuid>,
    /// Another member's time (Accountant and up); default: the caller.
    pub user_id: Option<Uuid>,
    pub date: String,
    pub minutes: u32,
    pub task: Option<String>,
    pub description: Option<String>,
    /// Default: true on hourly projects.
    pub billable: Option<bool>,
    /// On edit, explicitly take the current project rates.
    pub reprice: bool,
    pub updated_at: Option<String>,
}

/// The entry for `req` on `project`, rates snapshotted from the project.
fn entry_data(project: &Project, user: Option<Uuid>, req: &EntryIn) -> EntryData {
    let (rate, cost_rate) = project.data.rates_for(user);
    let billable = project.data.hourly() && req.billable.unwrap_or(true);
    EntryData {
        date: req.date.clone(),
        minutes: req.minutes,
        task: req.task.clone(),
        description: req.description.clone(),
        billable,
        rate: if billable { rate } else { None },
        cost_rate,
    }
}

async fn open_project(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<Project> {
    let id = id.ok_or_else(|| AppError::field("project_id", "required"))?;
    let p = load_project(st, ctx, id).await.map_err(|_| AppError::field("project_id", "invalid"))?;
    if p.data.status != "active" {
        return Err(AppError::field("project_id", "project_closed"));
    }
    Ok(p)
}

pub async fn log_time(st: &AppState, ctx: &CompanyCtx, req: EntryIn) -> AppResult<Entry> {
    let user = Some(req.user_id.unwrap_or(ctx.auth.user_id));
    check_owner(ctx, user)?;
    if user != Some(ctx.auth.user_id) {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1 AND user_id = $2 \
             AND role NOT IN ('employee', 'cashier'))",
        )
        .bind(ctx.id)
        .bind(user)
        .fetch_one(&st.db)
        .await?;
        if !member {
            return Err(AppError::field("user_id", "invalid"));
        }
    }
    let project = open_project(st, ctx, req.project_id).await?;
    let data = entry_data(&project, user, &req);
    data.validate()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    hold_project(&mut tx, ctx, &project).await?;
    let updated_at = sqlx::query_scalar("INSERT INTO time_entries (id, company_id, project_id, user_id, data) VALUES ($1, $2, $3, $4, $5) RETURNING updated_at")
        .bind(id)
        .bind(ctx.id)
        .bind(project.id)
        .bind(user)
        .bind(seal_doc(&ctx.dek, "time_entries", id, &data))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "time.logged", json!({ "entry_id": id, "project_id": project.id })).await;
    Ok(Entry { id, project_id: project.id, user_id: user, invoice_id: None, running_since: None, updated_at, data })
}

fn time_changed() -> AppError {
    AppError::conflict("time_changed", "Reload the time entries before continuing")
}

/// Get the locks in id order, then inspect the links in a fresh statement. Restoring a trashed
/// invoice can change a link's availability even if the entry itself has not changed.
async fn hold_entries(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, entries: &[&Entry]) -> AppResult<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = entries.iter().map(|e| e.id).collect();
    let rows = sqlx::query(
        "SELECT id, project_id, updated_at FROM time_entries WHERE company_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(ctx.id)
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    let versions: HashMap<_, _> = rows
        .into_iter()
        .map(|r| (r.get::<Uuid, _>("id"), (r.get::<Uuid, _>("project_id"), r.get::<OffsetDateTime, _>("updated_at"))))
        .collect();
    if entries.iter().any(|e| versions.get(&e.id) != Some(&(e.project_id, e.updated_at))) {
        return Err(time_changed());
    }
    Ok(())
}

async fn update_entry(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: EntryIn) -> AppResult<Entry> {
    let old = load_entry(st, ctx, id).await?;
    check_owner(ctx, old.user_id)?;
    check_open(&old)?;
    if req.updated_at.as_ref().is_some_and(|v| *v != rfc3339(old.updated_at)) {
        return Err(time_changed());
    }
    let project = if req.project_id.is_none_or(|p| p == old.project_id) {
        load_project(st, ctx, old.project_id).await?
    } else {
        open_project(st, ctx, req.project_id).await?
    };
    let mut req = req;
    let same = project.id == old.project_id;
    if same {
        req.billable.get_or_insert(old.data.billable);
    }
    let mut data = entry_data(&project, old.user_id, &req);
    if same && !req.reprice {
        data.cost_rate = old.data.cost_rate;
        if old.data.billable && data.billable {
            data.rate = old.data.rate;
        }
    }
    data.validate()?;
    let mut tx = ctx.begin(&st.db).await?;
    hold_project(&mut tx, ctx, &project).await?;
    hold_entries(&mut tx, ctx, &[&old]).await?;
    let updated_at = sqlx::query_scalar(concat!(
        "UPDATE time_entries t SET project_id = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE t.id = $1 AND t.company_id = $2 AND t.running_since IS NULL AND ",
        open_entry!(), " RETURNING updated_at"
    ))
    .bind(id)
    .bind(ctx.id)
    .bind(project.id)
    .bind(seal_doc(&ctx.dek, "time_entries", id, &data))
    .fetch_optional(&mut *tx)
    .await?.ok_or_else(billed)?;
    tx.commit().await?;
    ctx.audit(&st.db, "time.updated", json!({ "entry_id": id })).await;
    Ok(Entry { project_id: project.id, data, updated_at, ..old })
}

async fn delete_entry(st: &AppState, ctx: &CompanyCtx, id: Uuid, seen: &Option<String>) -> AppResult<()> {
    let old = load_entry(st, ctx, id).await?;
    check_owner(ctx, old.user_id)?;
    if v::version(seen)?.is_some_and(|seen| seen != old.updated_at) {
        return Err(time_changed());
    }
    if old.invoice_id.is_some() {
        check_open(&old)?;
    }
    let mut tx = ctx.begin(&st.db).await?;
    hold_entries(&mut tx, ctx, &[&old]).await?;
    // Billed meanwhile by a concurrent invoice: the entry stays with that invoice.
    let done =
        sqlx::query(concat!("DELETE FROM time_entries t WHERE t.id = $1 AND t.company_id = $2 AND ", open_entry!()))
            .bind(id)
            .bind(ctx.id)
            .execute(&mut *tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(billed());
    }
    tx.commit().await?;
    ctx.audit(&st.db, "time.deleted", json!({ "entry_id": id })).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Timer
// ---------------------------------------------------------------------------

async fn running(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Entry>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM time_entries WHERE company_id = $1 AND user_id = $2 AND running_since IS NOT NULL",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_optional(&st.db)
    .await?;
    match id {
        Some(id) => Ok(Some(load_entry(st, ctx, id).await?)),
        None => Ok(None),
    }
}

/// Whole minutes from `since` to `now`, at least one and at most a day (a forgotten timer is capped).
fn elapsed_minutes(since: OffsetDateTime, now: OffsetDateTime) -> u32 {
    let secs = (now - since).whole_seconds().max(0);
    u32::try_from((secs + 59) / 60).unwrap_or(DAY_MINUTES).clamp(1, DAY_MINUTES)
}

pub async fn stop_timer(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Entry>> {
    let Some(mut e) = running(st, ctx).await? else { return Ok(None) };
    let since = e.running_since.expect("running entries have a start");
    e.data.minutes = elapsed_minutes(since, OffsetDateTime::now_utc());
    let mut tx = ctx.begin(&st.db).await?;
    e.updated_at = sqlx::query_scalar(
        "UPDATE time_entries SET running_since = NULL, data = $3, updated_at = now() \
         WHERE id = $1 AND company_id = $2 AND running_since IS NOT NULL RETURNING updated_at",
    )
    .bind(e.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "time_entries", e.id, &e.data))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(time_changed)?;
    tx.commit().await?;
    ctx.audit(&st.db, "time.timer_stopped", json!({ "entry_id": e.id })).await;
    e.running_since = None;
    Ok(Some(e))
}

/// Starts the caller's timer (stopping a running one first). Returns the new and the stopped entry.
pub async fn start_timer(st: &AppState, ctx: &CompanyCtx, req: EntryIn) -> AppResult<(Entry, Option<Entry>)> {
    let project = open_project(st, ctx, req.project_id).await?;
    let stopped = stop_timer(st, ctx).await?;
    let user = Some(ctx.auth.user_id);
    let data = EntryData { date: invoices::today().to_string(), minutes: 0, ..entry_data(&project, user, &req) };
    let mut check = data.clone();
    check.minutes = 1; // the duration is only known when the timer stops
    check.validate()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    hold_project(&mut tx, ctx, &project).await?;
    let since: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO time_entries (id, company_id, project_id, user_id, running_since, data) \
         VALUES ($1, $2, $3, $4, now(), $5) RETURNING running_since",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(project.id)
    .bind(user)
    .bind(seal_doc(&ctx.dek, "time_entries", id, &data))
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            AppError::conflict("running", "A timer is already running")
        }
        e => e.into(),
    })?;
    tx.commit().await?;
    ctx.audit(&st.db, "time.timer_started", json!({ "entry_id": id, "project_id": project.id })).await;
    let entry = Entry {
        id,
        project_id: project.id,
        user_id: user,
        invoice_id: None,
        running_since: Some(since),
        updated_at: since,
        data,
    };
    Ok((entry, stopped))
}

// ---------------------------------------------------------------------------
// Profitability
// ---------------------------------------------------------------------------

/// Project share of an invoice net, signed for credit notes.
#[derive(Clone, Copy, Debug)]
pub struct Billed {
    pub aed: Decimal,
    /// What of it bills the fixed fee, in the project currency.
    pub fee: Option<Decimal>,
    pub issued: bool,
}

/// An expense tagged to the project.
#[derive(Clone, Copy, Debug)]
pub struct Cost {
    pub aed: Decimal,
    pub billed: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Figures {
    pub hours: Decimal,
    pub billable_hours: Decimal,
    pub unbilled_hours: Decimal,
    /// Unbilled billable time at its rates, in the project currency.
    pub unbilled_time: Decimal,
    /// Project expenses not re-billed yet, AED.
    pub unbilled_expenses: Decimal,
    /// Issued invoices minus credit notes, AED net of VAT.
    pub revenue: Decimal,
    /// On draft invoices, AED.
    pub draft: Decimal,
    pub expenses: Decimal,
    pub time_cost: Decimal,
    /// Cost of the goods from stock its documents took out (`stock_costs`), AED; `None`: there is one this member may not
    /// see, and then no figure that would tell it.
    pub stock_cost: Option<Decimal>,
    pub margin: Option<Decimal>,
    pub margin_percent: Option<Decimal>,
    /// Time at its billing rate (else its cost rate) plus expenses and goods from stock, AED; `None` on a project in
    /// another currency when no rate could be had for its billable time.
    pub used_amount: Option<Decimal>,
    pub hours_used_percent: Option<Decimal>,
    pub amount_used_percent: Option<Decimal>,
    /// Fixed fee not invoiced yet (drafts count as invoiced, time and costs passed on do not), in the project currency.
    pub fee_remaining: Option<Decimal>,
}

fn percent(part: Decimal, whole: Option<Decimal>) -> Option<Decimal> {
    whole.filter(|w| !w.is_zero()).map(|w| (part * Decimal::ONE_HUNDRED / w).round_dp(1))
}

/// The minutes of `entries` that have a rate by task, member (where members have their own rates) and rate, in the order
/// first met: an invoice bills each group on one line, rounded once.
fn as_billed<'a>(
    p: &ProjectData,
    entries: impl Iterator<Item = &'a Entry>,
) -> Vec<((Option<String>, Option<Uuid>, Decimal), u32)> {
    let mut groups: Vec<((Option<String>, Option<Uuid>, Decimal), u32)> = Vec::new();
    for e in entries {
        let Some(rate) = e.data.rate else { continue };
        let key = (e.data.task.clone(), e.user_id.filter(|_| p.billing == "member_rate"), rate);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, minutes)) => *minutes += e.data.minutes,
            None => groups.push((key, e.data.minutes)),
        }
    }
    groups
}

/// `fx`: AED per unit of the project currency (1 for AED), from the company's exchange-rate provider. `stock_cost`: see
/// `Figures`.
pub fn figures(
    p: &ProjectData,
    entries: &[&Entry],
    costs: &[Cost],
    billed: &[Billed],
    stock_cost: Option<Decimal>,
    fx: Option<Decimal>,
) -> Figures {
    let minutes = |f: &dyn Fn(&Entry) -> bool| hours(entries.iter().filter(|e| f(e)).map(|e| e.data.minutes).sum());
    let revenue: Decimal = billed.iter().filter(|b| b.issued).map(|b| b.aed).sum();
    let expenses: Decimal = costs.iter().map(|c| c.aed).sum();
    let time_cost: Decimal = entries.iter().map(|e| e.data.cost()).sum();
    let margin = stock_cost.map(|stock| revenue - expenses - time_cost - stock);
    // Billable time is valued in the project currency; its cost and the expenses are AED.
    let worth = |groups: &[((Option<String>, Option<Uuid>, Decimal), u32)]| -> Decimal {
        groups.iter().map(|((_, _, rate), minutes)| amount(*minutes, *rate)).sum()
    };
    let billable = as_billed(p, entries.iter().copied());
    let unrated: Decimal = entries.iter().filter(|e| e.data.rate.is_none()).map(|e| e.data.cost()).sum();
    let time_used =
        if billable.is_empty() { Some(unrated) } else { fx.map(|r| round2(worth(&billable) * r) + unrated) };
    let used_amount = time_used.zip(stock_cost).map(|(time, stock)| time + expenses + stock);
    let all_hours = minutes(&|_| true);
    Figures {
        hours: all_hours,
        billable_hours: minutes(&|e| e.data.billable),
        unbilled_hours: minutes(&Entry::unbilled),
        unbilled_time: worth(&as_billed(p, entries.iter().copied().filter(|e| e.unbilled()))),
        unbilled_expenses: costs.iter().filter(|c| !c.billed).map(|c| c.aed).sum(),
        revenue,
        draft: billed.iter().filter(|b| !b.issued).map(|b| b.aed).sum(),
        expenses,
        time_cost,
        stock_cost,
        margin,
        margin_percent: margin.and_then(|m| percent(m, Some(revenue).filter(|r| *r > Decimal::ZERO))),
        used_amount,
        hours_used_percent: percent(all_hours, p.budget_hours),
        amount_used_percent: used_amount.and_then(|u| percent(u, p.budget_amount)),
        fee_remaining: p.fixed_fee.and_then(|f| {
            let used: Decimal = billed.iter().map(|b| b.fee).sum::<Option<_>>()?;
            Some((f - used).max(Decimal::ZERO))
        }),
    }
}

/// How the description of a passed-on cost's line ends.
const COST: &str = " (expense)";

/// IFRS 15.47, 81 and VAT Decree-Law Arts. 39, 69. Include untagged work in the weights.
fn billed_share(s: &invoices::Stored, p: &Project, fx: Option<Decimal>) -> Option<Billed> {
    let input = &s.doc.input;
    if input.kind == "self_billed"
        || input.agent()
        || s.doc.deemed
        || !input.lines.iter().any(|l| l.project_id == Some(p.id))
    {
        return None;
    }
    let t = s.doc.totals();
    let mut groups: Vec<(Option<Uuid>, Decimal)> = Vec::new();
    // This project's lines: its fee's (`false`), and time and costs passed on. Documents made before lines said which
    // they are name a cost by the wording it is given (`invoice_project`).
    let mut parts: Vec<(bool, Decimal)> = Vec::new();
    let mut net = t.tax_exclusive - t.margin_vat - t.on_behalf;
    for (line, lt) in input.lines.iter().zip(&t.lines) {
        if line.asset_id.is_some() || line.retention || line.retention_of.is_some() {
            net -= lt.net;
            continue;
        }
        if line.deposit_id.is_some() {
            net -= lt.net; // the advance was billed for this work: it is part of what the lines bill
            continue;
        }
        if line.project_id == Some(p.id) {
            let work = line.project_work || line.description.ends_with(COST);
            match parts.iter_mut().find(|(w, _)| *w == work) {
                Some((_, weight)) => *weight += lt.net,
                None => parts.push((work, lt.net)),
            }
        }
        if let Some((_, weight)) = groups.iter_mut().find(|(id, _)| *id == line.project_id) {
            *weight += lt.net;
        } else {
            groups.push((line.project_id, lt.net));
        }
    }
    let share = |total| {
        crate::ledger::apportion_by(total, &groups, || None)
            .into_iter()
            .find(|(id, _)| *id == Some(p.id))
            .map(|(_, amount)| amount)
    };
    let fee = |total| {
        let parts = crate::ledger::apportion_by(total, &parts, || false);
        parts.into_iter().find(|(work, _)| !work).map_or(Decimal::ZERO, |(_, amount)| amount)
    };
    let sign = if input.credit() { -Decimal::ONE } else { Decimal::ONE };
    let aed = sign * share(s.doc.revenue_aed())?;
    let billed = if input.deposit {
        Some(Decimal::ZERO) // counted by the invoice that deducts it, as its revenue is
    } else if p.data.currency == "AED" {
        Some(fee(aed))
    } else if input.currency == p.data.currency {
        share(net).map(|amount| sign * fee(amount))
    } else {
        fx.and_then(|rate| fee(aed).checked_div(rate)).map(round2)
    };
    Some(Billed { aed, fee: billed, issued: s.issued() })
}

/// Units per document and item, by the project of the lines that moved them.
type Taken = HashMap<(Uuid, Uuid), Vec<(Option<Uuid>, Decimal)>>;

/// What the goods each project's documents took out of stock cost, less those that came back (IAS 2.34), as the valuation
/// posted it. `bought`: units per project and item received on purchases tagged to it, whose cost it already bears.
fn stock_costs(
    taken: &Taken,
    bought: &HashMap<(Uuid, Uuid), Decimal>,
    vals: &HashMap<Uuid, items::Valuation>,
) -> HashMap<Uuid, Decimal> {
    let mut used: HashMap<(Uuid, Uuid), (Decimal, Decimal)> = HashMap::new();
    for (item, val) in vals {
        // One document can move an item on several lines.
        let mut documents: HashMap<Uuid, (Decimal, Decimal)> = HashMap::new();
        for a in val.history.iter().filter(|a| {
            matches!(a.kind, items::EventKind::Sale | items::EventKind::Return | items::EventKind::Delivery)
        }) {
            let d = documents.entry(a.source_id).or_default();
            *d = (d.0 - a.quantity, d.1 - a.value);
        }
        for (document, (units, cost)) in documents {
            let Some(groups) = taken.get(&(document, *item)) else { continue };
            let sign = if units < Decimal::ZERO { -Decimal::ONE } else { Decimal::ONE };
            for ((project, cost), group) in crate::ledger::apportion_by(cost, groups, || None).iter().zip(groups) {
                if let Some(project) = project {
                    let u = used.entry((*project, *item)).or_default();
                    *u = (u.0 + sign * group.1, u.1 + cost);
                }
            }
        }
    }
    let mut out = HashMap::new();
    for (key, (units, cost)) in used {
        let own = bought.get(&key).copied().unwrap_or_default();
        let cost = if own.is_zero() {
            cost
        } else if units > own {
            round2(cost * (units - own) / units)
        } else {
            Decimal::ZERO
        };
        *out.entry(key.0).or_insert(Decimal::ZERO) += cost;
    }
    out
}

/// `stock_costs` of every project with goods from stock on its invoices, credit notes and delivery notes.
async fn project_stock(
    st: &AppState,
    ctx: &CompanyCtx,
    invoices: &[invoices::Stored],
    purchases: &[expenses::StoredExpense],
) -> AppResult<HashMap<Uuid, Decimal>> {
    let mut taken = Taken::new();
    // Goods billed again on a copy left with the invoice that sent them; what they cost is for the projects that the last
    // such copy names.
    let sent = invoices::dispatches(invoices);
    let last: HashMap<Uuid, Uuid> = invoices
        .iter()
        .filter_map(|s| Some((*sent.get(&s.id)?, s)))
        .filter(|(first, s)| s.doc.reissued_as.and_then(|next| sent.get(&next)) != Some(first))
        .map(|(first, s)| (first, s.id))
        .collect();
    for s in invoices.iter().filter(|s| s.issued()) {
        let first = sent.get(&s.id).unwrap_or(&s.id);
        if last.get(first).is_some_and(|x| *x != s.id) {
            continue;
        }
        for l in &s.doc.input.lines {
            let Some(item) = l.item_id else { continue };
            if l.order_line.is_some() && s.kind != "credit_note" {
                continue; // its delivery note took the goods out
            }
            for (quantity, components) in l.kit_units() {
                for c in components {
                    taken.entry((*first, c.item_id)).or_default().push((l.project_id, quantity * c.quantity));
                }
            }
            taken.entry((*first, item)).or_default().push((l.project_id, l.quantity));
        }
    }
    for (note, item, project, units) in crate::orders::delivered_projects(st, ctx, invoices).await? {
        taken.entry((note, item)).or_default().push((project, units));
    }
    if taken.values().flatten().all(|(project, _)| project.is_none()) {
        return Ok(HashMap::new());
    }
    let purchases: HashMap<Uuid, &expenses::StoredExpense> = purchases.iter().map(|e| (e.id, e)).collect();
    let mut bought = HashMap::new();
    for m in items::load_movements(st, ctx).await? {
        for b in m.data.shares() {
            let project = purchases.get(&b.expense_id).and_then(|e| e.data.parts().get(b.part)?.project_id);
            if let Some(project) = project {
                *bought.entry((project, m.item_id)).or_insert(Decimal::ZERO) += b.quantity;
            }
        }
    }
    let vals = items::valuations(st, ctx, &items::load_items(st, ctx).await?).await?;
    Ok(stock_costs(&taken, &bought, &vals))
}

/// Everything profitability needs, loaded once for all projects.
struct Book {
    entries: Vec<Entry>,
    expenses: Vec<expenses::StoredExpense>,
    billed_expenses: Billings,
    invoices: Vec<invoices::Stored>,
    stock: HashMap<Uuid, Decimal>,
    /// Whether this member may see what stock costs: a view of the inventory shows it.
    sees_stock: bool,
}

impl Book {
    async fn load(st: &AppState, ctx: &CompanyCtx, project: Option<Uuid>) -> AppResult<Self> {
        // A release from customs suspension books only import VAT: its goods were counted when they arrived.
        let expenses: Vec<_> =
            expenses::load_range(st, ctx, None, None).await?.into_iter().filter(|e| !e.data.customs_release).collect();
        let invoices = invoices::load_all(st, ctx).await?;
        Ok(Self {
            entries: load_entries(st, ctx, project).await?,
            billed_expenses: billed_expenses(&st.db, ctx, None).await?,
            stock: project_stock(st, ctx, &invoices, &expenses).await?,
            sees_stock: ctx.reaches(crate::access::Area::Inventory, false),
            expenses,
            invoices,
        })
    }

    fn figures(&self, p: &Project, rates: &Rates) -> Figures {
        let entries: Vec<&Entry> = self.entries.iter().filter(|e| e.project_id == p.id).collect();
        let costs: Vec<Cost> = self
            .expenses
            .iter()
            .flat_map(|e| self.billed_expenses.shares(e, p.id))
            .map(|share| Cost { aed: share.net, billed: share.invoice_id.is_some() })
            .collect();
        let fx =
            if p.data.currency == "AED" { Some(Decimal::ONE) } else { rates.get(&p.data.currency).map(|q| q.rate) };
        let billed: Vec<Billed> = self.invoices.iter().filter_map(|s| billed_share(s, p, fx)).collect();
        let stock = self.stock.get(&p.id).copied().unwrap_or_default();
        figures(&p.data, &entries, &costs, &billed, Some(stock).filter(|s| self.sees_stock || s.is_zero()), fx)
    }
}

/// Today's rate of each project currency but AED, at the company's exchange-rate provider (docs/FX-RATES.md).
/// A currency it has no rate for is left out: its projects show no amount used.
type Rates = HashMap<String, crate::fx::Quote>;

async fn project_rates(st: &AppState, ctx: &CompanyCtx, projects: &[&Project]) -> Rates {
    let mut out = Rates::new();
    for p in projects.iter().filter(|p| p.data.currency != "AED") {
        let cur = &p.data.currency;
        if out.contains_key(cur) {
            continue;
        }
        match crate::fx::lookup(st, ctx, false, cur, invoices::today()).await {
            Ok(q) => {
                out.insert(cur.clone(), q);
            }
            Err(e) => tracing::debug!("no {cur} rate for project figures: {e:?}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Invoicing
// ---------------------------------------------------------------------------

/// Invoice lines for unbilled time: one line per task and rate (and member, on member-rate
/// projects), in the order the work was first done. Use hours when exact.
pub fn time_lines(p: &Project, entries: &[&Entry], names: &HashMap<Uuid, String>) -> AppResult<Vec<Line>> {
    if entries.iter().any(|e| e.data.rate.is_none()) {
        return Err(AppError::field("entry_ids", "missing_rate"));
    }
    let mut sorted: Vec<&Entry> = entries.to_vec();
    sorted.sort_by(|a, b| a.data.date.cmp(&b.data.date).then(a.id.cmp(&b.id)));
    Ok(as_billed(&p.data, sorted.into_iter())
        .into_iter()
        .map(|((task, member, rate), minutes)| {
            let mut description = p.data.name.clone();
            if let Some(t) = task {
                description = format!("{description} — {t}");
            }
            if let Some(name) = member.and_then(|m| names.get(&m)) {
                description = format!("{description} ({name})");
            }
            // The line's minutes at its rate, as its text says. When even a four-decimal per-minute price changes the
            // net, bill the group as one service.
            let net = amount(minutes, rate);
            let mins = Decimal::from(minutes);
            let per_minute = (rate / Decimal::from(60)).round_dp(4);
            let (quantity, unit_code, unit_price) = if minutes % 3 == 0 && round2(hours(minutes) * rate) == net {
                (hours(minutes), "HUR", rate)
            } else if round2(mins * per_minute) == net {
                (mins, "MIN", per_minute)
            } else {
                description = format!("{description} — {minutes} min @ {rate}/h");
                (Decimal::ONE, "C62", net)
            };
            Line {
                description,
                item_type: "S".into(),
                quantity,
                unit_code: unit_code.into(),
                unit_price,
                tax_category: p.data.tax_category.clone(),
                exemption_code: p.data.exemption_code.clone(),
                project_id: Some(p.id),
                project_work: true,
                ..Default::default()
            }
        })
        .collect())
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct InvoiceIn {
    pub entry_ids: Vec<Uuid>,
    pub entry_versions: HashMap<Uuid, String>,
    pub expense_ids: Vec<Uuid>,
    /// A fixed-fee instalment in the project currency.
    pub fixed_amount: Option<Decimal>,
    pub issue_date: Option<String>,
    /// Required when the project currency is not AED.
    pub exchange_rate: Option<Decimal>,
}

/// Creates a draft invoice from unbilled time, expenses and/or a fixed-fee amount and marks them billed.
pub async fn invoice_project(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: InvoiceIn) -> AppResult<invoices::Stored> {
    ctx.require(Role::Accountant)?;
    let p = load_project(st, ctx, id).await?;
    let customer = p.data.customer_id.ok_or_else(|| AppError::field("customer_id", "required"))?;
    let fx = if p.data.currency == "AED" { Decimal::ONE } else { req.exchange_rate.unwrap_or_default() };
    let entries = load_entries(st, ctx, Some(id)).await?;
    let mut chosen: Vec<&Entry> = Vec::new();
    for eid in &req.entry_ids {
        match entries.iter().find(|e| e.id == *eid) {
            Some(e) if e.unbilled() && p.data.hourly() && !chosen.iter().any(|c| c.id == e.id) => chosen.push(e),
            _ => return Err(AppError::field("entry_ids", "invalid")),
        }
    }
    if !req.entry_versions.is_empty()
        && chosen.iter().any(|e| req.entry_versions.get(&e.id) != Some(&rfc3339(e.updated_at)))
    {
        return Err(time_changed());
    }
    let mut lines = time_lines(&p, &chosen, &member_names(st, ctx).await?)?;
    let mut tx = ctx.begin(&st.db).await?;
    hold_project(&mut tx, ctx, &p).await?;
    hold_entries(&mut tx, ctx, &chosen).await?;
    let all_expenses = expenses::lock_for_billing(&mut tx, ctx, &req.expense_ids).await?;
    let billed = billed_expenses(&mut *tx, ctx, None).await?;
    let mut costs = Vec::new();
    for (i, eid) in req.expense_ids.iter().enumerate() {
        let invalid = || AppError::field("expense_ids", "invalid");
        if req.expense_ids[..i].contains(eid) {
            return Err(invalid());
        }
        let e = all_expenses.iter().find(|e| e.id == *eid).ok_or_else(invalid)?;
        let share = billed.open(e, id).ok_or_else(invalid)?;
        let what = [e.data.supplier_name.as_str(), e.data.description.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" — ");
        lines.push(Line {
            description: format!("{}{COST}", what.chars().take(500 - COST.len()).collect::<String>()),
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            // A zero or absurdly small rate gives no price here; the invoice's own checks refuse the rate.
            unit_price: share.net.checked_div(fx).map(round2).unwrap_or_default(),
            tax_category: p.data.tax_category.clone(),
            exemption_code: p.data.exemption_code.clone(),
            project_id: Some(id),
            project_work: true,
            ..Default::default()
        });
        costs.push((e.id, share.lines));
    }
    if let Some(a) = req.fixed_amount {
        if p.data.billing != "fixed_fee" || a <= Decimal::ZERO {
            return Err(AppError::field("fixed_amount", "invalid"));
        }
        lines.push(Line {
            description: format!("{} — fixed fee", p.data.name),
            item_type: "S".into(),
            quantity: Decimal::ONE,
            unit_code: "C62".into(),
            unit_price: round2(a),
            tax_category: p.data.tax_category.clone(),
            exemption_code: p.data.exemption_code.clone(),
            project_id: Some(id),
            ..Default::default()
        });
    }
    if lines.is_empty() {
        return Err(AppError::field("entry_ids", "required"));
    }
    let input = InvoiceInput {
        customer_id: Some(customer),
        issue_date: req.issue_date.unwrap_or_else(|| invoices::today().to_string()),
        currency: p.data.currency.clone(),
        exchange_rate: req.exchange_rate.filter(|_| p.data.currency != "AED"),
        lines,
        ..Default::default()
    };
    // The draft and the billing marks commit together: work billed elsewhere meanwhile leaves no draft behind.
    let entry_ids: Vec<Uuid> = chosen.iter().map(|e| e.id).collect();
    let invoice_id = invoices::insert_draft_in(ctx, &mut tx, input).await?;
    // Concurrent requests may bill the same work: every row must still be unbilled when marked.
    let marked = sqlx::query(concat!(
        "UPDATE time_entries t SET invoice_id = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE t.company_id = $1 AND t.id = ANY($2) AND t.project_id = $4 AND t.running_since IS NULL AND ",
        open_entry!()
    ))
    .bind(ctx.id)
    .bind(&entry_ids)
    .bind(invoice_id)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    for (expense, numbers) in &costs {
        sqlx::query(
            "INSERT INTO project_expense_billings (expense_id, company_id, invoice_id, project_id, line_numbers) \
                     VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(expense)
        .bind(ctx.id)
        .bind(invoice_id)
        .bind(id)
        .bind(numbers)
        .execute(&mut *tx)
        .await?;
    }
    if marked != entry_ids.len() as u64 {
        return Err(AppError::conflict("already_billed", "Some of this work was just billed elsewhere"));
    }
    if !entry_ids.is_empty() {
        sqlx::query("INSERT INTO project_time_billings (invoice_id, company_id, entry_id, entry_version) \
                     SELECT invoice_id, company_id, id, updated_at FROM time_entries WHERE company_id=$1 AND id=ANY($2)")
            .bind(ctx.id).bind(&entry_ids).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    ctx.audit(&st.db, "invoice.draft_created", json!({ "invoice_id": invoice_id, "kind": "invoice" })).await;
    let inv = invoices::load(st, ctx, invoice_id).await?;
    ctx.audit(
        &st.db,
        "project.invoiced",
        json!({ "project_id": id, "invoice_id": inv.id, "entries": entry_ids.len(), "expenses": costs.len() }),
    )
    .await;
    Ok(inv)
}

// ---------------------------------------------------------------------------
// Timesheet
// ---------------------------------------------------------------------------

fn week_start(d: Date) -> Date {
    d - Duration::days(i64::from(d.weekday().number_days_from_monday()))
}

/// The caller's week: one row per project with time that week, minutes per day.
async fn timesheet_data(st: &AppState, ctx: &CompanyCtx, any_day: Date) -> AppResult<Value> {
    let start = week_start(any_day);
    let days: Vec<Date> = (0..7).map(|i| start + Duration::days(i)).collect();
    let projects = load_projects(st, ctx).await?;
    let mine: Vec<Entry> = load_entries(st, ctx, None)
        .await?
        .into_iter()
        .filter(|e| e.user_id == Some(ctx.auth.user_id))
        .filter(|e| v::parse_date(&e.data.date).is_some_and(|d| d >= start && d < start + Duration::days(7)))
        .collect();
    let mut rows = Vec::new();
    for p in &projects {
        let here: Vec<&Entry> = mine.iter().filter(|e| e.project_id == p.id).collect();
        if here.is_empty() {
            continue;
        }
        let cells: Vec<Value> = days
            .iter()
            .map(|d| {
                let day: Vec<&&Entry> = here.iter().filter(|e| e.data.date == d.to_string()).collect();
                let locked = day.len() > 1 || day.iter().any(|e| check_open(e).is_err());
                json!({ "date": d.to_string(), "minutes": day.iter().map(|e| e.data.minutes).sum::<u32>(),
                        "entries": day.len(), "updated_at": day.first().map(|e| rfc3339(e.updated_at)),
                        "locked": locked || p.data.status != "active" })
            })
            .collect();
        rows.push(json!({ "project_id": p.id, "name": p.data.name, "status": p.data.status, "cells": cells,
                          "minutes": here.iter().map(|e| e.data.minutes).sum::<u32>() }));
    }
    let totals: Vec<u32> = days
        .iter()
        .map(|d| mine.iter().filter(|e| e.data.date == d.to_string()).map(|e| e.data.minutes).sum())
        .collect();
    Ok(json!({
        "start": start.to_string(),
        "days": days.iter().map(Date::to_string).collect::<Vec<_>>(),
        "rows": rows,
        "totals": totals,
        "minutes": totals.iter().sum::<u32>(),
        "projects": projects.iter().filter(|p| p.data.status == "active").map(|p| json!({ "id": p.id, "name": p.data.name })).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CellIn {
    project_id: Option<Uuid>,
    date: String,
    minutes: u32,
    /// The cell as the sheet showed it: how many entries (0: an empty one) and the version of its single entry.
    entries: Option<usize>,
    updated_at: Option<String>,
}

/// Sets the caller's time on one project and day: creates, changes or removes the single entry there.
async fn set_cell(st: &AppState, ctx: &CompanyCtx, req: CellIn) -> AppResult<Date> {
    let date = v::parse_date(&req.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    let pid = req.project_id.ok_or_else(|| AppError::field("project_id", "required"))?;
    // Two saves of one day at once (two tabs) would both find it empty and add an entry each.
    let key = format!("timesheet:{}:{}:{pid}:{date}", ctx.id, ctx.auth.user_id);
    let Some(lease) = crate::try_lock(&st.db, &key).await? else {
        return Err(AppError::conflict("timesheet_busy", "This day is being saved elsewhere; reload and try again"));
    };
    let done = set_locked(st, ctx, pid, req).await;
    lease.release().await;
    done.map(|()| date)
}

async fn set_locked(st: &AppState, ctx: &CompanyCtx, pid: Uuid, req: CellIn) -> AppResult<()> {
    let here: Vec<Entry> = load_entries(st, ctx, Some(pid))
        .await?
        .into_iter()
        .filter(|e| e.user_id == Some(ctx.auth.user_id) && e.data.date == req.date)
        .collect();
    let seen = v::version(&req.updated_at)?;
    if req.entries.is_some_and(|n| n != here.len())
        || seen.is_some_and(|seen| !here.iter().any(|e| e.updated_at == seen))
    {
        return Err(time_changed());
    }
    match here.as_slice() {
        [] if req.minutes == 0 => {}
        [] => {
            log_time(
                st,
                ctx,
                EntryIn { project_id: Some(pid), date: req.date, minutes: req.minutes, ..Default::default() },
            )
            .await?;
        }
        [e] if req.minutes == 0 => delete_entry(st, ctx, e.id, &Some(rfc3339(e.updated_at))).await?,
        [e] => {
            let req = EntryIn {
                project_id: Some(pid),
                date: req.date,
                minutes: req.minutes,
                task: e.data.task.clone(),
                description: e.data.description.clone(),
                billable: Some(e.data.billable),
                user_id: None,
                reprice: false,
                updated_at: Some(rfc3339(e.updated_at)),
            };
            update_entry(st, ctx, e.id, req).await?;
        }
        _ => {
            return Err(AppError::conflict(
                "several_entries",
                "This day has several entries; edit them in the project",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "projects.data",
        aad: "projects",
        select: "SELECT id, data FROM projects WHERE company_id = $1",
        update: "UPDATE projects SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "time_entries.data",
        aad: "time_entries",
        select: "SELECT id, data FROM time_entries WHERE company_id = $1",
        update: "UPDATE time_entries SET data = $2 WHERE id = $1",
    },
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/projects", get(list).post(create))
        .route("/api/companies/{cid}/projects/{id}", get(read).put(update))
        .route("/api/companies/{cid}/projects/{id}/invoice", post(invoice_route))
        .route("/api/companies/{cid}/time-entries", get(list_entries).post(create_entry))
        .route("/api/companies/{cid}/time-entries/{id}", get(get_entry).put(put_entry).delete(remove_entry))
        .route("/api/companies/{cid}/timer", get(get_timer).post(post_timer))
        .route("/api/companies/{cid}/timer/stop", post(post_stop))
        .route("/api/companies/{cid}/timesheet", get(get_timesheet).put(put_timesheet))
}

fn summary(p: &Project, book: &Book, rates: &Rates, customers: &HashMap<Uuid, String>) -> Value {
    let mut out = serde_json::to_value(p).expect("project serialises");
    out["customer_name"] = json!(p.data.customer_id.and_then(|c| customers.get(&c)));
    out["figures"] = json!(book.figures(p, rates));
    // The rate the figures valued billable time at.
    out["fx"] = json!(rates.get(&p.data.currency));
    out
}

async fn customer_names(st: &AppState, ctx: &CompanyCtx) -> AppResult<HashMap<Uuid, String>> {
    Ok(customers::load_all(&st.db, ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect())
}

async fn list_data(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let projects = load_projects(st, ctx).await?;
    let book = Book::load(st, ctx, None).await?;
    let names = customer_names(st, ctx).await?;
    let rates = project_rates(st, ctx, &projects.iter().collect::<Vec<_>>()).await;
    Ok(projects.iter().map(|p| summary(p, &book, &rates, &names)).collect())
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "projects": list_data(&st, &ctx).await?, "members": current_members(&st, &ctx).await? })))
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(data): Input<ProjectData>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let p = insert_project(&st, &ctx, data).await?;
    Ok((StatusCode::CREATED, Json(detail(&st, &ctx, p.id).await?)))
}

/// Project with figures, its time (newest first), expenses and invoices.
async fn detail(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let p = load_project(st, ctx, id).await?;
    let book = Book::load(st, ctx, Some(id)).await?;
    let (names, customers) = (member_names(st, ctx).await?, customer_names(st, ctx).await?);
    let projects = HashMap::from([(p.id, &p)]);
    let rates = project_rates(st, ctx, &[&p]).await;
    let mut out = summary(&p, &book, &rates, &customers);
    out["entries"] = json!(book.entries.iter().map(|e| e.json(&projects, &names)).collect::<Vec<_>>());
    out["expenses"] = json!(
        book.expenses
            .iter()
            .flat_map(|e| book.billed_expenses.shares(e, id).into_iter().map(move |share| json!({
                "id": e.id, "date": e.data.date, "supplier_name": e.data.supplier_name, "description": e.data.description,
                "net_aed": share.net, "credit_note": e.data.credit_note, "invoice_id": share.invoice_id })))
            .collect::<Vec<_>>()
    );
    out["invoices"] = json!(
        book.invoices
            .iter()
            .filter(|s| s.doc.input.lines.iter().any(|l| l.project_id == Some(id)))
            .map(|s| json!({ "id": s.id, "kind": s.kind, "number": s.number, "status": s.status,
                             "issue_date": s.doc.input.issue_date, "currency": s.doc.input.currency,
                             "total": s.doc.totals().tax_inclusive }))
            .collect::<Vec<_>>()
    );
    out["team"] = json!(current_members(st, ctx).await?);
    Ok(out)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(detail(&st, &ctx, id).await?))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut data, seen): Edit<ProjectData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    check_links(&st, &ctx, &data, Some(&load_project(&st, &ctx, id).await?.data)).await?;
    let changed = crate::custom_fields::check(&st, &ctx, "project", Some(id), &mut data.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "projects", ctx.id, id, seen).await?;
    let stored: Vec<u8> = sqlx::query_scalar("SELECT data FROM projects WHERE id=$1 AND company_id=$2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let before: ProjectData = open_doc(&ctx.dek, "projects", id, &stored)?;
    if before.currency != data.currency
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM time_entries WHERE company_id=$1 AND project_id=$2)",
        )
        .bind(ctx.id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(AppError::conflict("project_currency", "The project has time entries in its current currency"));
    }
    sqlx::query("UPDATE projects SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') WHERE id = $1 AND company_id = $2 RETURNING id")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "projects", id, &data))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    ctx.audit_tx(&mut tx, "project.updated", json!({ "project_id": id })).await?;
    tx.commit().await?;
    crate::rules::emit(&st, ctx.id, "project", id, "updated", &changed, &[]).await;
    Ok(Json(detail(&st, &ctx, id).await?))
}

async fn invoice_route(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<InvoiceIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let inv = invoice_project(&st, &ctx, id, req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "invoice_id": inv.id, "project": detail(&st, &ctx, id).await? }))))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EntryQuery {
    project_id: Option<Uuid>,
    from: Option<String>,
    to: Option<String>,
    /// Only the caller's time.
    mine: bool,
}

async fn list_entries(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<EntryQuery>,
) -> AppResult<Json<Vec<Value>>> {
    let (from, to) = (q.from.as_deref().and_then(v::parse_date), q.to.as_deref().and_then(v::parse_date));
    let projects = load_projects(&st, &ctx).await?;
    let by_id: HashMap<Uuid, &Project> = projects.iter().map(|p| (p.id, p)).collect();
    let names = member_names(&st, &ctx).await?;
    Ok(Json(
        load_entries(&st, &ctx, q.project_id)
            .await?
            .iter()
            .filter(|e| !q.mine || e.user_id == Some(ctx.auth.user_id))
            .filter(|e| {
                let d = v::parse_date(&e.data.date);
                from.is_none_or(|f| d.is_some_and(|d| d >= f)) && to.is_none_or(|t| d.is_some_and(|d| d <= t))
            })
            .take(500)
            .map(|e| e.json(&by_id, &names))
            .collect(),
    ))
}

async fn entry_json(st: &AppState, ctx: &CompanyCtx, e: &Entry) -> AppResult<Value> {
    let p = load_project(st, ctx, e.project_id).await?;
    Ok(e.json(&HashMap::from([(p.id, &p)]), &member_names(st, ctx).await?))
}

async fn create_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<EntryIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let e = log_time(&st, &ctx, req).await?;
    Ok((StatusCode::CREATED, Json(entry_json(&st, &ctx, &e).await?)))
}

/// One entry, whichever project it is on now.
async fn get_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(entry_json(&st, &ctx, &load_entry(&st, &ctx, id).await?).await?))
}

async fn put_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<EntryIn>,
) -> AppResult<Json<Value>> {
    let e = update_entry(&st, &ctx, id, req).await?;
    Ok(Json(entry_json(&st, &ctx, &e).await?))
}

async fn remove_entry(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    delete_entry(&st, &ctx, id, &shown.updated_at).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn timer_json(st: &AppState, ctx: &CompanyCtx, e: Option<&Entry>) -> AppResult<Value> {
    Ok(match e {
        Some(e) => entry_json(st, ctx, e).await?,
        None => Value::Null,
    })
}

async fn get_timer(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let r = running(&st, &ctx).await?;
    Ok(Json(json!({ "running": timer_json(&st, &ctx, r.as_ref()).await? })))
}

async fn post_timer(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<EntryIn>) -> AppResult<Json<Value>> {
    let (started, stopped) = start_timer(&st, &ctx, req).await?;
    Ok(Json(json!({
        "running": timer_json(&st, &ctx, Some(&started)).await?,
        "stopped": timer_json(&st, &ctx, stopped.as_ref()).await?,
    })))
}

async fn post_stop(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let stopped = stop_timer(&st, &ctx).await?;
    Ok(Json(json!({ "running": null, "stopped": timer_json(&st, &ctx, stopped.as_ref()).await? })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WeekQuery {
    week: Option<String>,
}

async fn get_timesheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<WeekQuery>,
) -> AppResult<Json<Value>> {
    let day = q.week.as_deref().and_then(v::parse_date).unwrap_or_else(invoices::today);
    Ok(Json(timesheet_data(&st, &ctx, day).await?))
}

async fn put_timesheet(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CellIn>,
) -> AppResult<Json<Value>> {
    let day = set_cell(&st, &ctx, req).await?;
    Ok(Json(timesheet_data(&st, &ctx, day).await?))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_projects",
        description: "Projects with customer, billing, hours logged, unbilled time and expenses, revenue, costs (stock_cost: goods from stock its documents took out), margin and budget use.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "include_closed": { "type": "boolean" } }), &[]),
    },
    Tool {
        name: "get_project",
        description: "One project (id or name) with profitability, its time entries (newest first), expenses and invoices.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "project": { "type": "string", "description": "project id or name" } }), &["project"]),
    },
    Tool {
        name: "create_project",
        description: "Create a project. billing: project_rate (hourly_rate per hour), member_rate (each member's rate), fixed_fee (fixed_fee) or non_billable. Billable projects need a customer_id.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "name": { "type": "string" }, "customer_id": { "type": "string" },
                        "billing": { "type": "string", "enum": BILLING }, "hourly_rate": { "type": "string" },
                        "fixed_fee": { "type": "string" }, "currency": { "type": "string", "description": "ISO 4217, default AED" },
                        "budget_hours": { "type": "string" }, "budget_amount": { "type": "string", "description": "AED" },
                        "start_date": { "type": "string" }, "end_date": { "type": "string" } }),
                &["name"],
            )
        },
    },
    Tool {
        name: "log_time",
        description: "Log the user's time on a project, e.g. \"2 hours on Website redesign yesterday\". Give hours (decimal) or minutes.",
        access: Access::Write,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "project": { "type": "string", "description": "project id or name" },
                        "hours": { "type": "string", "description": "e.g. 1.5" }, "minutes": { "type": "integer" },
                        "date": { "type": "string", "description": "YYYY-MM-DD, default today" },
                        "task": { "type": "string" }, "description": { "type": "string" },
                        "billable": { "type": "boolean", "description": "default true on hourly projects" } }),
                &["project"],
            )
        },
    },
    Tool {
        name: "start_timer",
        description: "Start the user's timer on a project (a running timer is stopped and saved first).",
        access: Access::Write,
        min_role: Role::Viewer,
        schema: || {
            obj(
                json!({ "project": { "type": "string" }, "task": { "type": "string" }, "description": { "type": "string" } }),
                &["project"],
            )
        },
    },
    Tool {
        name: "stop_timer",
        description: "Stop the user's running timer and save the time.",
        access: Access::Write,
        min_role: Role::Viewer,
        schema: || obj(json!({}), &[]),
    },
    Tool {
        name: "invoice_project",
        description: "Create a draft invoice for a project from all its unbilled billable time (one line per task and rate), optionally its unbilled expenses and/or a fixed-fee amount. The invoice stays a draft for review.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "project": { "type": "string" }, "include_time": { "type": "boolean", "description": "default true" },
                        "include_expenses": { "type": "boolean", "description": "default false" },
                        "fixed_amount": { "type": "string", "description": "fixed-fee projects: amount to invoice" },
                        "exchange_rate": { "type": "string", "description": "AED per unit, for non-AED projects" } }),
                &["project"],
            )
        },
    },
];

/// A project by id, exact name or code, or a single partial name match.
async fn find_project(st: &AppState, ctx: &CompanyCtx, key: &str) -> AppResult<Project> {
    if let Ok(id) = key.trim().parse::<Uuid>() {
        return load_project(st, ctx, id).await;
    }
    let key = key.trim().to_lowercase();
    let all = load_projects(st, ctx).await?;
    let exact = |p: &&Project| {
        p.data.name.to_lowercase() == key || p.data.code.as_deref().is_some_and(|c| c.to_lowercase() == key)
    };
    if let Some(p) = all.iter().find(exact) {
        return Ok(p.clone());
    }
    let partial: Vec<&Project> =
        all.iter().filter(|p| p.data.status == "active" && p.data.name.to_lowercase().contains(&key)).collect();
    match partial.as_slice() {
        [p] => Ok((*p).clone()),
        [] => Err(AppError::not_found()),
        _ => Err(AppError::conflict("ambiguous", "Several projects match; use the exact name")),
    }
}

fn flag(v: &Value) -> Option<bool> {
    v.as_bool().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// The time a tool logs, as hours or as minutes: both could mean their sum or one said twice, so both are refused.
fn minutes_of(input: &Value) -> AppResult<u32> {
    let minutes = tool_decimal(input, "minutes", "minutes")?;
    let time = match tool_decimal(input, "hours", "hours")? {
        Some(_) if minutes.is_some() => return Err(AppError::field("minutes", "hours_or_minutes")),
        Some(h) => (h.checked_mul(Decimal::from(60)), "hours"),
        None => (Some(minutes.unwrap_or_default()), "minutes"),
    };
    time.0.and_then(|m| m.round().to_u32()).ok_or_else(|| AppError::field(time.1, "out_of_range"))
}

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let s = |k: &str| {
        input[k]
            .as_str()
            .map(str::to_string)
            .or_else(|| input[k].is_number().then(|| input[k].to_string()))
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
    };
    let dec = |k: &str| tool_decimal(input, k, k);
    let link = |id: Uuid| Some(format!("/c/{}/projects/{id}", ctx.id));
    let card = |summary: String, id: Uuid| Some(ChatAction { tool: name.into(), ok: true, summary, link: link(id) });
    let result: AppResult<ToolOutput> = async {
        match name {
            "list_projects" => {
                let all = flag(&input["include_closed"]).unwrap_or(false);
                let list: Vec<Value> =
                    list_data(st, ctx).await?.into_iter().filter(|p| all || p["status"] == "active").take(50).collect();
                Ok((json!({ "projects": list }), None))
            }
            "get_project" => {
                let p = find_project(st, ctx, &s("project").unwrap_or_default()).await?;
                let mut out = detail(st, ctx, p.id).await?;
                if let Some(list) = out["entries"].as_array_mut() {
                    list.truncate(50);
                }
                Ok((out, None))
            }
            "create_project" => {
                let data = ProjectData {
                    name: s("name").unwrap_or_default(),
                    customer_id: tool_id(input, "customer_id", "customer_id")?,
                    billing: s("billing").unwrap_or_else(|| "project_rate".into()),
                    currency: s("currency").unwrap_or_else(|| "AED".into()),
                    hourly_rate: dec("hourly_rate")?,
                    fixed_fee: dec("fixed_fee")?,
                    budget_hours: dec("budget_hours")?,
                    budget_amount: dec("budget_amount")?,
                    start_date: s("start_date"),
                    end_date: s("end_date"),
                    tax_category: if ctx.profile(&st.db).await?.vat_registered { "S" } else { "O" }.into(),
                    ..Default::default()
                };
                if data.fixed_fee.is_some() && data.billing != "fixed_fee" {
                    return Err(AppError::field("fixed_fee", "not_with_this_billing"));
                }
                let p = insert_project(st, ctx, data).await?;
                Ok((json!({ "created": { "id": p.id, "name": p.data.name } }), card(format!("Project {}", p.data.name), p.id)))
            }
            "log_time" => {
                let p = find_project(st, ctx, &s("project").unwrap_or_default()).await?;
                let req = EntryIn {
                    project_id: Some(p.id),
                    date: s("date").unwrap_or_else(|| invoices::today().to_string()),
                    minutes: minutes_of(input)?,
                    task: s("task"),
                    description: s("description"),
                    billable: flag(&input["billable"]),
                    user_id: None,
                    reprice: false,
                    updated_at: None,
                };
                let e = log_time(st, ctx, req).await?;
                let summary = format!("{} h on {} ({})", hours(e.data.minutes), p.data.name, e.data.date);
                Ok((entry_json(st, ctx, &e).await?, card(summary, p.id)))
            }
            "start_timer" => {
                let p = find_project(st, ctx, &s("project").unwrap_or_default()).await?;
                let req = EntryIn { project_id: Some(p.id), task: s("task"), description: s("description"), ..Default::default() };
                let (started, stopped) = start_timer(st, ctx, req).await?;
                let out = json!({ "running": timer_json(st, ctx, Some(&started)).await?, "stopped": timer_json(st, ctx, stopped.as_ref()).await? });
                Ok((out, card(format!("Timer started on {}", p.data.name), p.id)))
            }
            "stop_timer" => match stop_timer(st, ctx).await? {
                Some(e) => {
                    let summary = format!("Timer stopped: {} h", hours(e.data.minutes));
                    Ok((json!({ "stopped": entry_json(st, ctx, &e).await? }), card(summary, e.project_id)))
                }
                None => Ok((json!({ "stopped": null, "note": "No timer was running" }), None)),
            },
            "invoice_project" => {
                let p = find_project(st, ctx, &s("project").unwrap_or_default()).await?;
                let entries = load_entries(st, ctx, Some(p.id)).await?;
                let time = flag(&input["include_time"]);
                if time == Some(true) && !p.data.hourly() {
                    return Err(AppError::field("include_time", "not_with_this_billing"));
                }
                let time = time.unwrap_or(true) && p.data.hourly();
                let req = InvoiceIn {
                    entry_ids: entries.iter().filter(|e| time && e.unbilled()).map(|e| e.id).collect(),
                    entry_versions: entries.iter().filter(|e| time && e.unbilled()).map(|e| (e.id, rfc3339(e.updated_at))).collect(),
                    expense_ids: if flag(&input["include_expenses"]).unwrap_or(false) {
                        let billed = billed_expenses(&st.db, ctx, None).await?;
                        expenses::load_range(st, ctx, None, None)
                            .await?
                            .iter()
                            .filter(|e| billed.open(e, p.id).is_some())
                            .map(|e| e.id)
                            .collect()
                    } else {
                        Vec::new()
                    },
                    fixed_amount: dec("fixed_amount")?,
                    exchange_rate: dec("exchange_rate")?,
                    issue_date: None,
                };
                let inv = invoice_project(st, ctx, p.id, req).await?;
                let t = inv.doc.totals();
                let summary = format!("Draft invoice for {}: {} {}", p.data.name, inv.doc.input.currency, t.tax_inclusive);
                Ok((
                    json!({ "created": { "id": inv.id, "status": "draft", "total": t.tax_inclusive, "currency": inv.doc.input.currency } }),
                    Some(ChatAction { tool: name.into(), ok: true, summary, link: Some(format!("/c/{}/invoices/{}", ctx.id, inv.id)) }),
                ))
            }
            _ => Ok((json!({ "error": "unknown tool" }), None)),
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn entry(
        date: &str,
        minutes: u32,
        task: Option<&str>,
        user: Uuid,
        rate: Option<&str>,
        cost: Option<&str>,
    ) -> Entry {
        Entry {
            id: Uuid::now_v7(),
            project_id: Uuid::nil(),
            user_id: Some(user),
            invoice_id: None,
            running_since: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            data: EntryData {
                date: date.into(),
                minutes,
                task: task.map(Into::into),
                billable: rate.is_some(),
                rate: rate.map(d),
                cost_rate: cost.map(d),
                ..Default::default()
            },
        }
    }

    fn project(billing: &str) -> Project {
        Project {
            id: Uuid::nil(),
            data: ProjectData {
                name: "Website".into(),
                billing: billing.into(),
                hourly_rate: Some(d("400")),
                ..Default::default()
            },
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn time_is_invoiced_per_task_and_rate_in_order_of_work() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let es = [
            entry("2026-12-02", 90, Some("Design"), a, Some("400"), None),
            entry("2026-12-01", 30, None, b, Some("400"), None),
            entry("2026-12-03", 45, Some("Design"), b, Some("400"), None),
            entry("2026-12-03", 20, Some("Design"), a, Some("500"), None),
        ];
        let refs: Vec<&Entry> = es.iter().collect();
        let names = HashMap::from([(a, "Aisha".to_string()), (b, "Omar".to_string())]);
        let lines = time_lines(&project("project_rate"), &refs, &names).unwrap();
        let got: Vec<(String, Decimal, Decimal)> =
            lines.iter().map(|l| (l.description.clone(), l.quantity, l.unit_price)).collect();
        assert_eq!(
            got,
            vec![
                ("Website".into(), d("0.50"), d("400")),
                ("Website — Design".into(), d("2.25"), d("400")), // 90 + 45 minutes
                ("Website — Design".into(), d("20"), d("8.3333")),
            ]
        );
        assert_eq!(lines.iter().map(|l| l.unit_code.as_str()).collect::<Vec<_>>(), ["HUR", "HUR", "MIN"]);
        assert!(lines.iter().all(|l| l.project_id == Some(Uuid::nil())));
        // Three times 10 minutes at 100 an hour are half an hour, 50.00, though each alone is 16.67.
        let tens: Vec<Entry> =
            (1..=3).map(|n| entry(&format!("2026-12-0{n}"), 10, None, a, Some("100"), None)).collect();
        let line = &time_lines(&project("project_rate"), &tens.iter().collect::<Vec<_>>(), &names).unwrap()[0];
        assert_eq!((line.quantity, line.unit_code.as_str(), line.unit_price), (d("0.5"), "HUR", d("100")));
        // Member-rate projects also split by member and name them.
        let lines = time_lines(&project("member_rate"), &refs, &names).unwrap();
        assert_eq!(lines[1].description, "Website — Design (Aisha)");
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn profitability_and_budget() {
        let u = Uuid::now_v7();
        let mut billed_entry = entry("2026-12-01", 120, None, u, Some("400"), Some("150"));
        billed_entry.invoice_id = Some(Uuid::now_v7());
        let es = [
            billed_entry,
            entry("2026-12-02", 90, None, u, Some("400"), Some("150")),
            entry("2026-12-02", 60, None, u, None, Some("150")),
        ];
        let refs: Vec<&Entry> = es.iter().collect();
        let mut p = project("project_rate").data;
        p.budget_hours = Some(d("10"));
        p.budget_amount = Some(d("5000"));
        let costs = [Cost { aed: d("300"), billed: true }, Cost { aed: d("200"), billed: false }];
        let billed = [
            Billed { aed: d("1100"), fee: Some(d("1100")), issued: true },
            Billed { aed: d("-100"), fee: Some(d("-100")), issued: true },
            Billed { aed: d("600"), fee: Some(d("600")), issued: false },
        ];
        let none = Some(Decimal::ZERO);
        let f = figures(&p, &refs, &costs, &billed, none, Some(Decimal::ONE));
        assert_eq!((f.hours, f.billable_hours, f.unbilled_hours), (d("4.5"), d("3.5"), d("1.5")));
        assert_eq!(f.unbilled_time, d("600.00"));
        assert_eq!((f.revenue, f.draft, f.expenses, f.unbilled_expenses), (d("1000"), d("600"), d("500"), d("200")));
        assert_eq!(f.time_cost, d("675.00")); // 4.5 h × 150
        assert_eq!(f.margin, Some(d("-175.00")));
        assert_eq!(f.margin_percent, Some(d("-17.5")));
        // 3.5 billable hours at 400 + 1 hour at cost 150 + expenses 500.
        assert_eq!(f.used_amount, Some(d("2050.00")));
        assert_eq!((f.hours_used_percent, f.amount_used_percent), (Some(d("45.0")), Some(d("41.0"))));
        assert_eq!(f.fee_remaining, None);
        // 75 of goods from stock is a cost like the others; who may not see it sees nothing that tells it.
        let f = figures(&p, &refs, &costs, &billed, Some(d("75")), Some(Decimal::ONE));
        assert_eq!((f.stock_cost, f.margin, f.margin_percent), (Some(d("75")), Some(d("-250.00")), Some(d("-25.0"))));
        assert_eq!((f.used_amount, f.amount_used_percent), (Some(d("2125.00")), Some(d("42.5"))));
        let f = figures(&p, &refs, &costs, &billed, None, Some(Decimal::ONE));
        assert_eq!((f.stock_cost, f.margin, f.margin_percent, f.used_amount), (None, None, None, None));
        p.billing = "fixed_fee".into();
        p.fixed_fee = Some(d("2000"));
        assert_eq!(figures(&p, &refs, &costs, &billed, none, Some(Decimal::ONE)).fee_remaining, Some(d("400")));
        // A USD project: 3.5 h × USD 400 = USD 1,400 at 3.6725 is AED 5,141.50, plus 1 hour at
        // cost (AED 150) and AED 500 of expenses; without a rate the amount used is unknown, not mixed.
        p.currency = "USD".into();
        let f = figures(&p, &refs, &costs, &billed, none, Some(d("3.6725")));
        assert_eq!((f.used_amount, f.amount_used_percent), (Some(d("5791.50")), Some(d("115.8"))));
        let f = figures(&p, &refs, &costs, &billed, none, None);
        assert_eq!((f.used_amount, f.amount_used_percent, f.time_cost), (None, None, d("675.00")));
    }

    #[test]
    fn rates_snapshot_and_timer_rounding() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut p = project("member_rate").data;
        p.members = vec![MemberRate { user_id: a, rate: Some(d("600")), cost_rate: Some(d("200")) }];
        assert_eq!(p.rates_for(Some(a)), (Some(d("600")), Some(d("200"))));
        assert_eq!(p.rates_for(Some(b)), (Some(d("400")), None)); // falls back to the project rate
        p.billing = "fixed_fee".into();
        assert_eq!(p.rates_for(Some(a)), (None, Some(d("200"))));
        let t = OffsetDateTime::UNIX_EPOCH;
        assert_eq!(elapsed_minutes(t, t + Duration::seconds(5)), 1);
        assert_eq!(elapsed_minutes(t, t + Duration::seconds(61)), 2);
        assert_eq!(elapsed_minutes(t, t + Duration::days(3)), DAY_MINUTES);
        let minutes = |input: Value| minutes_of(&input).ok();
        assert_eq!(minutes(json!({ "hours": "1.5" })), Some(90));
        assert_eq!(minutes(json!({ "hours": 2 })), Some(120));
        assert_eq!(minutes(json!({ "minutes": 45 })), Some(45));
        assert_eq!(minutes(json!({ "hours": 1, "minutes": 30 })), None, "90 minutes, or an hour said twice");
        assert_eq!(minutes(json!({ "hours": "two" })), None);
        assert_eq!(
            week_start(Date::from_calendar_date(2026, time::Month::December, 10).unwrap()).to_string(),
            "2026-12-07"
        );
    }
}
