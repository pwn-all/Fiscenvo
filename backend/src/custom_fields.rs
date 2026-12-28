//! Custom fields (docs/CUSTOMIZATION.md): extra fields an owner or admin defines for customers, items, sales
//! documents (invoices, credit notes, quotes, sales orders), delivery notes, purchases (expenses, purchase
//! orders), supplier profiles, projects, deals, employees (in Payroll and in People) and files.
//!
//! - **Definitions** are a company setting, sealed in `custom_fields` (one document per company).
//! - **Values** live in each record's own sealed document (`custom_fields`), so key rotation, the full
//!   backup, the trash and the amendment history carry them with the record. Nothing about them is plaintext.
//! - **Checked where people enter them** (`check`: forms, the API, imports, the assistant): known keys,
//!   types, choices, linked records, required fields, defaults. Documents the app makes or copies itself
//!   (a point-of-sale customer, a recurring run, a quote's invoice, a bill from an order) carry what they
//!   copy and are never refused for a required field.
//! - **One write path for any record** (`set_values`): issued invoices (whose printed values are locked),
//!   the assistant and MCP, automation rules.
//! - **PINT AE**: sales fields never reach the XML (the spec has no element for them, docs/CUSTOMIZATION.md);
//!   item fields marked "print" are the item attributes (IBG-32) of the lines that sell the item.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::AppState;
use crate::access::Area;
use crate::agent::ChatAction;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::Attribute;
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};

/// A record's values: field key → value (string, decimal string, `YYYY-MM-DD`, bool, list or record id).
pub type Values = BTreeMap<String, Value>;

/// Record types fields are defined for. A supplier profile (suppliers.rs) has supplier fields; a supplier kept as
/// a contact (self-billing) uses contact (customer) fields.
pub const RECORDS: &[&str] =
    &["customer", "item", "sales", "delivery", "purchase", "supplier", "project", "deal", "employee", "file"];
/// Record types whose fields can be printed: sales documents (with the document facts), delivery notes (the
/// same), items (under the line and as PINT AE item attributes).
const PRINTED: &[&str] = &["sales", "delivery", "item"];
pub const TYPES: &[&str] = &["text", "number", "date", "yes_no", "choice", "multi_choice", "link", "email", "url"];
/// What a link field points to: a record of these objects, or a member.
pub const LINKS: &[&str] =
    &["customer", "item", "invoice", "quote", "expense", "purchase_order", "project", "deal", "employee", "member"];
const MAX_PER_RECORD: usize = 30;
const MAX_OPTIONS: usize = 50;

/// One kind of stored record and where it lives.
pub struct Object {
    pub key: &'static str,
    pub table: &'static str,
    /// The record type its fields are defined for; `NONE` for objects only automation rules know (no fields).
    pub record: &'static str,
    pub area: Area,
    /// Other areas its records show, which a member needs a view of too (a delivery note's stock location).
    pub also: &'static [Area],
    /// Lowest role that reads / changes it (employees: owners and admins, as the payroll pages).
    pub read_role: Role,
    pub write_role: Role,
    /// SQL condition for live rows (not trashed, not a self-billed purchase).
    pub live: &'static str,
    /// Plaintext columns its JSON carries besides the sealed document.
    pub columns: &'static [&'static str],
    /// Its amendment-history kind (`revisions::KINDS`).
    pub history: Option<&'static str>,
}

const fn object(
    key: &'static str,
    table: &'static str,
    record: &'static str,
    area: Area,
    live: &'static str,
    columns: &'static [&'static str],
    history: Option<&'static str>,
) -> Object {
    Object {
        key,
        table,
        record,
        area,
        also: &[],
        read_role: Role::Viewer,
        write_role: Role::Accountant,
        live,
        columns,
        history,
    }
}

/// `Object::record` of objects without custom fields.
pub const NONE: &str = "";

/// Owners and admins only, as the payroll, People and attendance pages.
const fn admins(o: Object) -> Object {
    Object { read_role: Role::Admin, write_role: Role::Admin, ..o }
}

pub const OBJECTS: &[Object] = &[
    object("customer", "customers", "customer", Area::Sales, " AND deleted_at IS NULL", &[], Some("customers")),
    object("item", "items", "item", Area::Sales, "", &[], Some("items")),
    object(
        "invoice",
        "invoices",
        "sales",
        Area::Sales,
        " AND deleted_at IS NULL AND kind <> 'self_billed'",
        &["kind", "status", "number"],
        Some("invoices"),
    ),
    object("quote", "quotes", "sales", Area::Sales, "", &["status", "number", "invoice_id"], None),
    object(
        "expense",
        "expenses",
        "purchase",
        Area::Purchases,
        " AND deleted_at IS NULL",
        &["approval"],
        Some("expenses"),
    ),
    object(
        "purchase_order",
        "purchase_orders",
        "purchase",
        Area::Purchases,
        "",
        &["status", "number", "expense_id"],
        None,
    ),
    object("project", "projects", "project", Area::Projects, "", &[], None),
    object("deal", "crm_deals", "deal", Area::Crm, " AND deleted_at IS NULL", &[], None),
    admins(object("employee", "employees", "employee", Area::Payroll, "", &[], None)),
    // The same employee as People (HR) shows it, without the pay: its own area, the same fields.
    admins(object("person", "employees", "employee", Area::People, "", &["user_id"], None)),
    object("sales_order", "sales_orders", "sales", Area::Sales, "", &["status", "number", "quote_id"], None),
    Object {
        also: &[Area::Inventory],
        ..object(
            "delivery_note",
            "delivery_notes",
            "delivery",
            Area::Sales,
            "",
            &["status", "number", "sales_order_id"],
            None,
        )
    },
    object("supplier", "suppliers", "supplier", Area::Purchases, "", &[], None),
    // Files are also limited per folder: `visible`.
    object("file", "files", "file", Area::Files, " AND deleted_at IS NULL", &["folder_id"], None),
    // Only automation rules know these (their events, docs/CUSTOMIZATION.md): no custom fields.
    admins(object("leave", "leave_requests", NONE, Area::Attendance, "", &["status", "employee_id"], None)),
    admins(object("timesheet", "attendance_timesheets", NONE, Area::Attendance, "", &["employee_id", "month"], None)),
    admins(object(
        "applicant",
        "applicants",
        NONE,
        Area::People,
        " AND data IS NOT NULL",
        &["status", "stage", "job_id"],
        None,
    )),
    // The cheque register: received cheques name customers, issued ones suppliers (cheques.rs).
    object("cheque", "cheques", NONE, Area::Bank, "", &["status", "direction", "cheque_date"], None),
    Object {
        also: &[Area::Bank],
        ..object(
            "payment_batch",
            "payment_batches",
            NONE,
            Area::Purchases,
            "",
            &["status", "number", "account_id"],
            None,
        )
    },
];

pub fn object_of(key: &str) -> Option<&'static Object> {
    OBJECTS.iter().find(|o| o.key == key)
}

/// The member's role and access reach this object's records (`write`: to change them).
pub fn allowed(ctx: &CompanyCtx, o: &Object, write: bool) -> AppResult<()> {
    ctx.require(if write { o.write_role } else { o.read_role })?;
    ctx.need(o.area, write)?;
    o.also.iter().try_for_each(|a| ctx.need(*a, false))
}

/// One record of an object is visible to this member (`write`: they may change it): files also need their
/// folder (files.rs), the rest only `allowed`.
pub async fn visible(st: &AppState, ctx: &CompanyCtx, o: &Object, id: Uuid, write: bool) -> AppResult<bool> {
    if o.key == "file" { crate::files::visible(st, ctx, id, write).await } else { Ok(true) }
}

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct FieldDef {
    /// `[a-z][a-z0-9_]*`, at most 40 characters, unique per record type; the key of its values.
    pub key: String,
    /// One of `RECORDS`.
    pub record: String,
    pub label: String,
    pub label_ar: Option<String>,
    /// One of `TYPES`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Choice and multi-choice: the values offered, shown as typed.
    pub options: Vec<String>,
    /// Link: one of `LINKS`.
    pub link: Option<String>,
    pub required: bool,
    /// Filled in on new records (not for links).
    pub default: Option<Value>,
    pub help: Option<String>,
    pub help_ar: Option<String>,
    /// Sales documents: shown on the PDF (with the document facts). Items: an item attribute on the lines of
    /// issued invoices (PDF and PINT AE IBG-32).
    pub print: bool,
    /// Shown as a column (and a filter for choices and yes/no) in the record's list.
    pub list: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Defs {
    pub fields: Vec<FieldDef>,
}

impl Defs {
    pub fn of<'a>(&'a self, record: &'a str) -> impl Iterator<Item = &'a FieldDef> + 'a {
        self.fields.iter().filter(move |f| f.record == record)
    }
    pub fn field(&self, record: &str, key: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.record == record && f.key == key)
    }
}

async fn load_defs(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Defs, Option<OffsetDateTime>)> {
    let row = sqlx::query_as("SELECT data, updated_at FROM custom_fields WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    decode_defs(ctx, row)
}

fn decode_defs(ctx: &CompanyCtx, row: Option<(Vec<u8>, OffsetDateTime)>) -> AppResult<(Defs, Option<OffsetDateTime>)> {
    match row {
        Some((data, at)) => Ok((open_doc(&ctx.dek, "custom_fields", ctx.id, &data)?, Some(at))),
        None => Ok((Defs::default(), None)),
    }
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Defs> {
    Ok(load_defs(st, ctx).await?.0)
}

fn valid_key(k: &str) -> bool {
    let mut c = k.chars();
    k.len() <= 40
        && c.next().is_some_and(|f| f.is_ascii_lowercase())
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_')
}

fn trimmed(s: &mut Option<String>) {
    *s = s.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
}

/// Normalises and checks a new set of definitions. A field keeps its type and link target once saved
/// (stored values would no longer fit); delete it and add another instead.
pub fn check_defs(defs: &mut Defs, old: &Defs) -> AppResult<()> {
    let mut e = Errors::default();
    let mut seen: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (i, f) in defs.fields.iter_mut().enumerate() {
        let p = format!("fields.{i}.");
        f.key = f.key.trim().to_string();
        f.label = f.label.trim().to_string();
        for s in [&mut f.label_ar, &mut f.help, &mut f.help_ar] {
            trimmed(s);
        }
        let Some(record) = RECORDS.iter().find(|r| **r == f.record) else {
            e.add(format!("{p}record"), "invalid");
            continue;
        };
        let keys = seen.entry(record).or_default();
        if !valid_key(&f.key) || keys.contains(&f.key) {
            e.add(format!("{p}key"), "invalid");
        }
        keys.push(f.key.clone());
        e.text(&format!("{p}label"), &f.label, 1, 60);
        e.opt_text(&format!("{p}label_ar"), &f.label_ar, 60);
        e.opt_text(&format!("{p}help"), &f.help, 200);
        e.opt_text(&format!("{p}help_ar"), &f.help_ar, 200);
        if !TYPES.contains(&f.kind.as_str()) {
            e.add(format!("{p}type"), "invalid");
            continue;
        }
        if let Some(was) = old.field(&f.record, &f.key)
            && (was.kind != f.kind || was.link != f.link)
        {
            e.add(format!("{p}type"), "locked");
        }
        if matches!(f.kind.as_str(), "choice" | "multi_choice") {
            for o in &mut f.options {
                *o = o.trim().to_string();
            }
            let mut unique = f.options.clone();
            unique.sort();
            unique.dedup();
            if f.options.is_empty() || f.options.len() > MAX_OPTIONS {
                e.add(format!("{p}options"), if f.options.is_empty() { "required" } else { "too_many" });
            } else if unique.len() != f.options.len()
                || f.options.iter().any(|o| o.is_empty() || o.chars().count() > 100)
            {
                e.add(format!("{p}options"), "invalid");
            }
        } else {
            f.options.clear();
        }
        if f.kind == "link" {
            if !f.link.as_deref().is_some_and(|l| LINKS.contains(&l)) {
                e.add(format!("{p}link"), "invalid");
            }
        } else {
            f.link = None;
        }
        if f.print && !PRINTED.contains(&f.record.as_str()) {
            e.add(format!("{p}print"), "not_supported");
        }
        if let Some(d) = f.default.take() {
            match clean(f, &d) {
                _ if f.kind == "link" => e.add(format!("{p}default"), "not_supported"),
                Ok(d) => f.default = d,
                Err(_) => e.add(format!("{p}default"), "invalid"),
            }
        }
    }
    for (record, keys) in &seen {
        if keys.len() > MAX_PER_RECORD {
            e.add(format!("fields.{record}"), "too_many");
        }
    }
    e.finish()
}

// ---------------------------------------------------------------------------
// Values (pure)
// ---------------------------------------------------------------------------

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// One value normalised for its field (`None`: empty), or the error code. Linked records are checked
/// separately (`check_values`).
pub fn clean(f: &FieldDef, v: &Value) -> Result<Option<Value>, &'static str> {
    if blank(v) {
        return Ok(None);
    }
    let text = || as_text(v).ok_or("invalid");
    let out = match f.kind.as_str() {
        "text" => {
            let t = text()?;
            if t.chars().count() > 1000 {
                return Err("too_long");
            }
            json!(t)
        }
        "number" => {
            let d: Decimal = text()?.parse().map_err(|_| "invalid_number")?;
            if d.abs() >= Decimal::from(1_000_000_000_000_000i64) || d.scale() > 6 {
                return Err("out_of_range");
            }
            json!(d.normalize().to_string())
        }
        "date" => {
            let t = text()?;
            v::parse_date(&t).ok_or("invalid_date")?;
            json!(t)
        }
        "yes_no" => match text()?.to_lowercase().as_str() {
            "true" | "yes" | "1" => json!(true),
            "false" | "no" | "0" => json!(false),
            _ => return Err("invalid"),
        },
        "choice" => {
            let t = text()?;
            if !f.options.contains(&t) {
                return Err("invalid_choice");
            }
            json!(t)
        }
        "multi_choice" => {
            // A list, or "a; b" as a spreadsheet cell holds it.
            let picked: Vec<String> = match v {
                Value::Array(a) => a.iter().map(|x| as_text(x).ok_or("invalid")).collect::<Result<_, _>>()?,
                _ => text()?.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            };
            if picked.iter().any(|p| !f.options.contains(p)) {
                return Err("invalid_choice");
            }
            let in_order: Vec<&String> = f.options.iter().filter(|o| picked.contains(o)).collect();
            if in_order.is_empty() {
                return Ok(None);
            }
            json!(in_order)
        }
        "link" => json!(text()?.parse::<Uuid>().map_err(|_| "invalid")?),
        "email" => {
            let t = text()?.to_lowercase();
            if !v::is_email(&t) {
                return Err("invalid_email");
            }
            json!(t)
        }
        "url" => {
            let t = text()?;
            let ok = t.len() <= 500
                && url::Url::parse(&t).is_ok_and(|u| ["http", "https"].contains(&u.scheme()) && u.host().is_some());
            if !ok {
                return Err("invalid_url");
            }
            json!(t)
        }
        _ => return Err("invalid"),
    };
    Ok(Some(out))
}

/// How strictly a save is checked.
pub enum Mode<'a> {
    /// A new record: defaults fill absent fields; unknown keys and missing required fields are errors.
    Create,
    /// An edit of a record with these stored values: an unknown key passes only unchanged (a field deleted
    /// since, sent back as read), and is dropped.
    Update(&'a Values),
}

/// Checks and normalises `values` for `record`; field errors under `custom_fields.<key>`.
pub fn apply(defs: &Defs, record: &str, values: &mut Values, mode: &Mode) -> Errors {
    let mut e = Errors::default();
    let keys: Vec<String> = values.keys().cloned().collect();
    for k in keys {
        let v = values.remove(&k).unwrap_or_default();
        let Some(f) = defs.field(record, &k) else {
            let kept = matches!(mode, Mode::Update(old) if old.get(&k) == Some(&v));
            if !(kept || blank(&v)) {
                e.add(format!("custom_fields.{k}"), "invalid");
            }
            continue;
        };
        match clean(f, &v) {
            Ok(Some(c)) => {
                values.insert(k, c);
            }
            Ok(None) => {}
            Err(code) => e.add(format!("custom_fields.{k}"), code),
        }
    }
    for f in defs.of(record) {
        if values.contains_key(&f.key) {
            continue;
        }
        if !matches!(mode, Mode::Update(_))
            && let Some(d) = &f.default
        {
            values.insert(f.key.clone(), d.clone());
        } else if f.required {
            e.add(format!("custom_fields.{}", f.key), "required");
        }
    }
    e
}

/// The values a record the app makes from another one carries over (a quote's sales order, an order's
/// invoice): the fields of `record` that still exist, normalised; anything else is dropped, and a missing
/// required field never refuses it (docs/CUSTOMIZATION.md "Values").
pub fn copied(defs: &Defs, record: &str, values: &Values) -> Values {
    values.iter().filter_map(|(k, v)| Some((k.clone(), clean(defs.field(record, k)?, v).ok()??))).collect()
}

/// Keys whose value differs between two versions.
pub fn changed(before: &Values, after: &Values) -> Vec<String> {
    let keys: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    keys.into_iter().filter(|k| before.get(*k) != after.get(*k)).cloned().collect()
}

/// A value as text for lists, exports and documents (yes/no in English).
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join("; "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn values_of(doc: &Value) -> Values {
    doc.get("custom_fields").and_then(|c| serde_json::from_value(c.clone()).ok()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Values (with the database)
// ---------------------------------------------------------------------------

/// Links point to live records of this company (or to its members); one the record already holds (`old`) stays.
async fn check_links(
    st: &AppState,
    ctx: &CompanyCtx,
    defs: &Defs,
    record: &str,
    values: &Values,
    old: &Values,
    e: &mut Errors,
) -> AppResult<()> {
    let id = |v: Option<&Value>| v.and_then(Value::as_str).and_then(|s| s.parse::<Uuid>().ok());
    let links: Vec<(String, String, Uuid)> = values
        .iter()
        .filter_map(|(k, v)| {
            let target = defs.field(record, k)?.link.clone()?;
            Some((k.clone(), target, crate::validate::new_refs(id(Some(v)), id(old.get(k))).pop()?))
        })
        .collect();
    for (k, target, id) in links {
        let exists: bool = match object_of(&target) {
            Some(o) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT EXISTS (SELECT 1 FROM {} WHERE id = $1 AND company_id = $2{})",
                    o.table, o.live
                )))
                .bind(id)
                .bind(ctx.id)
                .fetch_one(&st.db)
                .await?
            }
            None => {
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM memberships WHERE user_id = $1 AND company_id = $2)")
                    .bind(id)
                    .bind(ctx.id)
                    .fetch_one(&st.db)
                    .await?
            }
        };
        if !exists {
            e.add(format!("custom_fields.{k}"), "not_found");
        }
    }
    Ok(())
}

/// `apply` and the linked records, as a 422 when anything is wrong.
pub async fn check_values(
    st: &AppState,
    ctx: &CompanyCtx,
    defs: &Defs,
    record: &str,
    values: &mut Values,
    mode: Mode<'_>,
) -> AppResult<()> {
    let mut e = apply(defs, record, values, &mode);
    let none = Values::new();
    let old = if let Mode::Update(old) = mode { old } else { &none };
    check_links(st, ctx, defs, record, values, old, &mut e).await?;
    e.finish()
}

/// The values stored on a record (none when it does not exist yet).
pub async fn stored(st: &AppState, ctx: &CompanyCtx, o: &Object, id: Uuid) -> AppResult<Values> {
    let data: Option<Vec<u8>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT data FROM {} WHERE id = $1 AND company_id = $2",
        o.table
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    Ok(match data {
        Some(d) => values_of(&open_doc::<Value>(&ctx.dek, o.table, id, &d)?),
        None => Values::new(),
    })
}

/// The check every create (`id: None`) and edit of a record runs before saving; returns the keys that
/// changed (for automation rules).
pub async fn check(
    st: &AppState,
    ctx: &CompanyCtx,
    object: &str,
    id: Option<Uuid>,
    values: &mut Values,
) -> AppResult<Vec<String>> {
    let o = object_of(object).ok_or_else(|| AppError::internal("unknown object"))?;
    let defs = load(st, ctx).await?;
    let old = match id {
        Some(id) => stored(st, ctx, o, id).await?,
        None => Values::new(),
    };
    let mode = if id.is_some() { Mode::Update(&old) } else { Mode::Create };
    check_values(st, ctx, &defs, o.record, values, mode).await?;
    Ok(changed(&old, values))
}

fn meta_sql(o: &Object) -> String {
    if o.columns.is_empty() {
        return "'{}'".into();
    }
    let pairs: Vec<String> = o.columns.iter().map(|c| format!("'{c}', {c}")).collect();
    format!("jsonb_build_object({})::text", pairs.join(", "))
}

fn invoice_json(s: &crate::invoices::Stored, today: time::Date) -> Value {
    let t = s.doc.totals();
    let mut j = s.to_json(None);
    let late = s.doc.due_on(t.due, today).filter(|_| s.overdue(&t, today));
    j["kind"] = json!(s.kind);
    j["days_overdue"] = json!(late.map_or(0, |d| (today - d).whole_days()));
    j
}

fn row_json(ctx: &CompanyCtx, o: &Object, r: &sqlx::postgres::PgRow) -> AppResult<Value> {
    let id: Uuid = r.get("id");
    let mut doc: Value = open_doc(&ctx.dek, o.table, id, r.get::<Vec<u8>, _>("data").as_slice())?;
    let meta: Map<String, Value> = serde_json::from_str(&r.get::<String, _>("meta")).unwrap_or_default();
    let totals = match o.key {
        "quote" => serde_json::from_value::<crate::invoices::InvoiceInput>(doc.clone()).ok().map(|i| {
            let fx = if i.currency == "AED" { Decimal::ONE } else { i.exchange_rate.unwrap_or(Decimal::ONE) };
            json!(crate::calc::compute(&i.lines, &[], fx))
        }),
        "expense" => {
            serde_json::from_value::<crate::expenses::ExpenseData>(doc.clone()).ok().map(|x| json!(x.totals()))
        }
        _ => None,
    };
    if let Some(d) = doc.as_object_mut() {
        d.extend(meta);
        d.insert("id".into(), json!(id));
        d.insert("created_at".into(), json!(crate::rfc3339(r.get("created_at"))));
        d.insert("updated_at".into(), json!(crate::rfc3339(r.get("updated_at"))));
        if let Some(t) = totals {
            d.insert("totals".into(), t);
        }
    }
    Ok(doc)
}

/// The columns `row_json` reads (approved timesheets are never edited: no `updated_at`).
fn select_sql(o: &Object) -> String {
    let updated = if o.key == "timesheet" { "created_at AS updated_at" } else { "updated_at" };
    format!("SELECT id, data, created_at, {updated}, {} AS meta FROM {}", meta_sql(o), o.table)
}

/// Leave and timesheets name their employee (`employee_name`) for rule texts.
async fn with_employee(st: &AppState, ctx: &CompanyCtx, mut recs: Vec<Value>) -> AppResult<Vec<Value>> {
    if recs.iter().all(|r| r["employee_id"].is_null()) {
        return Ok(recs);
    }
    let names: BTreeMap<Uuid, String> =
        crate::people::load_all(st, ctx).await?.into_iter().map(|p| (p.id, p.data.name)).collect();
    for r in &mut recs {
        let name = r["employee_id"].as_str().and_then(|s| s.parse().ok()).and_then(|id: Uuid| names.get(&id));
        r["employee_name"] = json!(name);
    }
    Ok(recs)
}

/// A record as automation rules see it: its document, plaintext columns (number, status) and, for sales
/// documents and expenses, totals (an invoice also `payment_status` and `days_overdue`). Sales orders and
/// delivery notes as their pages show them (progress, invoice deadline), an employee in People without the pay.
pub async fn record_json(st: &AppState, ctx: &CompanyCtx, o: &Object, id: Uuid) -> AppResult<Value> {
    match o.key {
        "invoice" => return Ok(invoice_json(&crate::invoices::load(st, ctx, id).await?, crate::invoices::today())),
        "sales_order" | "delivery_note" => {
            return crate::orders::rule_json(st, ctx, o.key, Some(id)).await?.pop().ok_or_else(AppError::not_found);
        }
        "person" => return crate::people::rule_json(st, ctx, Some(id)).await?.pop().ok_or_else(AppError::not_found),
        _ => {}
    }
    if !visible(st, ctx, o, id, false).await? {
        return Err(AppError::not_found());
    }
    let r = sqlx::query(sqlx::AssertSqlSafe(format!("{} WHERE id = $1 AND company_id = $2{}", select_sql(o), o.live)))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(with_employee(st, ctx, vec![row_json(ctx, o, &r)?]).await?.remove(0))
}

/// Every live record of an object, as `record_json` (scheduled rules, which check each file's folder against
/// the rule's saver: `visible`).
pub async fn all_json(st: &AppState, ctx: &CompanyCtx, o: &Object) -> AppResult<Vec<Value>> {
    match o.key {
        "invoice" => {
            let today = crate::invoices::today();
            return Ok(crate::invoices::load_all(st, ctx).await?.iter().map(|s| invoice_json(s, today)).collect());
        }
        "sales_order" | "delivery_note" => return crate::orders::rule_json(st, ctx, o.key, None).await,
        "person" => return crate::people::rule_json(st, ctx, None).await,
        _ => {}
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{} WHERE company_id = $1{} ORDER BY created_at",
        select_sql(o),
        o.live
    )))
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    // Not filtered by the visitor: the scheduled rule keeps the files its saver may see (rules.rs).
    let out = rows.iter().map(|r| row_json(ctx, o, r)).collect::<AppResult<Vec<_>>>()?;
    with_employee(st, ctx, out).await
}

/// Sets some values of a record (`null` clears one) and, on a deal, its owner (`owner`): the write path of
/// issued invoices, the assistant and automation rules. `add`: each value is added to the list stored, read
/// under the row lock (a rule's `add_tag`: tags added meanwhile are kept). `chain`: the rules whose actions
/// led here (the automation loop guard). Values printed on an issued invoice cannot change (`locked`); one
/// absent when it was issued is not required either.
#[allow(clippy::too_many_arguments)]
pub async fn set_values(
    st: &AppState,
    ctx: &CompanyCtx,
    o: &Object,
    id: Uuid,
    patch: &Map<String, Value>,
    add: bool,
    owner: Option<Uuid>,
    chain: &[Uuid],
) -> AppResult<Values> {
    allowed(ctx, o, true)?;
    if o.record == NONE || !visible(st, ctx, o, id, false).await? {
        return Err(AppError::not_found());
    }
    // A file in a folder this member only reads (its area or members) keeps its values, as `PUT files/{id}` does.
    if !visible(st, ctx, o, id, true).await? {
        return Err(crate::access::restricted());
    }
    let mut defs = load(st, ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT data, {} AS meta FROM {} WHERE id = $1 AND company_id = $2{} FOR NO KEY UPDATE",
        meta_sql(o),
        o.table,
        o.live
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    let before: Value = open_doc(&ctx.dek, o.table, id, r.get::<Vec<u8>, _>("data").as_slice())?;
    let meta: Value = serde_json::from_str(&r.get::<String, _>("meta")).unwrap_or_default();
    let old = values_of(&before);
    let mut values = old.clone();
    for (k, v) in patch {
        if add {
            let list = values.entry(k.clone()).or_insert_with(|| json!([]));
            if let Some(items) = list.as_array_mut().filter(|items| !items.contains(v)) {
                items.push(v.clone());
            }
        } else if v.is_null() {
            values.remove(k);
        } else {
            values.insert(k.clone(), v.clone());
        }
    }
    let issued = o.key == "invoice" && meta["status"] == "issued";
    if issued {
        for f in defs.fields.iter_mut().filter(|f| f.print && !old.contains_key(&f.key)) {
            f.required = false;
        }
    }
    let mut e = apply(&defs, o.record, &mut values, &Mode::Update(&old));
    check_links(st, ctx, &defs, o.record, &values, &old, &mut e).await?;
    let keys = changed(&old, &values);
    if issued {
        for k in keys.iter().filter(|k| defs.field(o.record, k).is_some_and(|f| f.print)) {
            e.add(format!("custom_fields.{k}"), "locked");
        }
    }
    e.finish()?;
    let mut doc = before.clone();
    if let Some(d) = doc.as_object_mut() {
        if values.is_empty() {
            d.remove("custom_fields");
        } else {
            d.insert("custom_fields".into(), json!(values));
        }
        if let Some(owner) = owner.filter(|_| o.key == "deal") {
            d.insert("owner_id".into(), json!(owner));
        }
    }
    if doc == before {
        tx.rollback().await?;
        return Ok(values);
    }
    if let Some(kind) = o.history {
        crate::revisions::record(&mut tx, ctx, kind, id, Some(&before), &doc).await?;
    }
    // A posted record's every version enters the integrity chain (docs/SECURITY-MODEL.md "Integrity chain").
    let sealed = if issued || o.table == "expenses" {
        crate::chain::seal(&mut tx, ctx, o.table, id, &doc).await?
    } else {
        seal_doc(&ctx.dek, o.table, id, &doc)
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {} SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2",
        o.table
    )))
    .bind(id)
    .bind(ctx.id)
    .bind(sealed)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "custom_fields.values_set", json!({ "object": o.key, "record_id": id })).await;
    crate::rules::emit(st, ctx.id, o.key, id, "updated", &keys, chain).await;
    Ok(values)
}

/// The fields of `record` marked "print" that have a value, for a document: label, Arabic label and the
/// value as text (yes/no in both languages, a link as the linked record's name or number).
pub async fn printed(st: &AppState, ctx: &CompanyCtx, defs: &Defs, record: &str, values: &Values) -> Vec<Attribute> {
    let mut out = Vec::new();
    for f in defs.of(record).filter(|f| f.print) {
        let Some(v) = values.get(&f.key) else { continue };
        let value = match (f.link.as_deref().and_then(object_of), v.as_str().and_then(|s| s.parse().ok())) {
            (Some(o), Some(id)) => match record_json(st, ctx, o, id).await {
                Ok(r) => ["name", "title", "number"]
                    .iter()
                    .find_map(|k| r[*k].as_str().map(str::to_string))
                    .unwrap_or_default(),
                Err(_) => continue,
            },
            _ if f.kind == "yes_no" => {
                let yes = v == &json!(true);
                crate::pdf::bi(if yes { "Yes" } else { "No" }, if yes { "نعم" } else { "لا" })
            }
            _ => text(v),
        };
        if !value.is_empty() {
            out.push(Attribute { name: f.label.clone(), name_ar: f.label_ar.clone(), value });
        }
    }
    out
}

/// On issue: the document's printed fields, and its lines' items' printed fields as item attributes (PINT AE
/// IBG-32, "properties of the goods and services invoiced"), frozen like the buyer.
pub async fn freeze(st: &AppState, ctx: &CompanyCtx, doc: &mut crate::invoices::InvoiceDoc) -> AppResult<()> {
    let defs = load(st, ctx).await?;
    doc.printed = printed(st, ctx, &defs, "sales", &doc.input.custom_fields).await;
    let items = object_of("item").expect("items are an object");
    let mut cache: BTreeMap<Uuid, Vec<Attribute>> = BTreeMap::new();
    for l in &mut doc.input.lines {
        l.attributes = match l.item_id {
            Some(id) if defs.of("item").any(|f| f.print) => {
                if let Some(known) = cache.get(&id) {
                    known.clone()
                } else {
                    let values = stored(st, ctx, items, id).await?;
                    let attributes = printed(st, ctx, &defs, "item", &values).await;
                    cache.insert(id, attributes.clone());
                    attributes
                }
            }
            _ => Vec::new(),
        };
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "custom_fields.data",
    aad: "custom_fields",
    select: "SELECT company_id AS id, data FROM custom_fields WHERE company_id = $1",
    update: "UPDATE custom_fields SET data = $2 WHERE company_id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/custom-fields", get(get_defs).put(put_defs))
        .route("/api/companies/{cid}/custom-fields/values/{object}/{id}", put(put_values))
}

#[derive(Serialize, Deserialize)]
struct Settings {
    fields: Vec<FieldDef>,
    updated_at: Option<String>,
}

async fn get_defs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    let (defs, version) = load_defs(&st, &ctx).await?;
    Ok(Json(Settings { fields: defs.fields, updated_at: version.map(crate::rfc3339) }))
}

enum Edit {
    Replace(Settings),
    AddMissing(Defs),
}

/// Saves every definition at once (owners and admins).
async fn save_defs(st: &AppState, ctx: &CompanyCtx, edit: Edit) -> AppResult<Settings> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // The settings row may not exist yet. Serialize first writes on the company too.
    sqlx::query("SELECT id FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    let row = sqlx::query_as("SELECT data, updated_at FROM custom_fields WHERE company_id = $1 FOR NO KEY UPDATE")
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?;
    let (old, version) = decode_defs(ctx, row)?;
    let mut defs = match edit {
        Edit::Replace(req) => {
            if v::version(&req.updated_at)? != version {
                return Err(AppError::conflict("fields_changed", "Custom fields changed. Reload them before saving."));
            }
            Defs { fields: req.fields }
        }
        Edit::AddMissing(src) => {
            let mut merged = old.clone();
            for f in src.fields {
                if merged.field(&f.record, &f.key).is_none() {
                    merged.fields.push(f);
                }
            }
            if merged.fields.len() == old.fields.len() {
                return Ok(Settings { fields: old.fields, updated_at: version.map(crate::rfc3339) });
            }
            merged
        }
    };
    check_defs(&mut defs, &old)?;
    let updated: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO custom_fields (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, \
         updated_at = greatest(clock_timestamp(), custom_fields.updated_at + interval '1 microsecond') RETURNING updated_at",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "custom_fields", ctx.id, &defs))
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "custom_fields.updated", json!({ "fields": defs.fields.len() })).await;
    Ok(Settings { fields: defs.fields, updated_at: Some(crate::rfc3339(updated)) })
}

pub(crate) async fn add_missing(st: &AppState, ctx: &CompanyCtx, src: Defs) -> AppResult<()> {
    save_defs(st, ctx, Edit::AddMissing(src)).await?;
    Ok(())
}

async fn put_defs(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<Settings>,
) -> AppResult<Json<Settings>> {
    Ok(Json(save_defs(&st, &ctx, Edit::Replace(req)).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ValuesIn {
    values: Map<String, Value>,
}

async fn put_values(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, object, id)): Path<(Uuid, String, Uuid)>,
    Input(req): Input<ValuesIn>,
) -> AppResult<Json<Value>> {
    let o = object_of(&object).ok_or_else(AppError::not_found)?;
    let values = set_values(&st, &ctx, o, id, &req.values, false, None, &[]).await?;
    Ok(Json(json!({ "custom_fields": values })))
}

// ---------------------------------------------------------------------------
// Assistant and MCP
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "get_custom_fields",
        description: "The company's custom fields: key, record type (customer, item, sales, delivery, purchase, supplier, project, deal, employee, file), label, type, choices, whether required. Records show their values under custom_fields.",
        access: Access::Read,
        min_role: Role::Viewer,
        schema: || obj(json!({ "record": { "type": "string", "enum": RECORDS } }), &[]),
    },
    Tool {
        name: "set_custom_fields",
        description: "Set custom field values on a record. object: customer, item, invoice (also credit notes), quote, sales_order, delivery_note, expense, purchase_order, supplier, project, deal, employee (payroll), person (the same employee in People) or file. values: {field key: value}, null clears one; yes/no as true/false, dates YYYY-MM-DD, multi-choice as a list, links as the record id.",
        access: Access::Write,
        min_role: Role::Accountant,
        schema: || {
            obj(
                json!({ "object": { "type": "string", "enum": OBJECTS.iter().filter(|o| o.record != NONE).map(|o| o.key).collect::<Vec<_>>() },
                        "id": { "type": "string" }, "values": { "type": "object" } }),
                &["object", "id", "values"],
            )
        },
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let result: AppResult<ToolOutput> = async {
        match name {
            "get_custom_fields" => {
                let record = input["record"].as_str();
                let defs = load(st, ctx).await?;
                let fields: Vec<&FieldDef> =
                    defs.fields.iter().filter(|f| record.is_none_or(|r| f.record == r)).collect();
                Ok((json!({ "fields": fields }), None))
            }
            _ => {
                let o =
                    input["object"].as_str().and_then(object_of).ok_or_else(|| AppError::field("object", "invalid"))?;
                let id: Uuid = input["id"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| AppError::field("id", "invalid"))?;
                let patch = input["values"].as_object().cloned().unwrap_or_default();
                let values = set_values(st, ctx, o, id, &patch, false, None, &[]).await?;
                let action = ChatAction {
                    tool: name.into(),
                    ok: true,
                    summary: format!("Custom fields set on the {}", o.key.replace('_', " ")),
                    link: None,
                };
                Ok((json!({ "custom_fields": values }), Some(action)))
            }
        }
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(key: &str, kind: &str) -> FieldDef {
        FieldDef {
            key: key.into(),
            record: "customer".into(),
            label: key.into(),
            kind: kind.into(),
            ..Default::default()
        }
    }

    #[test]
    fn values_are_normalised_per_type() {
        let f = |kind: &str| def("x", kind);
        assert_eq!(clean(&f("number"), &json!(" 12.50 ")), Ok(Some(json!("12.5"))));
        assert_eq!(clean(&f("number"), &json!(3)), Ok(Some(json!("3"))));
        assert_eq!(clean(&f("number"), &json!("12,5")), Err("invalid_number"));
        assert_eq!(clean(&f("date"), &json!("2026-02-30")), Err("invalid_date"));
        assert_eq!(clean(&f("yes_no"), &json!("Yes")), Ok(Some(json!(true))));
        assert_eq!(clean(&f("yes_no"), &json!(false)), Ok(Some(json!(false))));
        assert_eq!(clean(&f("email"), &json!("A@B.ae")), Ok(Some(json!("a@b.ae"))));
        assert_eq!(clean(&f("url"), &json!("javascript:alert(1)")), Err("invalid_url"));
        assert_eq!(clean(&f("url"), &json!("https://falcon.ae/x")), Ok(Some(json!("https://falcon.ae/x"))));
        assert_eq!(clean(&f("text"), &json!("  ")), Ok(None));
        assert_eq!(clean(&f("link"), &json!("nope")), Err("invalid"));
        let mut m = f("multi_choice");
        m.options = vec!["VIP".into(), "Export".into(), "Retail".into()];
        assert_eq!(clean(&m, &json!("Retail; VIP")), Ok(Some(json!(["VIP", "Retail"]))), "option order, from a cell");
        assert_eq!(clean(&m, &json!(["Other"])), Err("invalid_choice"));
        let mut c = f("choice");
        c.options = vec!["Gold".into()];
        assert_eq!(clean(&c, &json!("Silver")), Err("invalid_choice"));
    }

    #[test]
    fn modes_decide_unknown_required_and_defaults() {
        let mut tier = def("tier", "choice");
        tier.options = vec!["Gold".into(), "Silver".into()];
        tier.default = Some(json!("Silver"));
        let mut po = def("po_ref", "text");
        po.required = true;
        let defs = Defs { fields: vec![tier, po] };
        // Create: default filled, required missing, unknown refused.
        let mut v = Values::from([("ghost".to_string(), json!("x"))]);
        let e = apply(&defs, "customer", &mut v, &Mode::Create);
        assert_eq!(e.0, vec![("custom_fields.ghost".into(), "invalid"), ("custom_fields.po_ref".into(), "required")]);
        assert_eq!(v.get("tier"), Some(&json!("Silver")));
        // Update: a deleted field sent back unchanged passes (dropped); no default.
        let old = Values::from([("ghost".to_string(), json!("x")), ("po_ref".to_string(), json!("A1"))]);
        let mut v = old.clone();
        assert!(apply(&defs, "customer", &mut v, &Mode::Update(&old)).0.is_empty());
        assert_eq!(v, Values::from([("po_ref".to_string(), json!("A1"))]));
        // A changed value of a deleted field is refused.
        let mut v = Values::from([("ghost".to_string(), json!("y")), ("po_ref".to_string(), json!("A1"))]);
        assert_eq!(
            apply(&defs, "customer", &mut v, &Mode::Update(&old)).0,
            vec![("custom_fields.ghost".into(), "invalid")]
        );
        // Other record types are not affected.
        let mut v = Values::new();
        assert!(apply(&defs, "item", &mut v, &Mode::Create).0.is_empty());
    }

    #[test]
    fn definitions_are_checked_and_types_locked() {
        let mut defs = Defs { fields: vec![def("tier", "choice"), def("Bad Key", "text"), def("tier", "text")] };
        let err = check_defs(&mut defs, &Defs::default()).unwrap_err();
        let AppError::Validation(fields) = err else { panic!() };
        assert!(fields.contains(&("fields.0.options".into(), "required")));
        assert!(fields.contains(&("fields.1.key".into(), "invalid")));
        assert!(fields.contains(&("fields.2.key".into(), "invalid")), "unique per record");
        let old = Defs { fields: vec![def("vip", "yes_no")] };
        let mut new = Defs { fields: vec![def("vip", "text")] };
        assert!(check_defs(&mut new, &old).is_err(), "a saved field keeps its type");
        let mut p = def("ref", "text");
        p.print = true;
        assert!(
            check_defs(&mut Defs { fields: vec![p.clone()] }, &Defs::default()).is_err(),
            "customers print nothing"
        );
        p.record = "sales".into();
        assert!(check_defs(&mut Defs { fields: vec![p] }, &Defs::default()).is_ok());
        assert_eq!(
            changed(&Values::from([("a".into(), json!(1))]), &Values::from([("b".into(), json!(1))])),
            vec!["a", "b"]
        );
    }
}
