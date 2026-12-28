//! Automation rules (docs/CUSTOMIZATION.md): "when <event> [and <conditions>] then <actions>", set up by
//! owners and admins.
//!
//! - **Events.** A change queues an event (`emit`: identifiers only) when an active rule listens to it;
//!   scheduled and time-based rules (daily, weekly, overdue, below reorder) are due by date. Both run in
//!   `automate`, from `POST …/automation/run`: the server holds no company key on its own.
//! - **Authority.** A rule acts as the member who last saved it: their role and access per area as of each
//!   run, whoever's visit runs it. A saver who left, lost key access or fell below accountant stops it.
//!   Emails and bell notices reach only members who may see the record's area.
//! - **Guards.** A rule never runs on a change that its own actions caused, directly or through other rules
//!   (the event's `chain`); chains stop after `MAX_CHAIN` rules; a company runs at most `MAX_RUNS` rules an
//!   hour and queues at most `MAX_QUEUE` events. Every run is logged (rule, record, outcome).
//! - **No scripting.** Conditions compare fields; actions are a fixed list.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::delete, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row;
use time::{Date, Duration};
use uuid::Uuid;

use crate::access::{Area, Level};
use crate::auth::{Auth, Session};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::custom_fields::{self as cf, Object};
use crate::error::{AppError, AppResult};
use crate::mail::Outgoing;
use crate::registry::Rotated;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, orders, rfc3339};

/// Events each object offers. `updated` also queues `field_changed` when custom fields changed.
pub const EVENTS: &[(&str, &[&str])] = &[
    ("customer", &["created", "updated", "field_changed", "credit_exceeded", "daily", "weekly"]),
    ("item", &["created", "updated", "field_changed", "below_reorder", "batch_expiring", "daily", "weekly"]),
    ("invoice", &["created", "updated", "field_changed", "submitted", "issued", "paid", "overdue", "daily", "weekly"]),
    ("quote", &["created", "updated", "field_changed", "accepted", "converted", "daily", "weekly"]),
    ("sales_order", &["created", "updated", "field_changed", "confirmed", "daily", "weekly"]),
    ("delivery_note", &["created", "updated", "field_changed", "delivered", "invoice_due", "daily", "weekly"]),
    ("expense", &["created", "updated", "field_changed", "submitted", "approved", "daily", "weekly"]),
    (
        "purchase_order",
        &["created", "updated", "field_changed", "submitted", "approved", "sent", "acknowledged", "daily", "weekly"],
    ),
    ("supplier", &["created", "updated", "field_changed", "daily", "weekly"]),
    ("payment_batch", &["approved", "sent"]),
    ("project", &["created", "updated", "field_changed", "daily", "weekly"]),
    ("deal", &["created", "updated", "field_changed", "stage_changed", "daily", "weekly"]),
    ("employee", &["created", "updated", "field_changed", "daily", "weekly"]),
    ("person", &["created", "updated", "field_changed", "document_expiring", "daily", "weekly"]),
    ("leave", &["requested", "approved"]),
    ("timesheet", &["approved"]),
    ("applicant", &["stage_changed"]),
    ("file", &["created", "updated", "field_changed", "request_fulfilled", "expiring", "daily", "weekly"]),
    // Cheques of the register (docs/BANK.md "Cheques"): `maturing` within `days` of their date, `bounced`.
    ("cheque", &["maturing", "bounced"]),
];
/// Events found by date in `automate` rather than queued by a change.
const SCHEDULED: &[&str] = &[
    "daily",
    "weekly",
    "overdue",
    "below_reorder",
    "invoice_due",
    "batch_expiring",
    "document_expiring",
    "maturing",
    "expiring",
];
/// Scheduled events that run once per record (within the 90 days the run log is kept); the other conditions
/// (below reorder, a batch or an employee document expiring) at most weekly per record. A failed run counts for the
/// actions it did (`Last::resume`).
const ONCE: &[&str] = &["overdue", "invoice_due", "maturing"];
const OPS: &[&str] = &["eq", "ne", "contains", "gt", "lt", "empty", "not_empty"];
/// Objects whose records have a customer (an email "to the customer", a task on the customer).
const WITH_CUSTOMER: &[&str] = &["customer", "invoice", "quote", "sales_order", "delivery_note", "project", "deal"];
const MAX_RULES: i64 = 50;
/// Rules run per company per hour (flood guard).
pub const MAX_RUNS: u32 = 100;
/// Rules in a chain of changes (loop guard beyond "never itself").
pub const MAX_CHAIN: usize = 3;
/// Events waiting per company.
const MAX_QUEUE: i64 = 1000;
/// Records one scheduled run acts on.
const MAX_SCHEDULED: usize = 50;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Cond {
    /// A path in the record (`status`, `totals.due`, `address.country`) or `cf.<key>`.
    pub field: String,
    pub op: String,
    pub value: Option<Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Action {
    /// One of `ACTIONS`.
    pub kind: String,
    /// Email: "customer" or "members".
    pub to: Option<String>,
    /// Email and notify: member user ids.
    pub members: Vec<Uuid>,
    pub subject: Option<String>,
    /// Email body, notice, task title; `{field}` placeholders (`{number}`, `{cf.key}`, `{company}`).
    pub text: Option<String>,
    /// set_field, add_tag, assign_owner: a custom field key (set_field on a deal also "stage").
    pub field: Option<String>,
    pub value: Option<Value>,
    /// assign_owner: the new owner; task: the assignee (default: the rule's saver).
    pub member: Option<Uuid>,
    /// task: due in this many days.
    pub days: Option<u32>,
    /// webhook: an endpoint of Settings → Webhooks.
    pub endpoint: Option<Uuid>,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RuleDef {
    pub name: String,
    #[serde(default = "yes")]
    pub active: bool,
    pub object: String,
    pub event: String,
    /// field_changed: the custom field (none: any).
    pub field: Option<String>,
    /// overdue: days past the due date.
    pub days: Option<u32>,
    /// weekly: 1 Monday … 7 Sunday.
    pub weekday: Option<u8>,
    /// All must hold.
    pub conditions: Vec<Cond>,
    pub actions: Vec<Action>,
}

pub struct Rule {
    pub id: Uuid,
    pub created_by: Option<Uuid>,
    pub next_run: Option<Date>,
    pub def: RuleDef,
    pub updated_at: time::OffsetDateTime,
}

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "automation_rules.data",
        aad: "automation_rules",
        select: "SELECT id, data FROM automation_rules WHERE company_id = $1",
        update: "UPDATE automation_rules SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "automation_notices.data",
        aad: "automation_notices",
        select: "SELECT id, data FROM automation_notices WHERE company_id = $1",
        update: "UPDATE automation_notices SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Conditions and templates (pure)
// ---------------------------------------------------------------------------

/// The value at a condition path: `cf.<key>` is a custom field, anything else a dotted path.
pub fn lookup<'a>(rec: &'a Value, path: &str) -> &'a Value {
    let path = path.strip_prefix("cf.").map_or(path.to_string(), |k| format!("custom_fields.{k}"));
    path.split('.').fold(rec, |v, k| v.get(k).unwrap_or(&Value::Null))
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn num(v: &str) -> Option<Decimal> {
    v.trim().parse().ok()
}

fn blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// Whether one condition holds. Numbers compare as decimals, other values as text (dates as
/// `YYYY-MM-DD` sort right), case-insensitively; a list (multi-choice) holds when one item does.
pub fn holds(rec: &Value, c: &Cond) -> bool {
    let actual = lookup(rec, &c.field);
    let want = c.value.as_ref().map(as_text).unwrap_or_default();
    match c.op.as_str() {
        "empty" => blank(actual),
        "not_empty" => !blank(actual),
        "ne" => !holds(rec, &Cond { op: "eq".into(), ..c.clone() }),
        _ => {
            let items: Vec<String> = match actual {
                Value::Array(a) => a.iter().map(as_text).collect(),
                Value::Null => return false,
                v => vec![as_text(v)],
            };
            items.iter().any(|a| {
                let (al, wl) = (a.to_lowercase(), want.to_lowercase());
                match (c.op.as_str(), num(a), num(&want)) {
                    ("eq", Some(x), Some(y)) => x == y,
                    ("eq", ..) => al == wl,
                    ("contains", ..) => al.contains(&wl),
                    ("gt", Some(x), Some(y)) => x > y,
                    ("lt", Some(x), Some(y)) => x < y,
                    ("gt", ..) => al > wl,
                    ("lt", ..) => al < wl,
                    _ => false,
                }
            })
        }
    }
}

pub fn matches(rec: &Value, conds: &[Cond]) -> bool {
    conds.iter().all(|c| holds(rec, c))
}

/// Fills `{path}` placeholders from the record (`{cf.key}` custom fields, `{company}` the company's
/// name); unknown ones become empty, `{{` and `}}` are literal braces.
pub fn render(template: &str, rec: &Value, company: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        match (tail.starts_with('{'), tail.find('}')) {
            (true, Some(end))
                if end <= 61 && tail[1..end].chars().all(|c| c.is_ascii_alphanumeric() || "._".contains(c)) =>
            {
                let key = &tail[1..end];
                let v = if key == "company" { json!(company) } else { lookup(rec, key).clone() };
                out.push_str(&cf::text(&v));
                rest = &tail[end + 1..];
            }
            _ => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn valid_path(p: &str) -> bool {
    p.len() <= 80
        && p.split('.')
            .all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
}

/// The day a scheduled rule next runs, from `today` (included).
pub fn next_day(def: &RuleDef, today: Date) -> Option<Date> {
    match def.event.as_str() {
        "weekly" => {
            let want = def.weekday.unwrap_or(1) as i64;
            let now = today.weekday().number_from_monday() as i64;
            Some(today + Duration::days((want - now).rem_euclid(7)))
        }
        e if SCHEDULED.contains(&e) => Some(today),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Checking a definition
// ---------------------------------------------------------------------------

/// Areas a condition event reads beyond its object's: an item's stock levels and batches are inventory's.
fn event_areas(event: &str) -> &'static [Area] {
    if matches!(event, "below_reorder" | "batch_expiring") { &[Area::Inventory] } else { &[] }
}

/// Members who may receive a record of this object: current members (not employees or cashiers) with key
/// access whose role and access reach it (its area, the areas it shows and those `event` reads) and, given
/// `record` and the context of this run, that record (a file's folder: `custom_fields::visible`). Returns
/// (user id, email).
pub(crate) async fn audience(
    st: &AppState,
    company: Uuid,
    o: &Object,
    event: &str,
    ids: &[Uuid],
    record: Option<(&CompanyCtx, Uuid)>,
) -> AppResult<Vec<(Uuid, String)>> {
    let rows = sqlx::query(
        "SELECT m.user_id, m.role, m.access::text AS access, u.email, u.name FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 \
         AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.user_id = ANY($2) AND m.wrapped_dek IS NOT NULL",
    )
    .bind(company)
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let Some(role) = Role::parse(r.get("role")) else { continue };
        let Ok(limits) = crate::access::limits(role, r.get("access")) else { continue };
        let (limits, totals) = crate::access::split(role, limits);
        let levels = crate::access::effective(role, &limits);
        let sees = |a: &Area| levels.get(a).copied().unwrap_or(Level::None) >= Level::View;
        if role < o.read_role || !sees(&o.area) || !o.also.iter().chain(event_areas(event)).all(sees) {
            continue;
        }
        let (user, email): (Uuid, String) = (r.get("user_id"), r.get("email"));
        if let Some((run, id)) = record {
            let member = as_member(run, user, email.clone(), r.get("name"), role, limits, totals);
            if !cf::visible(st, &member, o, id, false).await? {
                continue;
            }
        }
        out.push((user, email));
    }
    Ok(out)
}

/// The context of `user` (their role and access) with this run's company key: what they may see.
fn as_member(
    run: &CompanyCtx,
    user: Uuid,
    email: String,
    name: String,
    role: Role,
    limits: crate::access::Limits,
    payroll_totals: bool,
) -> CompanyCtx {
    let auth = Auth(Arc::new(Session {
        user_id: user,
        email,
        name,
        public_key: [0; 32],
        secret: zeroize::Zeroizing::new([0; 32]),
        id_hash: Vec::new(),
        ip: "automation".into(),
        token: None,
        mfa: true,
        keys: Default::default(),
    }));
    CompanyCtx { role, limits, payroll_totals, auth, ..run.clone() }
}

async fn is_member(st: &AppState, company: Uuid, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM memberships WHERE company_id = $1 AND user_id = $2 \
         AND role NOT IN ('employee', 'cashier'))",
    )
    .bind(company)
    .bind(user)
    .fetch_one(&st.db)
    .await?)
}

/// Checks a definition, and that the member saving it reaches what it reads and changes. `old`: the rule an edit changes.
pub async fn check(st: &AppState, ctx: &CompanyCtx, d: &mut RuleDef, old: Option<&RuleDef>) -> AppResult<()> {
    // Kept for the same purpose only: who was told by a notice is chosen anew to be given a task.
    let held = |kind: &str| -> Vec<Uuid> {
        let had = old.iter().flat_map(|o| o.actions.iter()).filter(|a| a.kind == kind);
        had.flat_map(|a| a.members.iter().copied().chain(a.member).chain(a.endpoint)).collect()
    };
    let mut e = Errors::default();
    d.name = d.name.trim().to_string();
    e.text("name", &d.name, 1, 100);
    let Some(o) = cf::object_of(&d.object) else {
        e.add("object", "invalid");
        return e.finish();
    };
    if cf::allowed(ctx, o, false).is_err() || !event_areas(&d.event).iter().all(|a| ctx.reaches(*a, false)) {
        return Err(crate::access::restricted());
    }
    let events = EVENTS.iter().find(|(k, _)| *k == d.object).map_or(&[][..], |(_, e)| *e);
    if !events.contains(&d.event.as_str()) {
        e.add("event", "invalid");
    }
    let defs = cf::load(st, ctx).await?;
    let field_def = |k: &str| defs.field(o.record, k);
    d.field = d.field.take().filter(|_| d.event == "field_changed");
    if d.field.as_deref().is_some_and(|k| field_def(k).is_none()) {
        e.add("field", "invalid");
    }
    // overdue: days past the due date; invoice_due: days before the VAT invoice deadline (at most its 14); maturing:
    // days before a cheque's date (at most 90).
    let with_days = ["overdue", "invoice_due", "maturing"];
    d.days = d.days.filter(|_| with_days.contains(&d.event.as_str()));
    let range = match d.event.as_str() {
        "invoice_due" => 0..=orders::INVOICE_DAYS as u32,
        "maturing" => 0..=90,
        _ => 1..=365,
    };
    if with_days.contains(&d.event.as_str()) && !d.days.is_some_and(|n| range.contains(&n)) {
        e.add("days", "out_of_range");
    }
    d.weekday = d.weekday.filter(|_| d.event == "weekly");
    if d.event == "weekly" && !d.weekday.is_some_and(|n| (1..=7).contains(&n)) {
        e.add("weekday", "out_of_range");
    }
    if d.conditions.len() > 10 {
        e.add("conditions", "too_many");
    }
    for (i, c) in d.conditions.iter_mut().enumerate() {
        c.field = c.field.trim().to_string();
        let custom = c.field.strip_prefix("cf.");
        if !valid_path(&c.field) || custom.is_some_and(|k| field_def(k).is_none()) {
            e.add(format!("conditions.{i}.field"), "invalid");
        }
        if !OPS.contains(&c.op.as_str()) {
            e.add(format!("conditions.{i}.op"), "invalid");
        }
        if ["empty", "not_empty"].contains(&c.op.as_str()) {
            c.value = None;
        } else if c.value.as_ref().is_none_or(blank)
            || c.value.as_ref().is_some_and(|v| as_text(v).chars().count() > 200)
        {
            e.add(format!("conditions.{i}.value"), "required");
        }
    }
    if d.actions.is_empty() || d.actions.len() > 10 {
        e.add("actions", if d.actions.is_empty() { "required" } else { "too_many" });
    }
    // What the actions need beyond reading the record: (area, write).
    let mut needs = BTreeSet::new();
    for (i, a) in d.actions.iter_mut().enumerate() {
        let p = format!("actions.{i}.");
        let text = |e: &mut Errors, a: &Action, max: usize| {
            let t = a.text.as_deref().map(str::trim).unwrap_or_default();
            if t.is_empty() || t.chars().count() > max {
                e.add(format!("{p}text"), if t.is_empty() { "required" } else { "too_long" });
            }
        };
        a.members.sort();
        a.members.dedup();
        let held = held(&a.kind);
        let new_refs = |id: Option<Uuid>| crate::validate::new_refs(id, held.iter().copied());
        let members_needed = match a.kind.as_str() {
            "email" => {
                match a.to.as_deref() {
                    Some("customer") if WITH_CUSTOMER.contains(&d.object.as_str()) => {
                        needs.insert((Area::Sales, false));
                    }
                    Some("members") => {}
                    _ => e.add(format!("{p}to"), "invalid"),
                }
                let s = a.subject.as_deref().map(str::trim).unwrap_or_default();
                if s.is_empty() || s.chars().count() > 200 {
                    e.add(format!("{p}subject"), if s.is_empty() { "required" } else { "too_long" });
                }
                text(&mut e, a, 5000);
                a.to.as_deref() == Some("members")
            }
            "notify" => {
                text(&mut e, a, 500);
                true
            }
            "task" => {
                text(&mut e, a, 300);
                needs.insert((Area::Crm, true));
                if a.days.is_some_and(|n| n > 365) {
                    e.add(format!("{p}days"), "out_of_range");
                }
                for m in new_refs(a.member) {
                    if audience(st, ctx.id, o, &d.event, &[m], None).await?.is_empty() {
                        e.add(format!("{p}member"), "invalid");
                    }
                }
                false
            }
            "set_field" | "add_tag" | "assign_owner" => {
                needs.insert((o.area, true));
                let key = a.field.clone().unwrap_or_default();
                let f = field_def(&key);
                let ok = match a.kind.as_str() {
                    "set_field" if d.object == "deal" && key == "stage" => {
                        a.value.as_ref().is_some_and(|v| v.is_string())
                    }
                    "set_field" => f.is_some_and(|f| a.value.as_ref().is_none_or(|v| cf::clean(f, v).is_ok())),
                    "add_tag" => f.is_some_and(|f| {
                        f.kind == "multi_choice" && a.value.as_ref().is_some_and(|v| f.options.contains(&as_text(v)))
                    }),
                    _ => {
                        let target_ok = if d.object == "deal" {
                            a.field.is_none()
                        } else {
                            f.is_some_and(|f| f.link.as_deref() == Some("member"))
                        };
                        let member_ok = match a.member {
                            Some(m) => new_refs(Some(m)).is_empty() || is_member(st, ctx.id, m).await?,
                            None => false,
                        };
                        if !member_ok {
                            e.add(format!("{p}member"), "invalid");
                        }
                        target_ok
                    }
                };
                if !ok {
                    e.add(format!("{p}field"), "invalid");
                }
                false
            }
            "webhook" => {
                needs.insert((Area::Settings, true));
                let live: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM webhook_endpoints WHERE id = $1 AND company_id = $2 AND token_id IS NULL)",
                )
                .bind(a.endpoint)
                .bind(ctx.id)
                .fetch_one(&st.db)
                .await?;
                if !live && (a.endpoint.is_none() || !new_refs(a.endpoint).is_empty()) {
                    e.add(format!("{p}endpoint"), "invalid");
                }
                false
            }
            _ => {
                e.add(format!("{p}kind"), "invalid");
                false
            }
        };
        if members_needed {
            let added = crate::validate::new_refs(a.members.iter().copied(), held.iter().copied());
            let reach = audience(st, ctx.id, o, &d.event, &added, None).await?;
            if a.members.is_empty() || a.members.len() > 20 || reach.len() != added.len() {
                e.add(format!("{p}members"), if a.members.is_empty() { "required" } else { "invalid" });
            }
        } else {
            a.members.clear();
        }
    }
    e.finish()?;
    for (area, write) in needs {
        ctx.need(area, write)?;
    }
    if d.actions.iter().any(|a| ["set_field", "add_tag", "assign_owner"].contains(&a.kind.as_str())) {
        cf::allowed(ctx, o, true)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Queue
// ---------------------------------------------------------------------------

/// Queues `event` on a record for the rules listening to it (best effort, after the change committed, like
/// `audit`). `fields`: custom fields that changed (an `updated` with some also queues `field_changed`);
/// `chain`: the rules whose actions made the change.
pub async fn emit(
    st: &AppState,
    company: Uuid,
    object: &str,
    id: Uuid,
    event: &str,
    fields: &[String],
    chain: &[Uuid],
) {
    if let Err(e) = queue(&st.db, company, object, id, event, fields, chain).await {
        tracing::warn!("automation event {object}.{event} not queued: {e:?}");
    }
}

async fn queue(
    db: impl sqlx::PgExecutor<'_>,
    company: Uuid,
    object: &str,
    id: Uuid,
    event: &str,
    fields: &[String],
    chain: &[Uuid],
) -> AppResult<()> {
    if chain.len() >= MAX_CHAIN {
        return Ok(());
    }
    let mut events = vec![event.to_string()];
    if event == "updated" && !fields.is_empty() {
        events.push("field_changed".into());
    }
    sqlx::query(
        "INSERT INTO automation_events (id, company_id, object, record_id, event, fields, chain) \
         SELECT gen_random_uuid(), $1, $2, $3, e, $5, $6 FROM unnest($4::text[]) AS e \
         WHERE EXISTS (SELECT 1 FROM automation_rules r WHERE r.company_id = $1 AND r.active AND r.object = $2 AND r.event = e) \
           AND (SELECT count(*) FROM automation_events q WHERE q.company_id = $1) < $7",
    )
    .bind(company)
    .bind(object)
    .bind(id)
    .bind(&events)
    .bind(fields)
    .bind(chain)
    .bind(MAX_QUEUE)
    .execute(db)
    .await?;
    Ok(())
}

/// The webhook events that are also rule events.
pub(crate) async fn on_webhook_event(
    tx: &mut sqlx::PgConnection,
    company: Uuid,
    kind: &str,
    data: &Value,
) -> AppResult<()> {
    let Some(id) = data["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else { return Ok(()) };
    let (object, event) = match kind {
        "invoice.issued" | "credit_note.issued" => ("invoice", "issued"),
        "invoice.paid" => ("invoice", "paid"),
        "quote.created" => ("quote", "created"),
        "quote.converted" => ("quote", "converted"),
        "expense.created" => ("expense", "created"),
        "expense.approved" => ("expense", "approved"),
        "customer.created" => ("customer", "created"),
        "purchase_order.sent" => ("purchase_order", "sent"),
        _ => return Ok(()),
    };
    queue(&mut *tx, company, object, id, event, &[], &[]).await?;
    if kind == "expense.created" && data["status"] == "pending" {
        queue(tx, company, object, id, "submitted", &[], &[]).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

async fn load_rules(st: &AppState, ctx: &CompanyCtx, only_active: bool) -> AppResult<Vec<Rule>> {
    let rows = sqlx::query(
        "SELECT id, created_by, next_run, data, updated_at FROM automation_rules WHERE company_id = $1 AND (active OR NOT $2) \
         ORDER BY created_at",
    )
    .bind(ctx.id)
    .bind(only_active)
    .fetch_all(&st.db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Rule {
                id,
                created_by: r.get("created_by"),
                next_run: r.get("next_run"),
                def: open_doc(&ctx.dek, "automation_rules", id, &r.get::<Vec<u8>, _>("data"))?,
                updated_at: r.get("updated_at"),
            })
        })
        .collect()
}

/// The context a rule acts in: the company key of this run, the role and access of its saver.
async fn authority(st: &AppState, visitor: &CompanyCtx, rule: &Rule) -> AppResult<Result<CompanyCtx, &'static str>> {
    let Some(user) = rule.created_by else { return Ok(Err("no_owner")) };
    // A membership past its end date is gone already, whether or not housekeeping has deleted it (B161).
    let Some(r) = sqlx::query(
        "SELECT m.role, m.access::text AS access, m.wrapped_dek IS NOT NULL AS has_key, m.auditor, u.email, u.name \
         FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1 AND m.user_id = $2 \
         AND (m.valid_until IS NULL OR m.valid_until > now())",
    )
    .bind(visitor.id)
    .bind(user)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(Err("owner_gone"));
    };
    let role = Role::parse(r.get("role")).ok_or_else(|| AppError::internal("unknown role"))?;
    // An auditor changes nothing, not even through a rule they saved before becoming one.
    if role < Role::Accountant || !r.get::<bool, _>("has_key") || r.get::<bool, _>("auditor") {
        return Ok(Err("owner_access"));
    }
    let (limits, payroll_totals) = crate::access::split(role, crate::access::limits(role, r.get("access"))?);
    Ok(Ok(as_member(visitor, user, r.get("email"), r.get("name"), role, limits, payroll_totals)))
}

async fn log(
    st: &AppState,
    company: Uuid,
    rule: Uuid,
    record: Option<Uuid>,
    trigger: &str,
    outcome: (&str, Option<&str>, i32),
) {
    let res = sqlx::query(
        "INSERT INTO automation_runs (id, company_id, rule_id, record_id, trigger, status, error, actions) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(company)
    .bind(rule)
    .bind(record)
    .bind(trigger)
    .bind(outcome.0)
    .bind(outcome.1)
    .bind(outcome.2)
    .execute(&st.db)
    .await;
    if let Err(e) = res {
        tracing::warn!("automation run of {rule} not logged: {e}");
    }
}

#[derive(Default)]
struct Tally {
    ran: u32,
    failed: u32,
    skipped: u32,
}

/// A record's last run of a rule by one event: when, whether it went through, how many of its actions were done by then.
#[derive(Clone, Copy)]
struct Last {
    created_at: time::OffsetDateTime,
    ok: bool,
    actions: i32,
}

impl Last {
    /// The actions still to do of a run that stopped on the way start here; `None`: nothing is left of it.
    /// shortcut: actions are known by their place; one put in before those done is taken for done. Log each action when
    /// rules are edited between a failed run and the next day's.
    fn resume(&self, actions: usize) -> Option<usize> {
        let done = usize::try_from(self.actions).unwrap_or(0);
        (!self.ok && done < actions).then_some(done)
    }
}

/// The conditions a run that goes on at action `start` still has to meet: not those on a field its own actions set before.
fn asked(def: &RuleDef, start: usize) -> Vec<Cond> {
    let own = |field: &str| {
        def.actions[..start].iter().any(|a| match (a.kind.as_str(), a.field.as_deref()) {
            ("set_field", Some("stage")) if def.object == "deal" => {
                ["stage", "closed_at"].contains(&field) || field.starts_with("history")
            }
            ("assign_owner", None) => field == "owner_id",
            ("set_field" | "add_tag" | "assign_owner", Some(key)) => {
                [format!("cf.{key}"), format!("custom_fields.{key}")].iter().any(|own| own == field)
            }
            _ => false,
        })
    };
    def.conditions.iter().filter(|c| !own(&c.field)).cloned().collect()
}

/// Runs one rule on one record (its id, from a scheduled scan its JSON already loaded, and the first action to do):
/// guards, the saver's authority, conditions, then each action in order (the first failure stops the rest). Logged
/// unless the conditions did not hold.
async fn run(
    st: &AppState,
    visitor: &CompanyCtx,
    rule: &Rule,
    (record, known, start): (Uuid, Option<&Value>, usize),
    trigger: &str,
    chain: &[Uuid],
    tally: &mut Tally,
) -> AppResult<()> {
    let skip = |code| ("skipped", Some(code), 0);
    if chain.contains(&rule.id) {
        tally.skipped += 1;
        log(st, visitor.id, rule.id, Some(record), trigger, skip("loop")).await;
        return Ok(());
    }
    let Some(o) = cf::object_of(&rule.def.object) else { return Ok(()) };
    let actor = match authority(st, visitor, rule).await? {
        Ok(a)
            if cf::allowed(&a, o, false).is_ok()
                && event_areas(&rule.def.event).iter().all(|x| a.reaches(*x, false)) =>
        {
            Ok(a)
        }
        Ok(_) => Err("owner_access"),
        Err(code) => Err(code),
    };
    let actor = match actor {
        Ok(a) => a,
        Err(code) => {
            tally.skipped += 1;
            log(st, visitor.id, rule.id, Some(record), trigger, skip(code)).await;
            return Ok(());
        }
    };
    let rec = match known {
        // A file found by a scheduled scan: its folder must be the saver's to see too.
        Some(r) if cf::visible(st, &actor, o, record, false).await? => r.clone(),
        Some(_) => return Ok(()),
        None => match cf::record_json(st, &actor, o, record).await {
            Ok(r) => r,
            Err(_) => return Ok(()), // deleted meanwhile, or out of the saver's sight
        },
    };
    if !matches(&rec, &asked(&rule.def, start)) {
        return Ok(());
    }
    if st.guard.hit(&format!("automation-runs:{}", visitor.id), MAX_RUNS, 3600).await.is_err() {
        tally.skipped += 1;
        log(st, visitor.id, rule.id, Some(record), trigger, skip("rate_limited")).await;
        return Ok(());
    }
    let mut chain = chain.to_vec();
    chain.push(rule.id);
    let (mut done, mut error) = (start as i32, None);
    for a in rule.def.actions.iter().skip(start) {
        match act(st, &actor, rule, o, &rec, a, &chain).await {
            Ok(()) => done += 1,
            // Some have the letter: done, never sent to them again, and the log says that others did not get it.
            Err(PARTLY_SENT) => (done, error) = (done + 1, Some(PARTLY_SENT)),
            Err(code) => {
                error = Some(code);
                break;
            }
        }
    }
    if error.is_some() {
        tally.failed += 1;
    } else {
        tally.ran += 1;
    }
    log(st, visitor.id, rule.id, Some(record), trigger, (if error.is_some() { "failed" } else { "ok" }, error, done))
        .await;
    Ok(())
}

/// The records a condition event holds for now: items at or below a reorder point (inventory's reorder
/// suggestions) or with a batch expiring within the warning window, employees with a document expiring
/// within the largest reminder stage. Empty for the other events.
async fn due_now(st: &AppState, ctx: &CompanyCtx, event: &str) -> AppResult<BTreeSet<Uuid>> {
    Ok(match event {
        "below_reorder" => crate::inventory::reorder_list(st, ctx).await?.iter().map(|s| s.item_id).collect(),
        "batch_expiring" => crate::lots::expiring_items(st, ctx).await?.into_iter().collect(),
        "document_expiring" => crate::people::expiring_employees(st, ctx).await?,
        "expiring" => crate::files::expiring_files(st, ctx).await?,
        _ => BTreeSet::new(),
    })
}

/// Whether a time-based event holds for a record (`due`: from `due_now`).
fn applies(def: &RuleDef, event: &str, r: &Value, due: &BTreeSet<Uuid>) -> bool {
    match event {
        "overdue" => r["days_overdue"].as_i64().unwrap_or(0) >= i64::from(def.days.unwrap_or(1)),
        // A delivery's VAT invoice deadline (Decree-Law Art. 67(1)) is `days` or fewer away, or passed.
        "invoice_due" => r["days_to_deadline"].as_i64().is_some_and(|d| d <= i64::from(def.days.unwrap_or(0))),
        // A cheque still held or outstanding `days` or fewer before its date (or past it).
        "maturing" => {
            ["in_hand", "issued"].contains(&r["status"].as_str().unwrap_or_default())
                && r["cheque_date"]
                    .as_str()
                    .and_then(crate::validate::parse_date)
                    .is_some_and(|d| (d - crate::invoices::today()).whole_days() <= i64::from(def.days.unwrap_or(7)))
        }
        _ => due.contains(&record_id(r)),
    }
}

fn customer_of(o: &Object, rec: &Value) -> Option<Uuid> {
    let key = if o.key == "customer" { "id" } else { "customer_id" };
    rec[key].as_str().and_then(|s| s.parse().ok())
}

fn record_id(rec: &Value) -> Uuid {
    rec["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or_default()
}

/// An email that reached some of its addresses.
const PARTLY_SENT: &str = "partly_sent";

/// One action, as `actor` (the rule's saver). Errors are short codes for the run log.
async fn act(
    st: &AppState,
    actor: &CompanyCtx,
    rule: &Rule,
    o: &Object,
    rec: &Value,
    a: &Action,
    chain: &[Uuid],
) -> Result<(), &'static str> {
    let id = record_id(rec);
    let text = a.text.as_deref().unwrap_or_default();
    let company = || async { actor.profile(&st.db).await.map_err(|_| "failed") };
    match a.kind.as_str() {
        "email" => {
            let profile = company().await?;
            let name = profile.display_name().to_string();
            let to: Vec<String> = if a.to.as_deref() == Some("customer") {
                actor.need(Area::Sales, false).map_err(|_| "access")?;
                let c = customer_of(o, rec).ok_or("no_customer")?;
                let c = crate::customers::load(&st.db, actor, c).await.map_err(|_| "no_customer")?;
                vec![c.data.email.ok_or("no_email")?]
            } else {
                audience(st, actor.id, o, &rule.def.event, &a.members, Some((actor, id)))
                    .await
                    .map_err(|_| "failed")?
                    .into_iter()
                    .map(|(_, e)| e)
                    .collect()
            };
            if to.is_empty() {
                return Err("no_recipients");
            }
            let mailer = crate::smtp::mailer(st, actor).await.map_err(|_| "email_off")?.ok_or("email_off")?;
            let (all, mut sent, mut problem) = (to.len(), 0, None);
            for address in to {
                if st.guard.hit(&format!("automation-email:{}", actor.id), 200, 3600).await.is_err() {
                    problem = Some("rate_limited");
                    break;
                }
                let message = Outgoing {
                    to: vec![address],
                    cc: Vec::new(),
                    reply_to: profile.email.clone(),
                    from_name: Some(name.clone()),
                    subject: render(a.subject.as_deref().unwrap_or_default(), rec, &name),
                    body: render(text, rec, &name),
                    attachments: Vec::new(),
                };
                match mailer.send_full(&message).await {
                    Ok(_) => sent += 1,
                    // One refused address leaves the others their letter; two in a row are a server that is not there.
                    Err(_) if sent == 0 && problem.is_some() => break,
                    Err(_) => problem = Some("send_failed"),
                }
            }
            match problem {
                Some(code) if sent == 0 => Err(code),
                _ if sent < all => Err(PARTLY_SENT),
                _ => Ok(()),
            }
        }
        "notify" => {
            let name = company().await?.display_name().to_string();
            let line = render(text, rec, &name);
            let to = audience(st, actor.id, o, &rule.def.event, &a.members, Some((actor, id)))
                .await
                .map_err(|_| "failed")?;
            if to.is_empty() {
                return Err("no_recipients");
            }
            let mut tx = actor.begin(&st.db).await.map_err(|_| "failed")?;
            for (user, _) in to {
                let nid = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO automation_notices (id, company_id, user_id, rule_id, object, record_id, data) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(nid)
                .bind(actor.id)
                .bind(user)
                .bind(rule.id)
                .bind(o.key)
                .bind(id)
                .bind(seal_doc(&actor.dek, "automation_notices", nid, &json!({ "text": line })))
                .execute(&mut *tx)
                .await
                .map_err(|_| "failed")?;
            }
            tx.commit().await.map_err(|_| "failed")
        }
        "task" => {
            actor.need(Area::Crm, true).map_err(|_| "access")?;
            let name = company().await?.display_name().to_string();
            let due = crate::invoices::today() + Duration::days(i64::from(a.days.unwrap_or(0)));
            // As a notice: only somebody who may read the record it speaks of.
            let assignee = a.member.or(rule.created_by).ok_or("no_recipients")?;
            let reach = audience(st, actor.id, o, &rule.def.event, &[assignee], Some((actor, id))).await;
            if reach.map_err(|_| "failed")?.is_empty() {
                return Err("no_recipients");
            }
            let req = crate::crm::TaskIn {
                title: render(text, rec, &name).chars().take(300).collect(),
                due_date: Some(due.to_string()),
                assignee_id: Some(assignee),
                customer_id: customer_of(o, rec),
                deal_id: (o.key == "deal").then_some(id),
                about: Some(crate::crm::About { object: o.key.into(), record: id }),
                ..Default::default()
            };
            crate::crm::insert_task(st, actor, req).await.map(|_| ()).map_err(|_| "task_failed")
        }
        "set_field" if o.key == "deal" && a.field.as_deref() == Some("stage") => {
            actor.need(Area::Crm, true).map_err(|_| "access")?;
            let stage = a.value.as_ref().and_then(Value::as_str).unwrap_or_default();
            crate::crm::set_stage_by(st, actor, id, stage, chain).await.map(|_| ()).map_err(|_| "invalid_value")
        }
        "set_field" | "add_tag" | "assign_owner" => {
            let key = a.field.clone().unwrap_or_default();
            let mut patch = Map::new();
            let mut owner = None;
            match a.kind.as_str() {
                "set_field" => {
                    patch.insert(key, a.value.clone().unwrap_or(Value::Null));
                }
                "add_tag" => {
                    patch.insert(key, a.value.clone().unwrap_or_default());
                }
                _ if o.key == "deal" => {
                    // A member who left since the rule was saved owns no deal.
                    let m = a.member.ok_or("invalid_value")?;
                    if !is_member(st, actor.id, m).await.map_err(|_| "failed")? {
                        return Err("invalid_value");
                    }
                    owner = Some(m);
                }
                _ => {
                    patch.insert(key, json!(a.member));
                }
            }
            let add = a.kind == "add_tag";
            cf::set_values(st, actor, o, id, &patch, add, owner, chain).await.map(|_| ()).map_err(|e| match e {
                AppError::Validation(_) => "invalid_value",
                AppError::Api { code: "area_restricted" | "forbidden", .. } => "access",
                _ => "failed",
            })
        }
        "webhook" => {
            if actor.role < Role::Admin || !actor.reaches(Area::Settings, true) {
                return Err("access");
            }
            let data = json!({ "object": o.key, "id": id, "number": rec["number"], "status": rec["status"], "rule_id": rule.id });
            let endpoint = a.endpoint.unwrap_or_default();
            if crate::webhooks::emit_to(st, actor.id, endpoint, "automation.rule", data).await {
                Ok(())
            } else {
                Err("endpoint_off")
            }
        }
        _ => Err("invalid_action"),
    }
}

/// Queued events, then due scheduled rules (called by `registry::automate`). Answers counts only.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let rules = load_rules(st, ctx, true).await?;
    let mut tally = Tally::default();
    // Claimed by deletion, so two visits never run one event twice; a crash loses at most this batch.
    let events = sqlx::query(
        "DELETE FROM automation_events WHERE id IN (SELECT id FROM automation_events WHERE company_id = $1 \
         ORDER BY created_at LIMIT 100 FOR UPDATE SKIP LOCKED) \
         RETURNING object, record_id, event, fields, chain, created_at",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    let mut events: Vec<_> = events.iter().collect();
    events.sort_by_key(|r| r.get::<time::OffsetDateTime, _>("created_at"));
    for ev in events {
        let (object, event): (String, String) = (ev.get("object"), ev.get("event"));
        let fields: Vec<String> = ev.get("fields");
        let chain: Vec<Uuid> = ev.get("chain");
        for rule in rules.iter().filter(|r| r.def.object == object && r.def.event == event) {
            if event == "field_changed" && rule.def.field.as_ref().is_some_and(|f| !fields.contains(f)) {
                continue;
            }
            run(st, ctx, rule, (ev.get("record_id"), None, 0), &event, &chain, &mut tally).await?;
        }
    }
    let today = crate::invoices::today();
    let mut cache: HashMap<&str, Vec<Value>> = HashMap::new();
    for rule in
        rules.iter().filter(|r| SCHEDULED.contains(&r.def.event.as_str()) && r.next_run.is_some_and(|d| d <= today))
    {
        // Claimed by moving the day on, so two visits never run it twice the same day.
        // The next scheduled day after today (a weekly rule run late keeps its weekday).
        let next = today + Duration::days(1);
        let claimed = sqlx::query(
            "UPDATE automation_rules SET next_run = $3 WHERE id = $1 AND company_id = $2 AND next_run <= $4 \
             AND active AND event = $5 AND object = $6",
        )
        .bind(rule.id)
        .bind(ctx.id)
        .bind(next_day(&rule.def, next))
        .bind(today)
        .bind(&rule.def.event)
        .bind(&rule.def.object)
        .execute(&st.db)
        .await?;
        if claimed.rows_affected() == 0 {
            continue;
        }
        let Some(o) = cf::object_of(&rule.def.object) else { continue };
        if !cache.contains_key(o.key) {
            cache.insert(o.key, cf::all_json(st, ctx, o).await?);
        }
        let due = due_now(st, ctx, &rule.def.event).await?;
        // A daily visit to an invoice cannot count as its overdue reminder after an edit.
        let last: Vec<(Uuid, time::OffsetDateTime, bool, i32)> = sqlx::query_as(
            "SELECT DISTINCT ON (record_id) record_id, created_at, status = 'ok', actions FROM automation_runs \
             WHERE rule_id = $1 AND trigger = $2 AND status <> 'skipped' AND record_id IS NOT NULL \
             ORDER BY record_id, created_at DESC, id DESC",
        )
        .bind(rule.id)
        .bind(&rule.def.event)
        .fetch_all(&st.db)
        .await?;
        let last: HashMap<Uuid, Last> =
            last.into_iter().map(|(id, created_at, ok, actions)| (id, Last { created_at, ok, actions })).collect();
        // Overdue, invoice due: once per record; the other conditions at most weekly per record. A run that failed is
        // none of these: what it left undone is tried again the next day, a daily or weekly rule's on its next one.
        let week_ago = time::OffsetDateTime::now_utc() - Duration::days(7);
        let once = ONCE.contains(&rule.def.event.as_str());
        let each_day = ["daily", "weekly"].contains(&rule.def.event.as_str());
        let latest = |id: Uuid| last.get(&id).filter(|l| each_day || once || l.created_at > week_ago);
        let resume = |id: Uuid| latest(id).and_then(|l| l.resume(rule.def.actions.len()));
        let done = |id: Uuid| latest(id).is_some() && resume(id).is_none();
        // The action to begin with, for a record that meets the conditions: a daily rule's day starts from the first one.
        let start = |r: &Value| {
            let n = resume(record_id(r)).unwrap_or(0);
            if each_day && matches(r, &rule.def.conditions) {
                return Some(0);
            }
            matches(r, &asked(&rule.def, n)).then_some(n)
        };
        let mut candidates: Vec<(&Value, usize)> = cache[o.key]
            .iter()
            .filter(|r| match rule.def.event.as_str() {
                "daily" | "weekly" => true,
                event => applies(&rule.def, event, r, &due) && !done(record_id(r)),
            })
            .filter_map(|r| start(r).map(|n| (r, n)))
            .collect();
        // Records acted on least recently first (never first): beyond `MAX_SCHEDULED` the rest get their turn.
        candidates.sort_by_key(|(r, _)| last.get(&record_id(r)).map(|l| l.created_at));
        // Files in folders the rule's saver sees, whoever's visit runs it (`run` checks again).
        let actor = authority(st, ctx, rule).await?.ok();
        let mut picked = Vec::new();
        for (r, start) in candidates {
            if picked.len() == MAX_SCHEDULED {
                break;
            }
            if let Some(a) = &actor
                && !cf::visible(st, a, o, record_id(r), false).await?
            {
                continue;
            }
            picked.push((r, start));
        }
        for (r, start) in picked {
            run(st, ctx, rule, (record_id(r), Some(r), start), &rule.def.event, &[], &mut tally).await?;
        }
    }
    if !rules.is_empty() {
        sqlx::query("DELETE FROM automation_runs WHERE company_id = $1 AND created_at < now() - interval '90 days'")
            .bind(ctx.id)
            .execute(&st.db)
            .await?;
    }
    Ok(json!({ "ran": tally.ran, "failed": tally.failed, "skipped": tally.skipped }))
}

// ---------------------------------------------------------------------------
// Bell notices
// ---------------------------------------------------------------------------

/// This member's latest notices from rules, for records of areas they still reach.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT id, rule_id, object, record_id, data, created_at FROM automation_notices \
         WHERE company_id = $1 AND user_id = $2 ORDER BY created_at DESC LIMIT 30",
    )
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let object: String = r.get("object");
        let Some(o) = cf::object_of(&object).filter(|o| cf::allowed(ctx, o, false).is_ok()) else { continue };
        if let Some(rid) = r.get::<Option<Uuid>, _>("record_id")
            && !cf::visible(st, ctx, o, rid, false).await?
        {
            continue;
        }
        let id: Uuid = r.get("id");
        let data: Value = open_doc(&ctx.dek, "automation_notices", id, &r.get::<Vec<u8>, _>("data"))?;
        out.push(json!({ "id": id, "rule_id": r.get::<Option<Uuid>, _>("rule_id"), "object": object,
            "record_id": r.get::<Option<Uuid>, _>("record_id"), "text": data["text"], "at": rfc3339(r.get("created_at")) }));
    }
    Ok(out)
}

async fn dismiss(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM automation_notices WHERE id = $1 AND company_id = $2 AND user_id = $3")
        .bind(id)
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// HTTP (owners and admins)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/automation-rules", get(list).post(create))
        .route("/api/companies/{cid}/automation-rules/test", post(test))
        .route("/api/companies/{cid}/automation-rules/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/notifications/{id}", delete(dismiss))
}

async fn names(st: &AppState, company: Uuid) -> AppResult<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, u.name FROM memberships m JOIN users u ON u.id = m.user_id WHERE m.company_id = $1",
    )
    .bind(company)
    .fetch_all(&st.db)
    .await?;
    Ok(rows.into_iter().collect())
}

fn rule_json(r: &Rule, names: &HashMap<Uuid, String>) -> Value {
    let mut out = json!(r.def);
    out["id"] = json!(r.id);
    out["updated_at"] = json!(crate::rfc3339(r.updated_at));
    out["saved_by"] = json!(r.created_by);
    out["saved_by_name"] = json!(r.created_by.and_then(|u| names.get(&u)));
    out["next_run"] = json!(r.next_run.map(|d| d.to_string()));
    out
}

async fn runs(st: &AppState, company: Uuid, rule: Option<Uuid>, limit: i64) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT id, rule_id, record_id, trigger, status, error, actions, created_at FROM automation_runs \
         WHERE company_id = $1 AND ($2::uuid IS NULL OR rule_id = $2) ORDER BY created_at DESC LIMIT $3",
    )
    .bind(company)
    .bind(rule)
    .bind(limit)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({ "id": r.get::<Uuid, _>("id"), "rule_id": r.get::<Uuid, _>("rule_id"),
                "record_id": r.get::<Option<Uuid>, _>("record_id"), "trigger": r.get::<String, _>("trigger"),
                "status": r.get::<String, _>("status"), "error": r.get::<Option<String>, _>("error"),
                "actions": r.get::<i32, _>("actions"), "at": rfc3339(r.get("created_at")) })
        })
        .collect())
}

/// Every rule, with the company's latest 50 runs.
async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let names = names(&st, ctx.id).await?;
    let rules: Vec<Value> = load_rules(&st, &ctx, false).await?.iter().map(|r| rule_json(r, &names)).collect();
    Ok(Json(json!({ "rules": rules, "runs": runs(&st, ctx.id, None, 50).await? })))
}

async fn one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let names = names(st, ctx.id).await?;
    let rule = load_rules(st, ctx, false).await?.into_iter().find(|r| r.id == id).ok_or_else(AppError::not_found)?;
    let mut out = rule_json(&rule, &names);
    out["runs"] = json!(runs(st, ctx.id, Some(id), 50).await?);
    Ok(out)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(one(&st, &ctx, id).await?))
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut def): Input<RuleDef>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Admin)?;
    check(&st, &ctx, &mut def, None).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM automation_rules WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    if count >= MAX_RULES {
        return Err(AppError::conflict("too_many", "A company has at most 50 automation rules"));
    }
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO automation_rules (id, company_id, created_by, object, event, active, next_run, data) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(&def.object)
    .bind(&def.event)
    .bind(def.active)
    .bind(next_day(&def, crate::invoices::today()))
    .bind(seal_doc(&ctx.dek, "automation_rules", id, &def))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "automation_rule.created", json!({ "rule_id": id })).await;
    Ok((StatusCode::CREATED, Json(one(&st, &ctx, id).await?)))
}

/// Saving makes the saver the member the rule acts as: nobody lends a rule more access than they have.
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut def, seen): Edit<RuleDef>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let old = load_rules(&st, &ctx, false).await?.into_iter().find(|r| r.id == id).ok_or_else(AppError::not_found)?;
    check(&st, &ctx, &mut def, Some(&old.def)).await?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "automation_rules", ctx.id, id, seen).await?;
    let ran: Option<(Option<Date>, String, String)> = sqlx::query_as(
        "SELECT next_run, event, object FROM automation_rules WHERE id = $1 AND company_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((ran, event, object)) = ran else { return Err(AppError::not_found()) };
    // Keep today's claim for an edit that leaves the trigger alone.
    let today = crate::invoices::today();
    let claimed = event == def.event && object == def.object && ran.is_some_and(|d| d > today);
    let from = if claimed { today + Duration::days(1) } else { today };
    sqlx::query(
        "UPDATE automation_rules SET created_by = $3, object = $4, event = $5, active = $6, next_run = $7, data = $8, \
         updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(&def.object)
    .bind(&def.event)
    .bind(def.active)
    .bind(next_day(&def, from))
    .bind(seal_doc(&ctx.dek, "automation_rules", id, &def))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "automation_rule.updated", json!({ "rule_id": id, "active": def.active })).await;
    Ok(Json(one(&st, &ctx, id).await?))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let done = sqlx::query("DELETE FROM automation_rules WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "automation_rule.deleted", json!({ "rule_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TestIn {
    rule: RuleDef,
    record_id: Option<Uuid>,
}

/// Evaluates a rule on one record without acting: each condition with the value found, and what each
/// action would do (texts filled in, recipients counted). Nothing is sent, changed or logged.
async fn test(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<TestIn>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut def = req.rule;
    if def.name.trim().is_empty() {
        def.name = "Test".into();
    }
    // Nobody it names is asked for here: the counts below say who would hear of it, saving checks the new ones.
    let given = def.clone();
    check(&st, &ctx, &mut def, Some(&given)).await?;
    let o = cf::object_of(&def.object).ok_or_else(|| AppError::field("object", "invalid"))?;
    let id = req.record_id.ok_or_else(|| AppError::field("record_id", "required"))?;
    let rec = cf::record_json(&st, &ctx, o, id).await.map_err(|_| AppError::field("record_id", "not_found"))?;
    let conditions: Vec<Value> = def
        .conditions
        .iter()
        .map(|c| json!({ "field": c.field, "op": c.op, "value": c.value, "actual": lookup(&rec, &c.field), "ok": holds(&rec, c) }))
        .collect();
    let when = match def.event.as_str() {
        event if SCHEDULED.contains(&event) && !["daily", "weekly"].contains(&event) => {
            applies(&def, event, &rec, &due_now(&st, &ctx, event).await?)
        }
        _ => true,
    };
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let mut actions = Vec::new();
    for a in &def.actions {
        let recipients = match (a.kind.as_str(), a.to.as_deref()) {
            ("email", Some("customer")) => match customer_of(o, &rec) {
                Some(c) => {
                    crate::customers::load(&st.db, &ctx, c).await.ok().and_then(|c| c.data.email).into_iter().count()
                }
                None => 0,
            },
            ("email" | "notify", _) => audience(&st, ctx.id, o, &def.event, &a.members, Some((&ctx, id))).await?.len(),
            _ => 0,
        };
        actions.push(json!({ "kind": a.kind, "recipients": recipients,
            "subject": a.subject.as_deref().map(|s| render(s, &rec, &company)),
            "text": a.text.as_deref().map(|s| render(s, &rec, &company)), "field": a.field, "value": a.value }));
    }
    let matched = when && matches(&rec, &def.conditions);
    Ok(Json(json!({ "matched": matched, "trigger": when, "conditions": conditions, "actions": actions })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(field: &str, op: &str, value: Value) -> Cond {
        Cond { field: field.into(), op: op.into(), value: Some(value) }
    }

    #[test]
    fn conditions_compare_numbers_text_lists_and_blanks() {
        let rec = json!({ "status": "issued", "totals": { "due": "1050.00" }, "due_date": "2026-11-30",
            "custom_fields": { "tier": "Gold", "tags": ["VIP", "Export"], "vip": true } });
        assert!(holds(&rec, &c("status", "eq", json!("ISSUED"))), "case-insensitive");
        assert!(holds(&rec, &c("totals.due", "gt", json!("999.99"))), "decimal, not text");
        assert!(!holds(&rec, &c("totals.due", "lt", json!(1000))));
        assert!(holds(&rec, &c("totals.due", "eq", json!("1050"))));
        assert!(holds(&rec, &c("due_date", "lt", json!("2026-12-01"))), "dates as text");
        assert!(holds(&rec, &c("cf.tags", "eq", json!("vip"))), "a list holds when one item does");
        assert!(holds(&rec, &c("cf.tags", "ne", json!("Retail"))));
        assert!(holds(&rec, &c("cf.vip", "eq", json!("true"))));
        assert!(holds(&rec, &c("cf.tier", "contains", json!("ol"))));
        assert!(holds(&rec, &Cond { field: "cf.missing".into(), op: "empty".into(), value: None }));
        assert!(!holds(&rec, &c("cf.missing", "eq", json!("x"))));
        assert!(holds(&rec, &c("cf.missing", "ne", json!("x"))));
        assert!(matches(&rec, &[]));
        assert!(!matches(&rec, &[c("status", "eq", json!("issued")), c("cf.tier", "eq", json!("Silver"))]));
    }

    #[test]
    fn templates_fill_fields_and_keep_braces() {
        let rec = json!({ "number": "INV-7", "totals": { "due": "50.00" }, "custom_fields": { "po": "P-1", "tags": ["A", "B"] } });
        assert_eq!(
            render("{company}: {number} due {totals.due} ({cf.po}; {cf.tags}) {nope}{{x}} {bad key}", &rec, "Falcon"),
            "Falcon: INV-7 due 50.00 (P-1; A; B) {x} {bad key}"
        );
        assert_eq!(render("{", &rec, ""), "{");
    }

    #[test]
    fn a_failed_run_goes_on_where_it_stopped() {
        let last = |ok, actions| Last { created_at: time::OffsetDateTime::UNIX_EPOCH, ok, actions };
        assert_eq!(last(false, 0).resume(2), Some(0), "it did nothing: all of it again");
        assert_eq!(last(false, 1).resume(2), Some(1), "the letter went, the task did not: the task only");
        assert_eq!(last(false, 2).resume(2), None, "every action done, one of them for some of its addresses only");
        assert_eq!(last(true, 2).resume(2), None);
    }

    #[test]
    fn a_run_that_began_is_not_stopped_by_what_it_set_itself() {
        let chase = Cond { field: "cf.chase".into(), op: "empty".into(), value: None };
        let def = RuleDef {
            conditions: vec![chase, c("status", "eq", json!("issued"))],
            actions: vec![
                Action { kind: "set_field".into(), field: Some("chase".into()), ..Default::default() },
                Action { kind: "email".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let rec = |status: &str| json!({ "status": status, "custom_fields": { "chase": "started" } });
        assert!(!matches(&rec("issued"), &asked(&def, 0)), "not begun: every condition is asked");
        assert!(matches(&rec("issued"), &asked(&def, 1)), "its own first action filled the field");
        assert!(!matches(&rec("cancelled"), &asked(&def, 1)), "what somebody else changed still counts");
    }

    #[test]
    fn schedules_find_their_day() {
        let monday = Date::from_calendar_date(2026, time::Month::December, 14).unwrap();
        let d = |event: &str, weekday| RuleDef { event: event.into(), weekday, ..Default::default() };
        assert_eq!(next_day(&d("weekly", Some(1)), monday), Some(monday));
        assert_eq!(next_day(&d("weekly", Some(3)), monday), Some(monday + Duration::days(2)));
        assert_eq!(next_day(&d("weekly", Some(7)), monday + Duration::days(1)), Some(monday + Duration::days(6)));
        assert_eq!(next_day(&d("overdue", None), monday), Some(monday));
        assert_eq!(next_day(&d("created", None), monday), None);
        assert!(valid_path("totals.due") && valid_path("cf.po_ref") && !valid_path("a..b") && !valid_path("A"));
    }
}
