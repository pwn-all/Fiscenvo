//! Management packs: saved custom reports and standard statements for the last month, the last quarter
//! or the year to date, emailed as PDF and/or XLSX to members and outside addresses on a weekly or
//! monthly schedule. Due packs go out from `POST …/automation/run`, because the server holds no company
//! key on its own; "Send now" sends one at once (docs/REPORTS.md).
use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration};
use uuid::Uuid;

use crate::budgets::add_months;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices;
use crate::io::{self, Sheet};
use crate::ledger::{self, Books, statements};
use crate::mail::{FOOTER, Outgoing};
use crate::registry::Rotated;
use crate::reports;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, filings, rfc3339};

/// Standard statements a pack can hold, in the order they appear.
pub const STANDARD: &[(&str, &str)] = &[
    ("profit_and_loss", "Profit and loss"),
    ("balance_sheet", "Balance sheet"),
    ("cash_flow", "Cash flow"),
    ("changes_in_equity", "Changes in equity"),
    ("cash_forecast", "Cash-flow forecast (13 weeks)"),
    ("aged_receivables", "Aged receivables"),
    ("aged_payables", "Aged payables"),
    ("vat_summary", "VAT summary"),
];
const PERIODS: &[&str] = &["last_month", "last_quarter", "year_to_date", "last_year"];
const MAX_RECIPIENTS: usize = 20;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Schedule {
    /// "week", "month", "quarter" or "year" (RD 3.2.4 item 12: weekly, monthly, quarterly, annually).
    pub every: String,
    /// Weekly: 1 = Monday … 7 = Sunday.
    pub weekday: u8,
    /// Monthly, quarterly and yearly: 1–28, so every month has the day.
    pub day: u8,
    /// Yearly: the month (1–12). Quarterly runs in January, April, July and October.
    pub month: u8,
}

/// A pack (sealed in `report_packs.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PackDef {
    pub name: String,
    /// Saved custom reports, in this order.
    pub reports: Vec<Uuid>,
    /// Keys of `STANDARD`.
    pub standard: Vec<String>,
    /// "last_month", "last_quarter" or "year_to_date".
    pub period: String,
    pub schedule: Schedule,
    /// Members (user ids) who receive it.
    pub members: Vec<Uuid>,
    /// Outside addresses (an external effect: API tokens need the full scope).
    pub emails: Vec<String>,
    /// "pdf" and/or "xlsx".
    pub formats: Vec<String>,
}

// ---------------------------------------------------------------------------
// Schedule and period (pure)
// ---------------------------------------------------------------------------

/// Whether the `day` of month `m` is a scheduled day (monthly every month, quarterly in the first month of
/// each calendar quarter, yearly in `month`).
fn runs_in(s: &Schedule, m: Date) -> bool {
    let n = u8::from(m.month());
    match s.every.as_str() {
        "quarter" => n % 3 == 1,
        "year" => n == s.month,
        _ => true,
    }
}

/// The first scheduled day after `d`.
pub fn next_after(s: &Schedule, d: Date) -> Date {
    if s.every == "week" {
        let ahead = (i64::from(s.weekday) - i64::from(d.weekday().number_from_monday())).rem_euclid(7);
        return d + Duration::days(if ahead == 0 { 7 } else { ahead });
    }
    (0..=12)
        .map(|i| add_months(d, i).replace_day(s.day).expect("days 1-28 exist in every month"))
        .find(|c| *c > d && runs_in(s, *c))
        .expect("a scheduled day within 13 months")
}

/// The last scheduled day on or before `d`.
pub fn last_on_or_before(s: &Schedule, d: Date) -> Date {
    if s.every == "week" {
        return d - Duration::days((i64::from(d.weekday().number_from_monday()) - i64::from(s.weekday)).rem_euclid(7));
    }
    (0..=12)
        .map(|i| add_months(d, -i).replace_day(s.day).expect("days 1-28 exist in every month"))
        .find(|c| *c <= d && runs_in(s, *c))
        .expect("a scheduled day within 13 months")
}

/// What a pack sent on `on` covers: the last full calendar month or quarter before that day, or the
/// financial year up to the day before.
pub fn period(key: &str, on: Date, years: &ledger::Years) -> (Date, Date) {
    if key == "year_to_date" {
        let end = on - Duration::days(1);
        return (years.start(end), end);
    }
    reports::period_range(key, on, years).expect("a validated period")
}

// ---------------------------------------------------------------------------
// Standard statements as tables (amounts in AED from the ledger)
// ---------------------------------------------------------------------------

fn sheet(title: &str, note: String, header: &[&str]) -> Sheet {
    Sheet {
        title: title.into(),
        note,
        header: header.iter().map(|h| h.to_string()).collect(),
        numeric: header.iter().enumerate().map(|(i, _)| i > 0).collect(),
        rows: Vec::new(),
        strong: Vec::new(),
    }
}

fn push(s: &mut Sheet, cells: Vec<String>, strong: bool) {
    if strong {
        s.strong.push(s.rows.len());
    }
    s.rows.push(cells);
}

/// The VAT 201 boxes for the period, as the return would prefill them (before adjustments).
fn vat_sheet(figures: &Value, note: String) -> Sheet {
    let mut s = sheet("VAT summary", note, &["Box", "Description", "Amount (AED)", "VAT (AED)"]);
    s.numeric[1] = false;
    for b in figures["boxes"].as_array().into_iter().flatten() {
        let id = b["box"].as_str().unwrap_or_default();
        let label = filings::VAT_LABELS.iter().find(|(k, _)| *k == id).map_or("", |(_, l)| *l);
        let cell = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        push(&mut s, vec![id.into(), label.into(), cell("amount"), cell("vat")], ["8", "11", "14"].contains(&id));
    }
    for r in filings::previous_rows(figures) {
        let cells = ["box", "label", "amount", "vat"].map(|k| r[k].as_str().unwrap_or_default().to_string());
        push(&mut s, cells.to_vec(), false);
    }
    s
}

/// Every table of the pack for `[from, to]` as `ctx` sees the books (saved reports: at most as
/// their last saver does). Saved reports use the pack's period instead of their own (unless their source
/// has no dates); reports deleted since, and payroll reports below admin, are skipped.
async fn build(st: &AppState, ctx: &CompanyCtx, p: &PackDef, from: Date, to: Date) -> AppResult<Vec<Sheet>> {
    let mut sheets = Vec::new();
    let saved = reports::load_all(st, ctx).await?;
    for id in &p.reports {
        let Some(r) = saved.iter().find(|r| r.id == *id && reports::allowed(&r.def, ctx.role)) else { continue };
        let mut def = r.def.clone();
        if reports::source(&def.source).is_some_and(|s| s.date.is_some()) {
            def.filters.period = Some("custom".into());
            (def.filters.from, def.filters.to) = (Some(from.to_string()), Some(to.to_string()));
        }
        let payroll_totals = ctx.payroll_totals && def.saver_payroll();
        let view = CompanyCtx { role: ctx.role.min(def.saver()), payroll_totals, ..ctx.clone() };
        let out = reports::execute(st, &view, &def, reports::MAX_ROWS).await?;
        sheets.push(reports::to_sheet(&def.name, &out));
    }
    if p.standard.is_empty() {
        return Ok(sheets);
    }
    let books = Books::load(st, ctx).await?;
    let settings = ledger::settings(st, ctx).await?;
    let (basis, years) = (settings.basis, ledger::years(st, ctx).await?);
    let postings = books.postings(basis);
    let basis_name = if basis == ledger::Basis::Cash { "cash" } else { "accrual" };
    // Each statement beside the period before it (B113; IAS 1.38): the month, quarter or financial year before, the same
    // days a year earlier for the year to date.
    let compare = if p.period == "year_to_date" { "previous_year" } else { "previous_period" };
    let periods = statements::earlier(from, to, compare, 1, &years);
    let (was_from, was_to) = periods[1];
    let payroll = crate::payroll::left_out(st, ctx).await?;
    let beside = format!(" · beside {was_from} – {was_to}");
    let statement = |kind: &'static str| {
        let spec = statements::Spec {
            kind,
            basis,
            periods: periods.clone(),
            extra: statements::Extra::Change,
            ifrs18: settings.framework.as_deref() == Some("ifrs") && statements::ifrs18_applies(to, &years),
            framework: settings.framework.clone(),
            years: years.clone(),
        };
        // Its columns are the parts of equity: one period.
        let beside = if kind == "changes_in_equity" { "" } else { &beside };
        let note = format!("{from} – {to} · {basis_name} basis{beside}{payroll}");
        statements::sheet(&books.statement(&postings, &spec), note)
    };
    for (key, _) in STANDARD.iter().filter(|(k, _)| p.standard.iter().any(|x| x == k)) {
        sheets.push(match *key {
            "profit_and_loss" | "balance_sheet" | "cash_flow" | "changes_in_equity" => statement(key),
            // The next 13 weeks from the day the pack is made (B152): what is expected in and out, never posted.
            "cash_forecast" => {
                let f = crate::forecast::forecast(st, ctx, &Default::default()).await?;
                let mut s = sheet(
                    "Cash-flow forecast",
                    format!("From {} · expected, not booked{payroll}", f.as_of),
                    &["From", "To", "Opening (AED)", "In (AED)", "Out (AED)", "Closing (AED)"],
                );
                for row in crate::forecast::sheet_rows(&f.periods) {
                    push(&mut s, row, false);
                }
                s
            }
            // Open documents at the end of the period by due date, reconciled with 1100 or 2000 (`statements::aging`).
            "aged_receivables" | "aged_payables" => {
                let payables = *key == "aged_payables";
                let r = crate::statements::aging(st, ctx, payables, to, false, &crate::statements::BUCKETS).await?;
                crate::statements::aging_sheets(&r, payables).swap_remove(0)
            }
            _ => {
                let vat = filings::vat_snapshot(st, ctx, from, to).await?;
                vat_sheet(&vat.figures, format!("{from} – {to} · as the VAT return prefills it, before adjustments"))
            }
        });
    }
    Ok(sheets)
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

struct Pack {
    id: Uuid,
    next_run: Date,
    def: PackDef,
    updated_at: time::OffsetDateTime,
}

async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Pack>> {
    let rows = sqlx::query(
        "SELECT id, next_run, data, updated_at FROM report_packs WHERE company_id = $1 ORDER BY created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let def = open_doc(&ctx.dek, "report_packs", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok(Pack { id, next_run: r.get("next_run"), def, updated_at: r.get("updated_at") })
        })
        .collect()
}

async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Pack> {
    load_all(st, ctx).await?.into_iter().find(|p| p.id == id).ok_or_else(AppError::not_found)
}

fn delivery_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": r.get::<Uuid, _>("id"), "at": rfc3339(r.get("created_at")), "trigger": r.get::<String, _>("trigger"),
        "status": r.get::<String, _>("status"), "error": r.get::<Option<String>, _>("error"),
        "recipients": r.get::<i32, _>("recipients"),
        "period_start": r.get::<Date, _>("period_start").to_string(), "period_end": r.get::<Date, _>("period_end").to_string(),
    })
}

const DELIVERY_COLUMNS: &str = "id, pack_id, created_at, trigger, status, error, recipients, period_start, period_end";

impl Pack {
    fn to_json(&self, deliveries: Vec<Value>) -> Value {
        let mut out = serde_json::to_value(&self.def).expect("pack serialises");
        out["id"] = json!(self.id);
        out["next_run"] = json!(self.next_run.to_string());
        out["updated_at"] = json!(crate::rfc3339(self.updated_at));
        out["deliveries"] = json!(deliveries);
        out
    }
}

/// Checks and normalises a pack; external addresses need the full scope on API tokens.
/// `old`: the pack an edit changes.
async fn validate(st: &AppState, ctx: &CompanyCtx, p: &mut PackDef, old: Option<&PackDef>) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    p.name = p.name.trim().to_string();
    e.text("name", &p.name, 1, 100);
    let saved: Vec<Uuid> = reports::load_all(st, ctx).await?.iter().map(|r| r.id).collect();
    if p.reports.len() > 20 {
        e.add("reports", "too_many");
    }
    let held = |ids: fn(&PackDef) -> &Vec<Uuid>| old.map(ids).cloned().unwrap_or_default();
    let added = v::new_refs(p.reports.iter().copied(), held(|o| &o.reports));
    for (i, id) in p.reports.iter().enumerate() {
        if (added.contains(id) && !saved.contains(id)) || p.reports[..i].contains(id) {
            e.add(format!("reports.{i}"), "invalid");
        }
    }
    for (i, key) in p.standard.iter().enumerate() {
        if !STANDARD.iter().any(|(k, _)| k == key) || p.standard[..i].contains(key) {
            e.add(format!("standard.{i}"), "invalid");
        }
    }
    if p.reports.is_empty() && p.standard.is_empty() {
        e.add("reports", "required");
    }
    if !PERIODS.contains(&p.period.as_str()) {
        e.add("period", "invalid");
    }
    match p.schedule.every.as_str() {
        "week" if (1..=7).contains(&p.schedule.weekday) => {}
        "week" => e.add("schedule.weekday", "out_of_range"),
        "year" if !(1..=12).contains(&p.schedule.month) => e.add("schedule.month", "out_of_range"),
        "month" | "quarter" | "year" if (1..=28).contains(&p.schedule.day) => {}
        "month" | "quarter" | "year" => e.add("schedule.day", "out_of_range"),
        _ => e.add("schedule.every", "invalid"),
    }
    let members: Vec<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM memberships WHERE company_id = $1 AND user_id = ANY($2)")
            .bind(ctx.id)
            .bind(&p.members)
            .fetch_all(&st.db)
            .await?;
    let added = v::new_refs(p.members.iter().copied(), held(|o| &o.members));
    for (i, id) in p.members.iter().enumerate() {
        if (added.contains(id) && !members.contains(id)) || p.members[..i].contains(id) {
            e.add(format!("members.{i}"), "invalid");
        }
    }
    for x in p.emails.iter_mut() {
        *x = x.trim().to_lowercase();
    }
    for (i, x) in p.emails.iter().enumerate() {
        if !v::is_email(x) {
            e.add(format!("emails.{i}"), "invalid_email");
        } else if p.emails[..i].contains(x) {
            e.add(format!("emails.{i}"), "invalid");
        }
    }
    if p.members.len() + p.emails.len() > MAX_RECIPIENTS {
        e.add("emails", "too_many");
    }
    if p.members.is_empty() && p.emails.is_empty() {
        e.add("members", "required");
    }
    if p.formats.is_empty() || p.formats.iter().any(|f| !["pdf", "xlsx"].contains(&f.as_str())) {
        e.add("formats", if p.formats.is_empty() { "required" } else { "invalid" });
    }
    p.formats.dedup();
    e.finish()?;
    if !p.emails.is_empty() {
        crate::integrations::require_full_scope(&ctx.auth)?;
    }
    Ok(())
}

async fn store(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    p: &PackDef,
    new: bool,
    seen: Option<time::OffsetDateTime>,
) -> AppResult<()> {
    let next = next_after(&p.schedule, invoices::today());
    let mut tx = ctx.begin(&st.db).await?;
    if !new {
        v::hold_seen(&mut tx, "report_packs", ctx.id, id, seen).await?;
    }
    let data = seal_doc(&ctx.dek, "report_packs", id, p);
    let done = if new {
        sqlx::query("INSERT INTO report_packs (id, company_id, next_run, data) VALUES ($1, $2, $3, $4)")
    } else {
        sqlx::query(
            "UPDATE report_packs SET next_run = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2",
        )
    }
    .bind(id)
    .bind(ctx.id)
    .bind(next)
    .bind(data)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if done == 0 {
        return Err(AppError::not_found());
    }
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// Member addresses with their role (current members with key access only: not someone who left or
/// awaits an admin's re-grant after a password reset, or whose membership has ended), then the outside ones,
/// without duplicates.
/// A listed address that belongs to a member is that member; only outside addresses, set by an owner or
/// admin, get their view.
async fn recipients(st: &AppState, ctx: &CompanyCtx, p: &PackDef) -> AppResult<Vec<(String, Role, bool)>> {
    let members: Vec<(String, String, bool, String)> = sqlx::query_as(
        "SELECT lower(u.email), m.role, \
                m.wrapped_dek IS NOT NULL AND (m.valid_until IS NULL OR m.valid_until > now()), m.access::text \
         FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND (m.user_id = ANY($2) OR lower(u.email) = ANY($3)) ORDER BY 1",
    )
    .bind(ctx.id)
    .bind(&p.members)
    .bind(&p.emails)
    .fetch_all(&st.db)
    .await?;
    let mut to = Vec::new();
    for (e, r, key, access) in &members {
        // A cashier sees no books, so receives no pack (nor does its address as an outside recipient).
        let Some(role) = Role::parse(r).filter(|r| *r >= Role::Viewer) else { continue };
        let Ok(stored) = crate::access::limits(role, access) else { continue };
        let (limits, payroll) = crate::access::split(role, stored);
        // A member with restricted access (`access.rs`) gets no pack: it spans every area.
        if *key && limits.is_empty() {
            to.push((e.clone(), role.min(Role::Admin), payroll));
        }
    }
    for e in &p.emails {
        if !members.iter().any(|(x, ..)| x == e) {
            to.push((e.clone(), Role::Admin, true));
        }
    }
    Ok(to)
}

type Attachment = (String, String, Vec<u8>);

/// The pack for `[from, to]`: its title, table of contents and attachments in the chosen formats.
async fn render(
    st: &AppState,
    ctx: &CompanyCtx,
    p: &PackDef,
    from: Date,
    to: Date,
    company: &str,
) -> AppResult<(String, Vec<String>, Vec<Attachment>)> {
    let sheets = build(st, ctx, p, from, to).await?;
    if sheets.is_empty() {
        return Err(AppError::internal("no tables left")); // a workbook without sheets is a corrupt file
    }
    let title = format!("{} {from} – {to}", p.name);
    let contents = sheets.iter().enumerate().map(|(i, s)| format!("{}. {}", i + 1, s.title)).collect();
    let base = reports::file_name(&p.name);
    let mut attachments = Vec::new();
    if p.formats.iter().any(|f| f == "xlsx") {
        attachments.push((format!("{base}.xlsx"), io::XLSX_TYPE.to_string(), io::xlsx(&sheets)));
    }
    if p.formats.iter().any(|f| f == "pdf") {
        let bytes = reports::render_pdf(company.to_string(), title.clone(), sheets).await?;
        attachments.push((format!("{base}.pdf"), "application/pdf".to_string(), bytes));
    }
    Ok((title, contents, attachments))
}

/// Builds the pack for the period of `on` and emails it to each recipient separately (so outside
/// recipients never see each other's addresses). Records the delivery: status, period and recipient
/// count, never figures or addresses.
async fn deliver(st: &AppState, ctx: &CompanyCtx, id: Uuid, p: &PackDef, on: Date, trigger: &str) -> AppResult<Value> {
    let (from, to) = period(&p.period, on, &ledger::years(st, ctx).await?);
    let addresses = recipients(st, ctx, p).await?;
    let profile = ctx.profile(&st.db).await?;
    let company = profile.display_name().to_string();
    let (status, error) = match (crate::smtp::mailer(st, ctx).await?, addresses.is_empty()) {
        (None, _) => ("failed", Some("email_off")),
        (_, true) => ("failed", Some("no_recipients")),
        (Some(mailer), false) => {
            // Built once per recipient view, whoever's visit produced it (they get only the status
            // back): payroll goes to owners and admins, the members granted payroll totals and the
            // outside addresses an owner or admin chose.
            let mut by_view: BTreeMap<(Role, bool), Vec<&String>> = BTreeMap::new();
            for (address, role, payroll) in &addresses {
                by_view.entry((*role, *payroll)).or_default().push(address);
            }
            let (mut failed, mut error) = (0, None);
            for ((role, payroll_totals), group) in by_view {
                let view = CompanyCtx { role, payroll_totals, ..ctx.clone() };
                let (title, contents, attachments) = match render(st, &view, p, from, to, &company).await {
                    Ok(built) => built,
                    Err(e) => {
                        tracing::warn!("management pack {id} could not be built: {e:?}");
                        (failed, error) = (failed + group.len(), error.or(Some("build_failed")));
                        continue;
                    }
                };
                let body = format!(
                    "{company}: management pack \"{}\" for {from} – {to} is attached.\n\n{}\n\n\
                     Amounts are in AED from the books unless a report shows another currency.\n\n\
                     حزمة التقارير الإدارية \"{}\" لشركة {company} للفترة {from} – {to} مرفقة.{FOOTER}",
                    p.name,
                    contents.join("\n"),
                    p.name
                );
                for address in group {
                    let message = Outgoing {
                        to: vec![address.clone()],
                        cc: Vec::new(),
                        reply_to: profile.email.clone().or_else(|| Some(ctx.auth.email.clone())),
                        from_name: Some(company.clone()),
                        subject: format!("{title} / حزمة التقارير الإدارية"),
                        body: body.clone(),
                        attachments: attachments.clone(),
                    };
                    if let Err(e) = mailer.send_full(&message).await {
                        tracing::warn!("management pack {id} to one recipient failed: {e}");
                        (failed, error) = (failed + 1, error.or(Some("send_failed")));
                    }
                }
            }
            match failed {
                0 => ("sent", None),
                n if n == addresses.len() => ("failed", error),
                _ => ("partial", error),
            }
        }
    };
    let delivery = Uuid::now_v7();
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO report_pack_deliveries (id, pack_id, company_id, trigger, period_start, period_end, status, error, \
         recipients, by_user) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING {DELIVERY_COLUMNS}"
    )))
    .bind(delivery)
    .bind(id)
    .bind(ctx.id)
    .bind(trigger)
    .bind(from)
    .bind(to)
    .bind(status)
    .bind(error)
    .bind(i32::try_from(addresses.len()).unwrap_or(i32::MAX))
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    ctx.audit(
        &st.db,
        "report_pack.sent",
        json!({ "pack_id": id, "delivery_id": delivery, "trigger": trigger, "status": status,
                "recipients": addresses.len(), "external": p.emails.len() }),
    )
    .await;
    Ok(delivery_json(&row))
}

/// Due packs: each is claimed by moving its next run on (so two visits never send it twice), then sent
/// once for the latest scheduled day; days missed while nobody opened the app are not sent again, nor
/// is a claimed run whose sending failed.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({}));
    }
    let today = invoices::today();
    let due: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM report_packs WHERE company_id = $1 AND next_run <= $2")
        .bind(ctx.id)
        .bind(today)
        .fetch_all(&st.db)
        .await?;
    let (mut sent, mut failed) = (0, 0);
    if due.is_empty() {
        return Ok(json!({ "sent": 0, "failed": 0 }));
    }
    for pack in load_all(st, ctx).await?.into_iter().filter(|p| due.contains(&p.id)) {
        // Still due, not "unchanged": a visit that read `due` before another claimed it loads the new date.
        let claimed = sqlx::query("UPDATE report_packs SET next_run = $3 WHERE id = $1 AND next_run <= $2")
            .bind(pack.id)
            .bind(today)
            .bind(next_after(&pack.def.schedule, today))
            .execute(&st.db)
            .await?
            .rows_affected();
        if claimed == 0 {
            continue; // another request is sending it
        }
        let on = last_on_or_before(&pack.def.schedule, today);
        match deliver(st, ctx, pack.id, &pack.def, on, "schedule").await {
            Ok(d) if d["status"] == "sent" => sent += 1,
            Ok(_) => failed += 1,
            Err(e) => {
                // One pack's error (e.g. unreadable mail settings) must not stop the others or the run.
                tracing::warn!("management pack {} could not be sent: {e:?}", pack.id);
                failed += 1;
            }
        }
    }
    Ok(json!({ "sent": sent, "failed": failed }))
}

// ---------------------------------------------------------------------------
// HTTP (owners and admins)
// ---------------------------------------------------------------------------

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    let last = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT ON (pack_id) {DELIVERY_COLUMNS} FROM report_pack_deliveries WHERE company_id = $1 \
         ORDER BY pack_id, created_at DESC"
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        load_all(&st, &ctx)
            .await?
            .iter()
            .map(|p| {
                let mine = last.iter().filter(|r| r.get::<Uuid, _>("pack_id") == p.id).map(delivery_json).collect();
                p.to_json(mine)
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
    let pack = load(&st, &ctx, id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DELIVERY_COLUMNS} FROM report_pack_deliveries WHERE pack_id = $1 ORDER BY created_at DESC LIMIT 20"
    )))
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(pack.to_json(rows.iter().map(delivery_json).collect())))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut p): Input<PackDef>) -> AppResult<Response> {
    validate(&st, &ctx, &mut p, None).await?;
    let id = Uuid::now_v7();
    store(&st, &ctx, id, &p, true, None).await?;
    ctx.audit(&st.db, "report_pack.created", json!({ "pack_id": id, "external": p.emails.len() })).await;
    Ok((StatusCode::CREATED, Json(load(&st, &ctx, id).await?.to_json(Vec::new()))).into_response())
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut p, seen): Edit<PackDef>,
) -> AppResult<Json<Value>> {
    let old = load(&st, &ctx, id).await?;
    validate(&st, &ctx, &mut p, Some(&old.def)).await?;
    store(&st, &ctx, id, &p, false, seen).await?;
    ctx.audit(&st.db, "report_pack.updated", json!({ "pack_id": id, "external": p.emails.len() })).await;
    read(State(st), ctx, Path((Uuid::nil(), id))).await
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let done = sqlx::query("DELETE FROM report_packs WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?
        .rows_affected();
    if done == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "report_pack.deleted", json!({ "pack_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// "Send now": the period as of today; the schedule is unchanged. The path ends in `email`, so API
/// tokens need the full scope.
async fn send_now(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    v::InputOr(shown): v::InputOr<v::Shown>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let pack = load(&st, &ctx, id).await?;
    v::check_seen(v::version(&shown.updated_at)?, pack.updated_at)?;
    if !pack.def.emails.is_empty() {
        crate::integrations::require_full_scope(&ctx.auth)?;
    }
    st.guard.hit(&format!("report-pack-email:{}", ctx.id), 20, 3600).await?;
    Ok(Json(deliver(&st, &ctx, id, &pack.def, invoices::today(), "manual").await?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/report-packs", get(list).post(create))
        .route("/api/companies/{cid}/report-packs/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/report-packs/{id}/email", post(send_now))
}

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "report_packs.data",
    aad: "report_packs",
    select: "SELECT id, data FROM report_packs WHERE company_id = $1",
    update: "UPDATE report_packs SET data = $2 WHERE id = $1",
}];

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn weekly(weekday: u8) -> Schedule {
        Schedule { every: "week".into(), weekday, ..Default::default() }
    }

    fn monthly(day: u8) -> Schedule {
        Schedule { every: "month".into(), day, ..Default::default() }
    }

    #[test]
    fn quarterly_and_yearly_due_dates() {
        let quarterly = Schedule { every: "quarter".into(), day: 5, ..Default::default() };
        let fri = date!(2026 - 12 - 11);
        assert_eq!(next_after(&quarterly, fri), date!(2027 - 01 - 05));
        assert_eq!(last_on_or_before(&quarterly, fri), date!(2026 - 10 - 05));
        assert_eq!(next_after(&quarterly, date!(2026 - 10 - 05)), date!(2027 - 01 - 05), "today is not after today");
        assert_eq!(last_on_or_before(&quarterly, date!(2026 - 10 - 05)), date!(2026 - 10 - 05));
        let yearly = Schedule { every: "year".into(), day: 15, month: 1, ..Default::default() };
        assert_eq!(next_after(&yearly, fri), date!(2027 - 01 - 15));
        assert_eq!(last_on_or_before(&yearly, fri), date!(2026 - 01 - 15));
        assert_eq!(next_after(&yearly, date!(2027 - 01 - 15)), date!(2028 - 01 - 15));
        assert_eq!(last_on_or_before(&yearly, date!(2027 - 01 - 14)), date!(2026 - 01 - 15));
        assert_eq!(
            period("last_year", date!(2027 - 01 - 15), &ledger::Years::ending(12)),
            (date!(2026 - 01 - 01), date!(2026 - 12 - 31))
        );
    }

    #[test]
    fn due_dates() {
        // 2026-12-11 is a Friday.
        let fri = date!(2026 - 12 - 11);
        assert_eq!(next_after(&weekly(1), fri), date!(2026 - 12 - 14));
        assert_eq!(next_after(&weekly(5), fri), date!(2026 - 12 - 18), "the same weekday is next week");
        assert_eq!(last_on_or_before(&weekly(5), fri), fri);
        assert_eq!(last_on_or_before(&weekly(1), fri), date!(2026 - 12 - 07));
        assert_eq!(next_after(&monthly(1), fri), date!(2027 - 01 - 01));
        assert_eq!(next_after(&monthly(15), fri), date!(2026 - 12 - 15));
        assert_eq!(next_after(&monthly(11), fri), date!(2027 - 01 - 11), "today is not after today");
        assert_eq!(last_on_or_before(&monthly(15), fri), date!(2026 - 11 - 15));
        assert_eq!(last_on_or_before(&monthly(28), date!(2027 - 01 - 05)), date!(2026 - 12 - 28));
    }

    #[test]
    fn pack_periods() {
        let jan1 = date!(2027 - 01 - 01);
        assert_eq!(
            period("last_month", jan1, &ledger::Years::ending(12)),
            (date!(2026 - 12 - 01), date!(2026 - 12 - 31))
        );
        assert_eq!(
            period("last_quarter", jan1, &ledger::Years::ending(12)),
            (date!(2026 - 10 - 01), date!(2026 - 12 - 31))
        );
        assert_eq!(
            period("year_to_date", jan1, &ledger::Years::ending(12)),
            (date!(2026 - 01 - 01), date!(2026 - 12 - 31)),
            "the whole year just ended"
        );
        assert_eq!(
            period("year_to_date", date!(2026 - 12 - 11), &ledger::Years::ending(3)),
            (date!(2026 - 04 - 01), date!(2026 - 12 - 10))
        );
        assert_eq!(
            period("last_month", date!(2026 - 03 - 15), &ledger::Years::ending(12)),
            (date!(2026 - 02 - 01), date!(2026 - 02 - 28))
        );
    }

    /// January to June 2026 was a year of its own: the pack of July shows it beside the whole of 2025, 100,000 of profit
    /// and not the 60,000 of its second half.
    #[test]
    fn a_last_year_pack_stands_beside_the_year_before() {
        let moved = ledger::Years::with(6, None, &[(date!(2026 - 01 - 01), date!(2026 - 06 - 30))]);
        let (from, to) = period("last_year", date!(2026 - 07 - 15), &moved);
        assert_eq!((from, to), (date!(2026 - 01 - 01), date!(2026 - 06 - 30)));
        let beside = statements::earlier(from, to, "previous_period", 1, &moved)[1];
        let earned = [(date!(2025 - 03 - 31), 40_000), (date!(2025 - 09 - 30), 60_000), (date!(2024 - 12 - 31), 9)];
        let profit: i32 = earned.iter().filter(|(d, _)| beside.0 <= *d && *d <= beside.1).map(|x| x.1).sum();
        assert_eq!(profit, 100_000);
    }

    /// The books were closed to June 2026 under a December year end, moved to June since: of 30,000 earned in February and
    /// 70,000 in August, the pack of last year, made in December, has the 30,000, beside the whole of 2025.
    #[test]
    fn a_last_year_pack_ends_where_this_year_begins() {
        let years = ledger::Years::closed_to(date!(2026 - 06 - 30), 12, 6);
        let (from, to) = period("last_year", date!(2026 - 12 - 15), &years);
        assert_eq!((from, to), (date!(2026 - 01 - 01), date!(2026 - 06 - 30)));
        let earned = [(date!(2026 - 02 - 10), 30_000), (date!(2026 - 08 - 10), 70_000)];
        let profit: i32 = earned.iter().filter(|(d, _)| from <= *d && *d <= to).map(|x| x.1).sum();
        assert_eq!(profit, 30_000);
        let beside = statements::earlier(from, to, "previous_period", 1, &years)[1];
        assert_eq!(beside, (date!(2025 - 01 - 01), date!(2025 - 12 - 31)));
        // A report of both by financial year has a column for each.
        let columns = statements::split(from, date!(2026 - 12 - 31), "year", &years);
        assert_eq!(columns, [(from, to), (date!(2026 - 07 - 01), date!(2026 - 12 - 31))]);
    }
}
