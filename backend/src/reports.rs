//! Custom reports: a saved definition over one data source (columns, filters, grouping with totals,
//! sorting and a chart), run in memory over the decrypted records the app already loads. There is no
//! query language: every field name is checked against the source's allow-list, and results are
//! capped at `MAX_ROWS` (docs/REPORTS.md).
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::budgets::add_months;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::Customer;
use crate::dimensions::Dimension;
use crate::error::{AppError, AppResult};
use crate::io::{self, Sheet};
use crate::ledger::{self, AccountType, Books};
use crate::registry::Rotated;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, expenses, filings, invoices, payroll, pdf, projects, rfc3339};

/// Rows a run or an export returns at most; the builder's preview shows fewer.
pub const MAX_ROWS: usize = 5000;
const PREVIEW_ROWS: usize = 200;

// ---------------------------------------------------------------------------
// Sources and their fields (the allow-list)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Date,
    /// AED, or a ledger amount.
    Money,
    /// In the record's own currency: added up only where every record has the same currency.
    Amount,
    Number,
    /// Filters only (a customer id), never a column.
    Id,
}

impl Kind {
    pub fn numeric(self) -> bool {
        matches!(self, Kind::Money | Kind::Amount | Kind::Number)
    }
}

#[derive(Clone)]
pub struct Field {
    /// A source's own field, or `cf.<key>` for a custom field (docs/CUSTOMIZATION.md).
    pub key: Cow<'static, str>,
    /// English, for exports and packs; the web app translates the key (a custom field's label is the company's).
    pub label: Cow<'static, str>,
    pub kind: Kind,
    /// Offered for grouping.
    pub group: bool,
    /// The values the field takes, offered as filter choices (empty: free text).
    pub values: &'static [&'static str],
}

const fn field(key: &'static str, label: &'static str, kind: Kind) -> Field {
    Field { key: Cow::Borrowed(key), label: Cow::Borrowed(label), kind, group: false, values: &[] }
}

/// A text field offered for grouping.
const fn grouping(key: &'static str, label: &'static str) -> Field {
    Field { key: Cow::Borrowed(key), label: Cow::Borrowed(label), kind: Kind::Text, group: true, values: &[] }
}

/// A grouping field with a fixed set of values.
const fn choice(key: &'static str, label: &'static str, values: &'static [&'static str]) -> Field {
    Field { key: Cow::Borrowed(key), label: Cow::Borrowed(label), kind: Kind::Text, group: true, values }
}

const DATE: Field = field("date", "Date", Kind::Date);
const CUSTOMER: Field = grouping("customer", "Customer");
const CUSTOMER_ID: Field = field("customer_id", "Customer id", Kind::Id);
const CURRENCY: Field = grouping("currency", "Currency");
const NET_AED: Field = field("net_aed", "Net (AED)", Kind::Money);
const VAT_AED: Field = field("vat_aed", "VAT (AED)", Kind::Money);
const RECOVERABLE: Field = field("recoverable_vat_aed", "Recoverable VAT (AED)", Kind::Money);

#[derive(Clone)]
pub struct Source {
    pub key: &'static str,
    pub label: &'static str,
    /// Payroll: owners and admins only, as on the payroll pages.
    pub admin: bool,
    /// The date periods and month or quarter grouping use (`None`: the source has no dates).
    pub date: Option<&'static str>,
    pub fields: Cow<'static, [Field]>,
}

pub const SOURCES: &[Source] = &[
    Source {
        key: "invoices",
        label: "Invoices and credit notes",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            field("number", "Number", Kind::Text),
            choice("kind", "Type", &["invoice", "credit_note"]),
            choice("status", "Status", &["draft", "unpaid", "partial", "paid", "overdue", "written_off"]),
            CUSTOMER,
            CUSTOMER_ID,
            field("due_date", "Due date", Kind::Date),
            CURRENCY,
            field("net", "Net", Kind::Amount),
            field("vat", "VAT", Kind::Amount),
            field("total", "Total", Kind::Amount),
            NET_AED,
            VAT_AED,
            field("total_aed", "Total (AED)", Kind::Money),
            field("balance_aed", "Balance due (AED)", Kind::Money),
            field("days_overdue", "Days overdue", Kind::Number),
        ]),
    },
    Source {
        key: "expenses",
        label: "Expenses",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            grouping("supplier", "Supplier"),
            field("supplier_trn", "Supplier TRN", Kind::Text),
            field("number", "Document number", Kind::Text),
            field("description", "Description", Kind::Text),
            choice("category", "Category", &expenses::CATEGORIES),
            choice("treatment", "VAT treatment", &expenses::TREATMENTS),
            grouping("project", "Project"),
            CURRENCY,
            field("net", "Net", Kind::Amount),
            field("vat", "VAT", Kind::Amount),
            NET_AED,
            VAT_AED,
            RECOVERABLE,
            field("total_aed", "Total (AED)", Kind::Money),
            field("paid_date", "Paid on", Kind::Date),
        ]),
    },
    Source {
        key: "payments",
        label: "Payments received",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            field("number", "Invoice", Kind::Text),
            CUSTOMER,
            CUSTOMER_ID,
            grouping("method", "Method"),
            field("reference", "Reference", Kind::Text),
            CURRENCY,
            field("amount", "Amount", Kind::Amount),
            field("amount_aed", "Amount (AED)", Kind::Money),
        ]),
    },
    Source {
        key: "customers",
        label: "Customers",
        admin: false,
        date: None,
        fields: Cow::Borrowed(&[
            field("customer", "Customer", Kind::Text),
            CUSTOMER_ID,
            field("legal_name", "Legal name", Kind::Text),
            field("trn", "TRN", Kind::Text),
            field("email", "Email", Kind::Text),
            field("phone", "Phone", Kind::Text),
            grouping("emirate", "Emirate"),
            grouping("country", "Country"),
            field("invoices", "Invoices", Kind::Number),
            field("revenue_aed", "Revenue (AED)", Kind::Money),
            field("balance_aed", "Balance due (AED)", Kind::Money),
        ]),
    },
    Source {
        key: "postings",
        label: "Ledger postings",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            grouping("account", "Account"),
            field("account_name", "Account name", Kind::Text),
            choice("account_type", "Account type", &["asset", "liability", "equity", "income", "expense"]),
            grouping("origin", "Origin"),
            field("reference", "Reference", Kind::Text),
            field("memo", "Memo", Kind::Text),
            field("debit", "Debit", Kind::Money),
            field("credit", "Credit", Kind::Money),
            field("net", "Debit minus credit", Kind::Money),
        ]),
    },
    Source {
        key: "vat",
        label: "VAT lines",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            choice("side", "Side", &["output", "input"]),
            field("number", "Number", Kind::Text),
            grouping("party", "Customer or supplier"),
            CUSTOMER_ID,
            choice(
                "category",
                "VAT category",
                &[
                    "S",
                    "Z",
                    "E",
                    "O",
                    "AE",
                    "standard",
                    "zero",
                    "exempt",
                    "out_of_scope",
                    "reverse_charge",
                    "import_goods",
                ],
            ),
            field("taxable_aed", "Taxable amount (AED)", Kind::Money),
            VAT_AED,
            RECOVERABLE,
        ]),
    },
    Source {
        key: "time",
        label: "Projects and time",
        admin: false,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            DATE,
            grouping("project", "Project"),
            CUSTOMER,
            CUSTOMER_ID,
            grouping("member", "Member"),
            grouping("task", "Task"),
            field("description", "Description", Kind::Text),
            choice("status", "Status", &["unbilled", "billed", "non_billable", "running"]),
            field("hours", "Hours", Kind::Number),
            CURRENCY,
            field("value", "Billable value", Kind::Amount),
            field("cost_aed", "Cost (AED)", Kind::Money),
        ]),
    },
    Source {
        key: "payroll",
        label: "Payroll",
        admin: true,
        date: Some("date"),
        fields: Cow::Borrowed(&[
            field("date", "Month", Kind::Date),
            grouping("employee", "Employee"),
            choice("status", "Status", &["draft", "approved", "paid"]),
            field("basic", "Basic salary", Kind::Money),
            field("gross", "Gross pay", Kind::Money),
            field("deductions", "Deductions", Kind::Money),
            field("net", "Net pay", Kind::Money),
            field("employer_costs", "Employer costs", Kind::Money),
        ]),
    },
];

pub fn source(key: &str) -> Option<&'static Source> {
    SOURCES.iter().find(|s| s.key == key)
}

/// The custom fields' record type of a source (docs/CUSTOMIZATION.md).
fn custom_record(source: &str) -> Option<&'static str> {
    match source {
        "invoices" => Some("sales"),
        "expenses" => Some("purchase"),
        "customers" => Some("customer"),
        _ => None,
    }
}

/// A source with the company's custom fields as `cf.<key>` fields: numbers add up, dates group by month,
/// choices, yes/no and text group. Links are left out (ids, not names). The postings source has the company's tracking
/// dimensions as `dim.<id>` fields (B115), grouping by value name.
pub fn with_custom(src: &'static Source, defs: &crate::custom_fields::Defs, dims: &[Dimension]) -> Source {
    if src.key == "postings" {
        let mut fields = src.fields.to_vec();
        fields.extend(dims.iter().map(|d| Field {
            key: Cow::Owned(format!("dim.{}", d.id)),
            label: Cow::Owned(d.name.clone()),
            kind: Kind::Text,
            group: true,
            values: &[],
        }));
        return Source { fields: Cow::Owned(fields), ..src.clone() };
    }
    let Some(record) = custom_record(src.key) else { return src.clone() };
    let mut fields = src.fields.to_vec();
    for f in defs.of(record).filter(|f| f.kind != "link") {
        let kind = match f.kind.as_str() {
            "number" => Kind::Number,
            "date" => Kind::Date,
            _ => Kind::Text,
        };
        let group = ["text", "choice", "yes_no"].contains(&f.kind.as_str());
        fields.push(Field {
            key: Cow::Owned(format!("cf.{}", f.key)),
            label: Cow::Owned(f.label.clone()),
            kind,
            group,
            values: &[],
        });
    }
    Source { fields: Cow::Owned(fields), ..src.clone() }
}

/// Adds a record's custom field values to its row, by the kinds `with_custom` gave them.
fn add_custom(r: &mut Rec, src: &Source, values: &crate::custom_fields::Values) {
    for f in src.fields.iter().filter(|f| f.key.starts_with("cf.")) {
        let Some(v) = values.get(&f.key[3..]) else { continue };
        let text = crate::custom_fields::text(v);
        let cell = match f.kind {
            Kind::Number => text.parse().map_or(Cell::Empty, Cell::Num),
            Kind::Date => day(&text),
            _ => t(text),
        };
        r.insert(f.key.clone(), cell);
    }
}

fn field_of<'a>(src: &'a Source, key: &str) -> Option<&'a Field> {
    src.fields.iter().find(|f| f.key == key)
}

/// Relative periods, resolved on the day a report runs. `custom` uses `from` and `to`.
pub const PERIODS: &[&str] =
    &["all", "this_month", "last_month", "this_quarter", "last_quarter", "year_to_date", "last_year", "custom"];

/// First and last day of a relative period around `today`. Months and quarters are calendar ones;
/// years are financial years (`ledger::Years`), as in Budgets.
pub fn period_range(key: &str, today: Date, years: &ledger::Years) -> Option<(Date, Date)> {
    let month = today.replace_day(1).expect("day 1 exists");
    let quarter = add_months(month, -((i32::from(u8::from(today.month())) - 1) % 3));
    let year = years.start(today);
    let span = |start: Date, months: i32| (start, add_months(start, months) - Duration::days(1));
    match key {
        "this_month" => Some(span(month, 1)),
        "last_month" => Some(span(add_months(month, -1), 1)),
        "this_quarter" => Some(span(quarter, 3)),
        "last_quarter" => Some(span(add_months(quarter, -3), 3)),
        "year_to_date" => Some((year, today)),
        "last_year" => Some(years.before(today)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Filters {
    /// One of `PERIODS`; absent means all dates.
    pub period: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Customer ids.
    pub customer: Vec<String>,
    pub status: Vec<String>,
    pub category: Vec<String>,
    /// Account codes.
    pub account: Vec<String>,
    pub currency: Vec<String>,
}

impl Filters {
    /// Each value filter with the field it matches.
    fn lists(&self) -> [(&'static str, &'static str, &Vec<String>); 5] {
        [
            ("customer", "customer_id", &self.customer),
            ("status", "status", &self.status),
            ("category", "category", &self.category),
            ("account", "account", &self.account),
            ("currency", "currency", &self.currency),
        ]
    }

    fn range(&self, today: Date, years: &ledger::Years) -> Option<(Date, Date)> {
        match self.period.as_deref() {
            Some("custom") => Some((v::parse_date(self.from.as_deref()?)?, v::parse_date(self.to.as_deref()?)?)),
            Some(p) => period_range(p, today, years),
            None => None,
        }
    }
}

/// A total per group: `count`, or `sum` / `avg` of a numeric field.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Agg {
    pub func: String,
    pub field: Option<String>,
}

impl Agg {
    pub fn key(&self) -> String {
        match &self.field {
            Some(f) if self.func != "count" => format!("{}_{f}", self.func),
            _ => "count".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Sort {
    /// A column key of the result.
    pub field: String,
    pub desc: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Chart {
    /// "bar" or "line".
    pub kind: String,
    /// The key of a total column.
    pub column: String,
}

/// A saved report (sealed in `custom_reports.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Def {
    pub name: String,
    pub source: String,
    /// Fields listed one row per record, when not grouped.
    pub columns: Vec<String>,
    pub filters: Filters,
    /// "month", "quarter" or a grouping field of the source.
    pub group_by: Option<String>,
    pub aggregates: Vec<Agg>,
    pub sort: Option<Sort>,
    pub chart: Option<Chart>,
    /// The role of whoever last saved it, set by the server (absent on reports saved before it was kept).
    pub saved_by: Option<Role>,
    /// Whether payroll postings were in that saver's books, set by the server (absent: by `saved_by`'s role).
    pub saved_payroll: Option<bool>,
}

impl Def {
    /// The widest view of the books the report shows in a pack: its last saver's, so an edit by someone
    /// without payroll never makes an admin's pack carry payroll. Payroll reports were always saved by an
    /// owner or admin.
    pub fn saver(&self) -> Role {
        let payroll = source(&self.source).is_some_and(|s| s.admin);
        self.saved_by.unwrap_or(if payroll { Role::Admin } else { Role::Accountant })
    }

    /// Whether the last saver's books had payroll postings (`access::split`).
    pub fn saver_payroll(&self) -> bool {
        self.saved_payroll.unwrap_or(self.saver() >= Role::Admin)
    }
}

/// Checks a definition against its source's allow-list (with the company's custom fields) and the
/// member's role.
pub fn check(def: &Def, role: Role, custom: &crate::custom_fields::Defs, dims: &[Dimension]) -> AppResult<Source> {
    let src = with_custom(source(&def.source).ok_or_else(|| AppError::field("source", "invalid"))?, custom, dims);
    if src.admin && role < Role::Admin {
        return Err(AppError::forbidden());
    }
    let mut e = Errors::default();
    let usable = |k: &str| field_of(&src, k).filter(|f| f.kind != Kind::Id);
    if def.columns.len() > 20 {
        e.add("columns", "too_many");
    }
    for (i, c) in def.columns.iter().enumerate() {
        if usable(c).is_none() || def.columns[..i].contains(c) {
            e.add(format!("columns.{i}"), "invalid");
        }
    }
    if def.group_by.is_none() && def.columns.is_empty() {
        e.add("columns", "required");
    }
    let f = &def.filters;
    match f.period.as_deref() {
        None | Some("all") => {}
        Some(p) if !PERIODS.contains(&p) => e.add("filters.period", "invalid"),
        Some(_) if src.date.is_none() => e.add("filters.period", "not_supported"),
        Some("custom") => {
            let from = f.from.as_deref().and_then(v::parse_date);
            let to = f.to.as_deref().and_then(v::parse_date);
            if from.is_none() {
                e.add("filters.from", if f.from.is_none() { "required" } else { "invalid_date" });
            }
            if to.is_none() {
                e.add("filters.to", if f.to.is_none() { "required" } else { "invalid_date" });
            }
            if let (Some(from), Some(to)) = (from, to)
                && from > to
            {
                e.add("filters.to", "out_of_range");
            }
        }
        Some(_) => {}
    }
    for (name, key, values) in f.lists() {
        if values.is_empty() {
            continue;
        }
        if field_of(&src, key).is_none() {
            e.add(format!("filters.{name}"), "not_supported");
        } else if values.len() > 50 || values.iter().any(|x| x.chars().count() > 200) {
            e.add(format!("filters.{name}"), "too_many");
        }
    }
    let keys: Vec<String> = match &def.group_by {
        Some(g) => {
            let ok = match g.as_str() {
                "month" | "quarter" => src.date.is_some(),
                k => field_of(&src, k).is_some_and(|f| f.group),
            };
            if !ok {
                e.add("group_by", "invalid");
            }
            if def.aggregates.is_empty() {
                e.add("aggregates", "required");
            }
            if def.aggregates.len() > 6 {
                e.add("aggregates", "too_many");
            }
            for (i, a) in def.aggregates.iter().enumerate() {
                let numeric = a.field.as_deref().and_then(usable).is_some_and(|f| f.kind.numeric());
                let valid = match a.func.as_str() {
                    "count" => a.field.is_none(),
                    "sum" | "avg" => numeric,
                    _ => false,
                };
                if !valid || def.aggregates[..i].contains(a) {
                    e.add(format!("aggregates.{i}"), "invalid");
                }
            }
            std::iter::once(g.clone()).chain(def.aggregates.iter().map(Agg::key)).collect()
        }
        None => {
            if !def.aggregates.is_empty() {
                e.add("aggregates", "requires_group");
            }
            def.columns.clone()
        }
    };
    if let Some(s) = &def.sort
        && !keys.contains(&s.field)
    {
        e.add("sort.field", "invalid");
    }
    if let Some(c) = &def.chart {
        if def.group_by.is_none() {
            e.add("chart", "requires_group");
        } else if !["bar", "line"].contains(&c.kind.as_str()) {
            e.add("chart.kind", "invalid");
        } else if !def.aggregates.iter().any(|a| a.key() == c.column) {
            e.add("chart.column", "invalid");
        }
    }
    e.finish()?;
    Ok(src)
}

/// Trims the name and drops what a count never uses.
fn normalize(def: &mut Def) {
    def.name = def.name.trim().to_string();
    for a in def.aggregates.iter_mut().filter(|a| a.func == "count") {
        a.field = None;
    }
}

// ---------------------------------------------------------------------------
// The engine (pure)
// ---------------------------------------------------------------------------

/// One value of a record or result. Ordered (empty first) for sorting and grouping.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    Empty,
    Text(String),
    Date(Date),
    Num(Decimal),
}

impl Cell {
    pub fn text(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(s) => s.clone(),
            Cell::Date(d) => d.to_string(),
            Cell::Num(n) => n.to_string(),
        }
    }

    fn num(&self) -> Option<Decimal> {
        if let Cell::Num(n) = self { Some(*n) } else { None }
    }
}

impl Serialize for Cell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Cell::Empty => s.serialize_none(),
            Cell::Text(t) => s.serialize_str(t),
            Cell::Date(d) => s.collect_str(d),
            Cell::Num(n) => Serialize::serialize(n, s),
        }
    }
}

/// One record of a source, by field key.
pub type Rec = HashMap<Cow<'static, str>, Cell>;

fn rec<const N: usize>(cells: [(&'static str, Cell); N]) -> Rec {
    cells.into_iter().map(|(k, v)| (Cow::Borrowed(k), v)).collect()
}

fn t(s: impl Into<String>) -> Cell {
    let s = s.into();
    if s.is_empty() { Cell::Empty } else { Cell::Text(s) }
}

fn opt(s: &Option<String>) -> Cell {
    s.as_deref().map_or(Cell::Empty, t)
}

fn day(s: &str) -> Cell {
    v::parse_date(s).map_or(Cell::Empty, Cell::Date)
}

fn n(d: Decimal) -> Cell {
    Cell::Num(d)
}

#[derive(Serialize, Clone, Debug)]
pub struct Column {
    pub key: String,
    /// The source field, or "month" / "quarter" for a time grouping, or "count".
    pub field: String,
    /// "sum", "count" or "avg" for totals.
    pub func: Option<String>,
    pub kind: Kind,
    /// English.
    pub label: String,
}

#[derive(Serialize, Debug)]
pub struct Output {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    /// Over every filtered record: sums, counts and overall averages.
    pub totals: Option<Vec<Cell>>,
    /// Rows before the limit.
    pub count: usize,
    pub truncated: bool,
    /// The period the date filter resolved to.
    pub from: Option<String>,
    pub to: Option<String>,
}

fn keep(src: &Source, f: &Filters, range: Option<(Date, Date)>, r: &Rec) -> bool {
    if let (Some((from, to)), Some(date)) = (range, src.date)
        && !matches!(r.get(date), Some(Cell::Date(d)) if *d >= from && *d <= to)
    {
        return false;
    }
    f.lists()
        .iter()
        .all(|(_, key, values)| values.is_empty() || matches!(r.get(*key), Some(Cell::Text(s)) if values.contains(s)))
}

/// Records in one currency (or a source without currencies): amounts in own currency add up.
fn one_currency(recs: &[&Rec]) -> bool {
    recs.windows(2).all(|w| w[0].get("currency") == w[1].get("currency"))
}

fn aggregate(src: &Source, a: &Agg, recs: &[&Rec]) -> Cell {
    let f = a.field.as_deref().and_then(|k| field_of(src, k));
    if a.func == "count" || f.is_none() {
        return n(Decimal::from(recs.len()));
    }
    let f = f.expect("checked above");
    if f.kind == Kind::Amount && !one_currency(recs) {
        return Cell::Empty; // dirhams and dollars do not add up
    }
    let values: Vec<Decimal> = recs.iter().filter_map(|r| r.get(&*f.key).and_then(Cell::num)).collect();
    let sum: Decimal = values.iter().sum();
    match (a.func.as_str(), values.len()) {
        ("sum", _) if f.kind == Kind::Number => n(sum),
        ("sum", _) => n(round2(sum)),
        (_, 0) => Cell::Empty,
        (_, len) => n(round2(sum / Decimal::from(len))),
    }
}

fn group_key(src: &Source, g: &str, r: &Rec) -> Cell {
    let date = src.date.and_then(|f| if let Some(Cell::Date(d)) = r.get(f) { Some(*d) } else { None });
    match (g, date) {
        ("month", Some(d)) => t(format!("{:04}-{:02}", d.year(), u8::from(d.month()))),
        ("quarter", Some(d)) => t(format!("{:04}-Q{}", d.year(), (u8::from(d.month()) - 1) / 3 + 1)),
        ("month" | "quarter", None) => Cell::Empty,
        // Accounts group under "code name", as the chart of accounts shows them.
        ("account", _) => match (r.get("account"), r.get("account_name")) {
            (Some(Cell::Text(code)), Some(Cell::Text(name))) if code != name => t(format!("{code} {name}")),
            (code, _) => code.cloned().unwrap_or(Cell::Empty),
        },
        (key, _) => r.get(key).cloned().unwrap_or(Cell::Empty),
    }
}

type Table = (Vec<Column>, Vec<Vec<Cell>>, Option<Vec<Cell>>);

fn grouped(src: &Source, def: &Def, g: &str, kept: &[&Rec]) -> Table {
    let mut groups: BTreeMap<Cell, Vec<&Rec>> = BTreeMap::new();
    for r in kept {
        groups.entry(group_key(src, g, r)).or_default().push(r);
    }
    let label = match g {
        "month" => "Month",
        "quarter" => "Quarter",
        key => field_of(src, key).map_or(key, |f| &f.label),
    };
    let mut columns =
        vec![Column { key: g.into(), field: g.into(), func: None, kind: Kind::Text, label: label.into() }];
    for a in &def.aggregates {
        let f = a.field.as_deref().and_then(|k| field_of(src, k)).filter(|_| a.func != "count");
        let (kind, label) = match f {
            None => (Kind::Number, "Count".to_string()),
            Some(f) if a.func == "sum" => (f.kind, format!("Sum of {}", f.label)),
            Some(f) => (f.kind, format!("Average of {}", f.label)),
        };
        let key = f.map_or("count", |f| &f.key);
        columns.push(Column { key: a.key(), field: key.into(), func: Some(a.func.clone()), kind, label });
    }
    let row = |key: Cell, recs: &[&Rec]| -> Vec<Cell> {
        std::iter::once(key).chain(def.aggregates.iter().map(|a| aggregate(src, a, recs))).collect()
    };
    let rows = groups.into_iter().map(|(k, recs)| row(k, &recs)).collect();
    (columns, rows, Some(row(t("Total"), kept)))
}

fn listed(src: &Source, def: &Def, kept: &[&Rec]) -> Table {
    let fields: Vec<&Field> = def.columns.iter().filter_map(|c| field_of(src, c)).collect();
    let columns = fields
        .iter()
        .map(|f| Column {
            key: f.key.to_string(),
            field: f.key.to_string(),
            func: None,
            kind: f.kind,
            label: f.label.to_string(),
        })
        .collect();
    let rows =
        kept.iter().map(|r| fields.iter().map(|f| r.get(&*f.key).cloned().unwrap_or(Cell::Empty)).collect()).collect();
    let sum = |f: &Field| match f.kind {
        Kind::Money => n(round2(kept.iter().filter_map(|r| r.get(&*f.key).and_then(Cell::num)).sum())),
        Kind::Amount if one_currency(kept) => {
            n(round2(kept.iter().filter_map(|r| r.get(&*f.key).and_then(Cell::num)).sum()))
        }
        _ => Cell::Empty,
    };
    let totals = fields.iter().any(|f| matches!(f.kind, Kind::Money | Kind::Amount)).then(|| {
        let mut row: Vec<Cell> = fields.iter().map(|f| sum(f)).collect();
        if row[0] == Cell::Empty {
            row[0] = t("Total");
        }
        row
    });
    (columns, rows, totals)
}

/// Filters, groups, totals and sorts `recs` by a checked definition; at most `limit` rows.
pub fn query(src: &Source, def: &Def, recs: &[Rec], range: Option<(Date, Date)>, limit: usize) -> Output {
    let mut kept: Vec<&Rec> = recs.iter().filter(|r| keep(src, &def.filters, range, r)).collect();
    if let Some(date) = src.date {
        kept.sort_by(|a, b| b.get(date).cmp(&a.get(date))); // newest first unless sorted otherwise
    }
    let (columns, mut rows, totals) = match def.group_by.as_deref() {
        Some(g) => grouped(src, def, g, &kept),
        None => listed(src, def, &kept),
    };
    if let Some(s) = &def.sort
        && let Some(i) = columns.iter().position(|c| c.key == s.field)
    {
        rows.sort_by(|a, b| if s.desc { b[i].cmp(&a[i]) } else { a[i].cmp(&b[i]) });
    }
    let count = rows.len();
    rows.truncate(limit);
    Output {
        columns,
        rows,
        totals,
        count,
        truncated: count > limit,
        from: range.map(|r| r.0.to_string()),
        to: range.map(|r| r.1.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Records of each source (decrypted with the company key, filtered by role as elsewhere)
// ---------------------------------------------------------------------------

fn customer_cell(id: Option<Uuid>) -> Cell {
    id.map_or(Cell::Empty, |id| t(id.to_string()))
}

fn invoice_rec(s: &invoices::Stored, customers: &HashMap<Uuid, Customer>, today: Date) -> Rec {
    // Balance, status and due date as the invoice list and the ageing have them today.
    let tot = s.totals_by(today);
    let fx = s.doc.fx();
    let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
    let status = if !s.issued() {
        "draft"
    } else if s.overdue(&tot, today) {
        "overdue"
    } else {
        s.payment_status(&tot)
    };
    let due = s.doc.due_on(tot.due, today);
    let late = due.filter(|_| status == "overdue").map_or(0, |d| (today - d).whole_days());
    let (net_aed, vat_aed) = s.doc.booked_aed();
    rec([
        ("date", day(&s.doc.input.issue_date)),
        ("number", opt(&s.number)),
        ("kind", t(&s.kind)),
        ("status", t(status)),
        ("customer", t(s.customer_name(customers))),
        ("customer_id", customer_cell(s.doc.input.customer_id)),
        ("due_date", due.map_or(Cell::Empty, Cell::Date)),
        ("currency", t(&s.doc.input.currency)),
        ("net", n(sign * tot.tax_exclusive)),
        ("vat", n(sign * tot.tax_total)),
        ("total", n(sign * tot.tax_inclusive)),
        // As posted: our revenue and VAT (none on an agent's invoice; a margin sale's VAT on its margins).
        ("net_aed", n(sign * net_aed)),
        ("vat_aed", n(sign * vat_aed)),
        ("total_aed", n(sign * tot.tax_inclusive_aed)),
        ("balance_aed", n(if s.issued() { sign * round2(tot.due * fx) } else { round2(Decimal::ZERO) })),
        ("days_overdue", n(Decimal::from(late))),
    ])
}

async fn records(st: &AppState, ctx: &CompanyCtx, src: &Source) -> AppResult<Vec<Rec>> {
    let today = invoices::today();
    let project_names = async || -> AppResult<HashMap<Uuid, projects::Project>> {
        Ok(projects::load_projects(st, ctx).await?.into_iter().map(|p| (p.id, p)).collect())
    };
    Ok(match src.key {
        "invoices" => {
            let customers = invoices::customer_map(st, ctx).await?;
            let all = invoices::load_all(st, ctx).await?;
            all.iter()
                .map(|s| {
                    let mut r = invoice_rec(s, &customers, today);
                    add_custom(&mut r, src, &s.doc.input.custom_fields);
                    r
                })
                .collect()
        }
        "expenses" => {
            let projects = project_names().await?;
            // A row per purchase line: each has its own category, treatment and project. Paid: a bill once its payments
            // settled it, else when bought.
            expenses::load_range(st, ctx, None, None)
                .await?
                .iter()
                .flat_map(|e| {
                    let paid = e.settled_on();
                    e.data.parts().into_iter().map(move |x| (x, paid))
                })
                .map(|(x, paid)| {
                    let (x, tot) = (&x, x.totals());
                    let sign = if x.credit_note { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
                    let project = x.project_id.and_then(|id| projects.get(&id));
                    let mut r = rec([
                        ("date", day(&x.date)),
                        ("supplier", t(&x.supplier_name)),
                        ("supplier_trn", opt(&x.supplier_trn)),
                        ("number", opt(&x.document_number)),
                        ("description", t(&x.description)),
                        ("category", t(&x.category)),
                        ("treatment", t(&x.treatment)),
                        ("project", project.map_or(Cell::Empty, |p| t(&p.data.name))),
                        ("currency", t(&x.currency)),
                        ("net", n(sign * x.net_amount)),
                        ("vat", n(sign * x.vat_amount)),
                        ("net_aed", n(tot.net_aed)),
                        ("vat_aed", n(tot.vat_aed)),
                        ("recoverable_vat_aed", n(tot.recoverable_vat_aed)),
                        ("total_aed", n(tot.total_aed)),
                        ("paid_date", paid.map_or(Cell::Empty, Cell::Date)),
                    ]);
                    add_custom(&mut r, src, &x.custom_fields);
                    r
                })
                .collect()
        }
        "payments" => {
            let customers = invoices::customer_map(st, ctx).await?;
            let rules_from = ledger::rules(st, ctx).await?.settled;
            let mut out = Vec::new();
            for s in invoices::load_all(st, ctx).await?.iter().filter(|s| s.issued() && s.kind == "invoice") {
                // Use the money leg including settlement FX and rounding (IAS 21.28). Applications
                // of credit and the synthetic payment in an opening balance moved no money here.
                for (p, (_, money)) in s.doc.payments.iter().zip(ledger::invoice_values(s, rules_from)) {
                    if p.applied_with.is_some()
                        || s.imported.is_some_and(|cut| v::parse_date(&p.date).is_none_or(|d| d <= cut))
                    {
                        continue;
                    }
                    out.push(rec([
                        ("date", day(&p.date)),
                        ("number", opt(&s.number)),
                        ("customer", t(s.customer_name(&customers))),
                        ("customer_id", customer_cell(s.doc.input.customer_id)),
                        ("method", t(&p.method)),
                        ("reference", opt(&p.reference)),
                        ("currency", t(&s.doc.input.currency)),
                        ("amount", n(p.amount)),
                        ("amount_aed", n(money)),
                    ]));
                }
            }
            out
        }
        "customers" => {
            // Issued invoices count, revenue net of VAT and credit notes as sales post it (a fixed asset sold is other
            // income, not revenue), open balance less open credit notes.
            let mut stats: HashMap<Uuid, (u32, Decimal, Decimal)> = HashMap::new();
            for s in invoices::load_all(st, ctx).await?.iter().filter(|s| s.issued()) {
                let Some(id) = s.doc.input.customer_id else { continue };
                let (tot, fx) = (s.totals_by(today), s.doc.fx());
                let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
                let e = stats.entry(id).or_default();
                e.0 += u32::from(s.kind == "invoice");
                e.2 += sign * round2(tot.due * fx);
                if s.imported.is_none() {
                    e.1 += sign * s.doc.revenue_aed();
                }
            }
            crate::customers::load_all(&st.db, ctx)
                .await?
                .iter()
                .map(|c| {
                    let (count, revenue, balance) = stats.get(&c.id).copied().unwrap_or_default();
                    let mut r = rec([
                        ("customer", t(&c.data.name)),
                        ("customer_id", t(c.id.to_string())),
                        ("legal_name", opt(&c.data.legal_name)),
                        ("trn", opt(&c.data.trn)),
                        ("email", opt(&c.data.email)),
                        ("phone", opt(&c.data.phone)),
                        ("emirate", opt(&c.data.address.emirate)),
                        ("country", t(&c.data.address.country)),
                        ("invoices", n(Decimal::from(count))),
                        ("revenue_aed", n(round2(revenue))),
                        ("balance_aed", n(round2(balance))),
                    ]);
                    add_custom(&mut r, src, &c.data.custom_fields);
                    r
                })
                .collect()
        }
        "postings" => {
            // Payroll postings only for members who see them (`access::split`), as in every ledger report.
            let books = Books::load(st, ctx).await?;
            let settings = ledger::settings(st, ctx).await?;
            let (basis, dims) = (settings.basis, settings.dimensions);
            let name = |v: &Uuid| dims.iter().flat_map(|d| &d.values).find(|x| x.id == *v).map(|x| x.name.clone());
            let values: Vec<(Uuid, Vec<Uuid>)> = dims.iter().map(|d| (d.id, d.value_ids())).collect();
            let mut out = Vec::new();
            for p in books.postings(basis) {
                for l in &p.lines {
                    let a = books.account(&l.account);
                    let kind = match a.kind {
                        AccountType::Asset => "asset",
                        AccountType::Liability => "liability",
                        AccountType::Equity => "equity",
                        AccountType::Income => "income",
                        AccountType::Expense => "expense",
                    };
                    // A line shared between values of a dimension (rent 60/40) is a row per value with its share; a
                    // line splits in one dimension at most, so grouping by any dimension adds up as its report does.
                    let shared = values.iter().find(|(_, of)| l.dims.keys().filter(|v| of.contains(v)).count() > 1);
                    let parts: Vec<(Option<Uuid>, Decimal, Decimal)> = match shared {
                        Some((_, of)) => {
                            let credits = crate::dimensions::split(l.credit, &l.dims, of);
                            crate::dimensions::split(l.debit, &l.dims, of)
                                .into_iter()
                                .zip(credits)
                                .map(|((v, debit), (_, credit))| (v, debit, credit))
                                .collect()
                        }
                        None => vec![(None, l.debit, l.credit)],
                    };
                    for (value, debit, credit) in parts {
                        let mut r = rec([
                            ("date", Cell::Date(p.date)),
                            ("account", t(&l.account)),
                            ("account_name", t(a.name.clone())),
                            ("account_type", t(kind)),
                            ("origin", t(p.source)),
                            ("reference", t(&p.reference)),
                            ("memo", t(&p.memo)),
                            ("debit", n(debit)),
                            ("credit", n(credit)),
                            ("net", n(debit - credit)),
                        ]);
                        for (id, of) in &values {
                            let v = match shared {
                                Some((s, _)) if s == id => value,
                                _ => l.dims.keys().find(|v| of.contains(v)).copied(),
                            };
                            r.insert(Cow::Owned(format!("dim.{id}")), v.and_then(|v| name(&v)).map_or(Cell::Empty, t));
                        }
                        out.push(r);
                    }
                }
            }
            out
        }
        "vat" => {
            // As the VAT return counts them: issued documents by tax point, booked expenses by date,
            // without documents brought over from another app (reported in its returns).
            let customers = invoices::customer_map(st, ctx).await?;
            let mut out = Vec::new();
            // An agent's invoices are in its principal's return; a margin sale is taxed on its margins.
            let ours = |s: &&invoices::Stored| s.issued() && s.imported.is_none() && !s.doc.input.agent();
            for s in invoices::load_all(st, ctx).await?.iter().filter(ours) {
                let (fx, date) = (s.doc.fx(), filings::tax_date(s).map_or(Cell::Empty, Cell::Date));
                let sign = if s.kind == "credit_note" { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
                let tot = s.doc.totals();
                for b in tot.breakdown {
                    let margin_vat = if b.category == crate::calc::MARGIN { tot.margin_vat_aed } else { Decimal::ZERO };
                    out.push(rec([
                        ("date", date.clone()),
                        ("side", t("output")),
                        ("number", opt(&s.number)),
                        ("party", t(s.customer_name(&customers))),
                        ("customer_id", customer_cell(s.doc.input.customer_id)),
                        ("category", t(&b.category)),
                        ("taxable_aed", n(sign * (round2(b.taxable * fx) - margin_vat))),
                        ("vat_aed", n(sign * (round2(b.tax * fx) + margin_vat))),
                        ("recoverable_vat_aed", n(round2(Decimal::ZERO))),
                    ]));
                }
            }
            for e in expenses::load_range(st, ctx, None, None).await?.iter().filter(|e| e.imported.is_none()) {
                for x in e.data.parts() {
                    let tot = x.totals();
                    out.push(rec([
                        ("date", x.tax_point().map_or(Cell::Empty, Cell::Date)),
                        ("side", t("input")),
                        ("number", opt(&x.document_number)),
                        ("party", t(&x.supplier_name)),
                        ("category", t(&x.treatment)),
                        ("taxable_aed", n(x.vat_base_aed())),
                        ("vat_aed", n(tot.vat_aed)),
                        ("recoverable_vat_aed", n(tot.recoverable_vat_aed)),
                    ]));
                }
            }
            out
        }
        "time" => {
            let (projects, customers) = (project_names().await?, invoices::customer_map(st, ctx).await?);
            let names = projects::member_names(st, ctx).await?;
            projects::load_entries(st, ctx, None)
                .await?
                .iter()
                .map(|e| {
                    let p = projects.get(&e.project_id);
                    let customer = p.and_then(|p| p.data.customer_id);
                    let status = if e.running_since.is_some() {
                        "running"
                    } else if !e.data.billable {
                        "non_billable"
                    } else if e.invoice_id.is_some() {
                        "billed"
                    } else {
                        "unbilled"
                    };
                    rec([
                        ("date", day(&e.data.date)),
                        ("project", p.map_or(Cell::Empty, |p| t(&p.data.name))),
                        (
                            "customer",
                            customer.and_then(|id| customers.get(&id)).map_or(Cell::Empty, |c| t(&c.data.name)),
                        ),
                        ("customer_id", customer_cell(customer)),
                        ("member", e.user_id.and_then(|u| names.get(&u)).map_or(Cell::Empty, t)),
                        ("task", opt(&e.data.task)),
                        ("description", opt(&e.data.description)),
                        ("status", t(status)),
                        ("hours", n((Decimal::from(e.data.minutes) / Decimal::from(60)).round_dp(2))),
                        ("currency", p.map_or(Cell::Empty, |p| t(&p.data.currency))),
                        ("value", n(e.data.value())),
                        ("cost_aed", n(e.data.cost())),
                    ])
                })
                .collect()
        }
        "payroll" => payroll::report_lines(st, ctx)
            .await?
            .into_iter()
            .map(|(month, status, l)| {
                rec([
                    ("date", Cell::Date(month)),
                    ("employee", t(&l.name)),
                    ("status", t(status)),
                    ("basic", n(l.basic)),
                    ("gross", n(l.gross())),
                    ("deductions", n(l.deductions)),
                    ("net", n(l.net())),
                    ("employer_costs", n(l.employer_costs)),
                ])
            })
            .collect(),
        _ => Vec::new(),
    })
}

/// Runs a definition for this member: checked against the allow-list and their role, over their
/// records, with relative periods resolved today.
pub async fn execute(st: &AppState, ctx: &CompanyCtx, def: &Def, limit: usize) -> AppResult<Output> {
    let dims = crate::dimensions::load(st, ctx).await?;
    let src = check(def, ctx.role, &crate::custom_fields::load(st, ctx).await?, &dims)?;
    let range = def.filters.range(invoices::today(), &ledger::years(st, ctx).await?);
    Ok(query(&src, def, &records(st, ctx, &src).await?, range, limit))
}

/// The result as a table for CSV, XLSX and PDF, with the totals as a last, bold row.
pub fn to_sheet(title: &str, out: &Output) -> Sheet {
    let mut rows: Vec<Vec<String>> = out.rows.iter().map(|r| r.iter().map(Cell::text).collect()).collect();
    let mut strong = Vec::new();
    if let Some(totals) = &out.totals {
        strong.push(rows.len());
        rows.push(totals.iter().map(Cell::text).collect());
    }
    let mut note = match (&out.from, &out.to) {
        (Some(from), Some(to)) => format!("{from} – {to}"),
        _ => "All dates".to_string(),
    };
    if out.truncated {
        note += &format!(" · first {} of {} rows", out.rows.len(), out.count);
    }
    Sheet {
        title: title.to_string(),
        note,
        header: out.columns.iter().map(|c| c.label.clone()).collect(),
        numeric: out.columns.iter().map(|c| c.kind.numeric()).collect(),
        rows,
        strong,
    }
}

// ---------------------------------------------------------------------------
// Saved reports
// ---------------------------------------------------------------------------

pub struct Saved {
    pub id: Uuid,
    pub def: Def,
    pub updated_at: OffsetDateTime,
}

impl Saved {
    fn to_json(&self) -> Value {
        let mut out = serde_json::to_value(&self.def).expect("definition serialises");
        out["id"] = json!(self.id);
        out["updated_at"] = json!(rfc3339(self.updated_at));
        out
    }
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Saved>> {
    let rows = sqlx::query("SELECT id, data, updated_at FROM custom_reports WHERE company_id = $1 ORDER BY created_at")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let def = open_doc(&ctx.dek, "custom_reports", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok(Saved { id, def, updated_at: r.get("updated_at") })
        })
        .collect()
}

/// Payroll reports exist only for owners and admins.
pub fn allowed(def: &Def, role: Role) -> bool {
    role >= Role::Admin || source(&def.source).is_none_or(|s| !s.admin)
}

/// A saved report this member may use.
async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Saved> {
    let saved = load_all(st, ctx).await?.into_iter().find(|s| s.id == id).ok_or_else(AppError::not_found)?;
    if !allowed(&saved.def, ctx.role) {
        return Err(AppError::not_found());
    }
    Ok(saved)
}

async fn validate(st: &AppState, def: &mut Def, ctx: &CompanyCtx) -> AppResult<()> {
    normalize(def);
    (def.saved_by, def.saved_payroll) = (Some(ctx.role), Some(ctx.payroll_totals));
    if def.name.is_empty() || def.name.chars().count() > 100 {
        return Err(AppError::field("name", if def.name.is_empty() { "required" } else { "too_long" }));
    }
    let dims = crate::dimensions::load(st, ctx).await?;
    check(def, ctx.role, &crate::custom_fields::load(st, ctx).await?, &dims).map(|_| ())
}

async fn store(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    def: &Def,
    new: bool,
    seen: Option<OffsetDateTime>,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    if !new {
        v::hold_seen(&mut tx, "custom_reports", ctx.id, id, seen).await?;
    }
    let data = seal_doc(&ctx.dek, "custom_reports", id, def);
    let done = if new {
        sqlx::query("INSERT INTO custom_reports (id, company_id, data) VALUES ($1, $2, $3)")
    } else {
        sqlx::query("UPDATE custom_reports SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
    }
    .bind(id)
    .bind(ctx.id)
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

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let all = load_all(&st, &ctx).await?;
    Ok(Json(all.iter().filter(|s| allowed(&s.def, ctx.role)).map(Saved::to_json).collect()))
}

/// The allow-list, for the builder.
async fn sources_route(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let custom = crate::custom_fields::load(&st, &ctx).await?;
    let dims = crate::dimensions::load(&st, &ctx).await?;
    let sources: Vec<Value> = SOURCES
        .iter()
        .map(|s| {
            let s = with_custom(s, &custom, &dims);
            let fields: Vec<Value> = s
                .fields
                .iter()
                .map(
                    |f| json!({ "key": f.key, "label": f.label, "kind": f.kind, "group": f.group, "values": f.values }),
                )
                .collect();
            json!({ "key": s.key, "label": s.label, "admin": s.admin, "allowed": !s.admin || ctx.role >= Role::Admin,
                    "date": s.date.is_some(), "fields": fields })
        })
        .collect();
    Ok(Json(json!({ "periods": PERIODS, "sources": sources, "max_rows": MAX_ROWS, "preview_rows": PREVIEW_ROWS })))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(mut def): Input<Def>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    validate(&st, &mut def, &ctx).await?;
    let id = Uuid::now_v7();
    store(&st, &ctx, id, &def, true, None).await?;
    ctx.audit(&st.db, "custom_report.created", json!({ "report_id": id })).await;
    Ok((StatusCode::CREATED, Json(load(&st, &ctx, id).await?.to_json())).into_response())
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(load(&st, &ctx, id).await?.to_json()))
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut def, seen): Edit<Def>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    load(&st, &ctx, id).await?;
    validate(&st, &mut def, &ctx).await?;
    store(&st, &ctx, id, &def, false, seen).await?;
    ctx.audit(&st.db, "custom_report.updated", json!({ "report_id": id })).await;
    Ok(Json(load(&st, &ctx, id).await?.to_json()))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    load(&st, &ctx, id).await?;
    // Management packs that list it skip it from now on.
    sqlx::query("DELETE FROM custom_reports WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    ctx.audit(&st.db, "custom_report.deleted", json!({ "report_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The builder's live preview of an unsaved definition.
async fn preview(State(st): State<AppState>, ctx: CompanyCtx, Input(mut def): Input<Def>) -> AppResult<Json<Output>> {
    ctx.require(Role::Viewer)?;
    normalize(&mut def);
    Ok(Json(execute(&st, &ctx, &def, PREVIEW_ROWS).await?))
}

async fn run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Output>> {
    let saved = load(&st, &ctx, id).await?;
    Ok(Json(execute(&st, &ctx, &saved.def, MAX_ROWS).await?))
}

/// An ASCII file name (header-safe) from the report name, with today's date.
pub fn file_name(name: &str) -> String {
    let base: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let base = base.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    format!("{}-{}", if base.is_empty() { "report" } else { &base }, invoices::today())
}

pub async fn render_pdf(company: String, title: String, sheets: Vec<Sheet>) -> AppResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || pdf::tables(&company, &title, &sheets))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::internal)
}

#[derive(Deserialize)]
struct ExportQuery {
    format: String,
}

async fn export(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ExportQuery>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    if !["csv", "xlsx", "pdf"].contains(&q.format.as_str()) {
        return Err(AppError::field("format", "invalid"));
    }
    let saved = load(&st, &ctx, id).await?;
    let out = execute(&st, &ctx, &saved.def, MAX_ROWS).await?;
    let sheet = to_sheet(&saved.def.name, &out);
    let file = format!("{}.{}", file_name(&saved.def.name), q.format);
    let response = match q.format.as_str() {
        "csv" => {
            let header: Vec<&str> = sheet.header.iter().map(String::as_str).collect();
            let rows = sheet.rows.iter().map(|r| r.iter().map(|c| Value::String(c.clone())).collect());
            io::download("text/csv; charset=utf-8", file, io::csv(&header, rows))
        }
        "xlsx" => io::download(io::XLSX_TYPE, file, io::xlsx(&[sheet])),
        _ => {
            let company = ctx.profile(&st.db).await?.display_name().to_string();
            io::download("application/pdf", file, render_pdf(company, saved.def.name.clone(), vec![sheet]).await?)
        }
    };
    ctx.audit(&st.db, "custom_report.exported", json!({ "report_id": id, "format": q.format })).await;
    Ok(response)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/custom-reports", get(list).post(create))
        .route("/api/companies/{cid}/custom-reports/sources", get(sources_route))
        .route("/api/companies/{cid}/custom-reports/preview", post(preview))
        .route("/api/companies/{cid}/custom-reports/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/custom-reports/{id}/run", get(run))
        .route("/api/companies/{cid}/custom-reports/{id}/export", get(export))
}

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "custom_reports.data",
    aad: "custom_reports",
    select: "SELECT id, data FROM custom_reports WHERE company_id = $1",
    update: "UPDATE custom_reports SET data = $2 WHERE id = $1",
}];

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn inv(date: &str, customer: &str, status: &str, currency: &str, net: &str, net_aed: &str) -> Rec {
        rec([
            ("date", day(date)),
            ("number", t(format!("INV-{date}"))),
            ("customer", t(customer)),
            ("customer_id", t(format!("id-{customer}"))),
            ("status", t(status)),
            ("currency", t(currency)),
            ("net", n(dec(net))),
            ("net_aed", n(dec(net_aed))),
        ])
    }

    fn def(source: &str) -> Def {
        Def { name: "R".into(), source: source.into(), ..Default::default() }
    }

    fn agg(func: &str, field: Option<&str>) -> Agg {
        Agg { func: func.into(), field: field.map(str::to_string) }
    }

    #[test]
    fn relative_periods() {
        let today = date!(2026 - 12 - 11);
        assert_eq!(
            period_range("this_month", today, &ledger::Years::ending(12)),
            Some((date!(2026 - 12 - 01), date!(2026 - 12 - 31)))
        );
        assert_eq!(
            period_range("last_month", date!(2027 - 01 - 01), &ledger::Years::ending(12)),
            Some((date!(2026 - 12 - 01), date!(2026 - 12 - 31)))
        );
        assert_eq!(
            period_range("this_quarter", today, &ledger::Years::ending(12)),
            Some((date!(2026 - 10 - 01), date!(2026 - 12 - 31)))
        );
        assert_eq!(
            period_range("last_quarter", date!(2027 - 02 - 10), &ledger::Years::ending(12)),
            Some((date!(2026 - 10 - 01), date!(2026 - 12 - 31)))
        );
        assert_eq!(
            period_range("last_quarter", date!(2026 - 06 - 30), &ledger::Years::ending(12)),
            Some((date!(2026 - 01 - 01), date!(2026 - 03 - 31)))
        );
        assert_eq!(
            period_range("year_to_date", today, &ledger::Years::ending(12)),
            Some((date!(2026 - 01 - 01), today))
        );
        // A financial year ending in March: the year to date starts in April.
        assert_eq!(
            period_range("year_to_date", today, &ledger::Years::ending(3)),
            Some((date!(2026 - 04 - 01), today))
        );
        assert_eq!(
            period_range("last_year", today, &ledger::Years::ending(3)),
            Some((date!(2025 - 04 - 01), date!(2026 - 03 - 31)))
        );
        assert_eq!(period_range("all", today, &ledger::Years::ending(12)), None);
        let custom = Filters {
            period: Some("custom".into()),
            from: Some("2026-02-01".into()),
            to: Some("2026-02-28".into()),
            ..Default::default()
        };
        assert_eq!(
            custom.range(today, &ledger::Years::ending(12)),
            Some((date!(2026 - 02 - 01), date!(2026 - 02 - 28)))
        );
    }

    #[test]
    fn filters_group_and_total() {
        let src = source("invoices").unwrap();
        let recs = vec![
            inv("2026-01-05", "Oasis", "paid", "AED", "1000.00", "1000.00"),
            inv("2026-01-20", "Falcon", "unpaid", "USD", "100.00", "367.25"),
            inv("2026-02-03", "Oasis", "overdue", "AED", "500.00", "500.00"),
            inv("2026-04-01", "Oasis", "paid", "AED", "9.00", "9.00"),
            inv("2026-02-10", "Gulf", "draft", "AED", "70.00", "70.00"),
        ];
        let mut d = def("invoices");
        d.group_by = Some("month".into());
        d.aggregates =
            vec![agg("count", None), agg("sum", Some("net_aed")), agg("avg", Some("net_aed")), agg("sum", Some("net"))];
        d.filters.status = vec!["paid".into(), "unpaid".into(), "overdue".into()];
        let range = Some((date!(2026 - 01 - 01), date!(2026 - 03 - 31)));
        check(&d, Role::Viewer, &Default::default(), &[]).unwrap();
        let out = query(src, &d, &recs, range, 100);
        let keys: Vec<&str> = out.columns.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["month", "count", "sum_net_aed", "avg_net_aed", "sum_net"]);
        assert_eq!(out.rows.len(), 2, "April is outside the period, the draft is filtered out");
        assert_eq!(out.rows[0], vec![t("2026-01"), n(dec("2")), n(dec("1367.25")), n(dec("683.63")), Cell::Empty]);
        assert_eq!(out.rows[1], vec![t("2026-02"), n(dec("1")), n(dec("500.00")), n(dec("500.00")), n(dec("500.00"))]);
        let totals = out.totals.unwrap();
        assert_eq!(
            (totals[1].clone(), totals[2].clone(), totals[4].clone()),
            (n(dec("3")), n(dec("1867.25")), Cell::Empty)
        );

        // By customer, largest first, filtered to one customer id.
        d.group_by = Some("customer".into());
        d.aggregates = vec![agg("sum", Some("net_aed"))];
        d.filters.status.clear();
        d.sort = Some(Sort { field: "sum_net_aed".into(), desc: true });
        let out = query(src, &d, &recs, None, 100);
        assert_eq!(out.rows.iter().map(|r| r[0].text()).collect::<Vec<_>>(), ["Oasis", "Falcon", "Gulf"]);
        d.filters.customer = vec!["id-Falcon".into()];
        assert_eq!(query(src, &d, &recs, None, 100).rows, vec![vec![t("Falcon"), n(dec("367.25"))]]);
    }

    #[test]
    fn listing_sorts_limits_and_totals_by_currency() {
        let src = source("invoices").unwrap();
        let recs = vec![
            inv("2026-01-05", "Oasis", "paid", "AED", "1000.00", "1000.00"),
            inv("2026-03-20", "Falcon", "unpaid", "USD", "100.00", "367.25"),
            inv("2026-02-03", "Oasis", "overdue", "AED", "500.00", "500.00"),
        ];
        let mut d = def("invoices");
        d.columns = vec!["number".into(), "currency".into(), "net".into(), "net_aed".into()];
        let out = query(src, &d, &recs, None, 2);
        assert_eq!(out.rows[0][0], t("INV-2026-03-20"), "newest first by default");
        assert_eq!((out.count, out.truncated, out.rows.len()), (3, true, 2));
        let totals = out.totals.unwrap();
        assert_eq!(totals, vec![t("Total"), Cell::Empty, Cell::Empty, n(dec("1867.25"))], "no sum of AED and USD");
        d.filters.currency = vec!["AED".into()];
        d.sort = Some(Sort { field: "net".into(), desc: false });
        let out = query(src, &d, &recs, None, 10);
        assert_eq!(out.rows.iter().map(|r| r[2].clone()).collect::<Vec<_>>(), [n(dec("500.00")), n(dec("1000.00"))]);
        assert_eq!(out.totals.unwrap()[2], n(dec("1500.00")), "one currency adds up");
    }

    #[test]
    fn accounts_group_with_their_names() {
        let src = source("postings").unwrap();
        let line = |code: &str, name: &str, debit: &str| {
            rec([
                ("date", Cell::Date(date!(2026 - 05 - 01))),
                ("account", t(code)),
                ("account_name", t(name)),
                ("debit", n(dec(debit))),
            ])
        };
        let recs = vec![line("6100", "Rent", "100"), line("6100", "Rent", "50"), line("1010", "Bank", "7")];
        let mut d = def("postings");
        d.group_by = Some("account".into());
        d.aggregates = vec![agg("sum", Some("debit"))];
        d.filters.account = vec!["6100".into()];
        check(&d, Role::Accountant, &Default::default(), &[]).unwrap();
        assert_eq!(query(src, &d, &recs, None, 10).rows, vec![vec![t("6100 Rent"), n(dec("150"))]]);
    }

    #[test]
    fn every_name_is_checked_against_the_allow_list() {
        let field_err = |d: &Def| match check(d, Role::Owner, &Default::default(), &[]) {
            Err(AppError::Validation(f)) => f.into_iter().map(|(k, c)| format!("{k}:{c}")).collect::<Vec<_>>(),
            other => panic!("expected field errors, got {:?}", other.map(|s| s.key)),
        };
        assert!(matches!(check(&def("sql"), Role::Owner, &Default::default(), &[]), Err(AppError::Validation(_))));
        let mut d = def("invoices");
        assert_eq!(field_err(&d), ["columns:required"]);
        d.columns = vec!["number".into(), "data; DROP TABLE invoices".into(), "customer_id".into(), "number".into()];
        assert_eq!(field_err(&d), ["columns.1:invalid", "columns.2:invalid", "columns.3:invalid"]);
        d.columns = vec!["number".into()];
        d.filters.account = vec!["1010".into()];
        d.filters.period = Some("yesterday".into());
        d.sort = Some(Sort { field: "total".into(), desc: false });
        d.chart = Some(Chart { kind: "bar".into(), column: "count".into() });
        assert_eq!(
            field_err(&d),
            ["filters.period:invalid", "filters.account:not_supported", "sort.field:invalid", "chart:requires_group"]
        );
        let mut d = def("customers");
        d.group_by = Some("customer".into()); // not a grouping field
        d.aggregates = vec![agg("sum", Some("email")), agg("median", Some("revenue_aed")), agg("count", Some("x"))];
        d.filters.period = Some("last_month".into());
        d.chart = Some(Chart { kind: "pie".into(), column: "count".into() });
        assert_eq!(
            field_err(&d),
            [
                "filters.period:not_supported",
                "group_by:invalid",
                "aggregates.0:invalid",
                "aggregates.1:invalid",
                "aggregates.2:invalid",
                "chart.kind:invalid"
            ]
        );
        let mut d = def("expenses");
        d.filters.period = Some("custom".into());
        d.filters.from = Some("2026-05-01".into());
        d.filters.to = Some("2026-04-01".into());
        d.columns = vec!["supplier".into()];
        assert_eq!(field_err(&d), ["filters.to:out_of_range"]);
        // Payroll is for owners and admins only.
        let mut d = def("payroll");
        d.columns = vec!["employee".into(), "net".into()];
        assert!(matches!(
            check(&d, Role::Accountant, &Default::default(), &[]),
            Err(AppError::Api { status: StatusCode::FORBIDDEN, .. })
        ));
        assert!(check(&d, Role::Admin, &Default::default(), &[]).is_ok());
    }

    #[test]
    fn file_names_are_ascii() {
        assert!(file_name("Sales / month: VAT").starts_with("Sales-month-VAT-"));
        assert!(file_name("مبيعات").starts_with("report-"));
    }
    /// 1,000 due on 31 January, 100 of it retention released on 1 March: what a receipt dated ahead pays stays owed until
    /// its day, and once only the release is open it is overdue from the release, as in the invoice list and the ageing.
    #[test]
    fn invoices_stand_as_the_list_and_the_ageing_have_them() {
        use crate::invoices::{InvoiceDoc, Line, Payment, Retention, RetentionEvent, Stored};
        let mut doc = InvoiceDoc::default();
        (doc.input.issue_date, doc.input.due_date) = ("2026-01-01".into(), Some("2026-01-31".into()));
        doc.input.lines = vec![Line {
            quantity: Decimal::ONE,
            unit_price: dec("1000"),
            tax_category: "Z".into(),
            item_type: "S".into(),
            ..Default::default()
        }];
        doc.input.retention = Some(Retention { percent: dec("10"), vat: "upfront".into(), ..Default::default() });
        let release = RetentionEvent {
            id: Uuid::nil(),
            date: "2026-03-01".into(),
            amount: dec("100"),
            kind: "release".into(),
            ..Default::default()
        };
        doc.retention_events = vec![release];
        let paid = |date: &str| Payment {
            id: Uuid::new_v4(),
            date: date.into(),
            amount: dec("900"),
            method: "30".into(),
            ..Default::default()
        };
        doc.payments = vec![paid("2026-02-20")];
        let now = time::OffsetDateTime::now_utc();
        let mut s = Stored {
            id: Uuid::nil(),
            kind: "invoice".into(),
            status: "issued".into(),
            number: Some("INV-1".into()),
            doc,
            imported: None,
            created_at: now,
            updated_at: now,
        };
        let read = |s: &Stored, on: Date| {
            let r = invoice_rec(s, &HashMap::new(), on);
            let list = s.summary("", on);
            assert_eq!(r["balance_aed"], n(list["due"].as_str().unwrap().parse().unwrap()), "as listed");
            assert_eq!(r["due_date"].text(), list["due_date"].as_str().unwrap(), "as listed");
            (r["balance_aed"].text(), r["status"].text(), r["days_overdue"].text())
        };
        let cells = |b: &str, status: &str, days: &str| (b.to_string(), status.to_string(), days.to_string());
        assert_eq!(read(&s, date!(2026 - 03 - 11)), cells("100.00", "overdue", "10"), "from the release, not 39 days");
        // The 900 come on 5 April only.
        s.doc.payments = vec![paid("2026-04-05")];
        assert_eq!(read(&s, date!(2026 - 03 - 11)).0, "1000.00");
        assert_eq!(read(&s, date!(2026 - 04 - 04)), cells("1000.00", "overdue", "63"));
        assert_eq!(read(&s, date!(2026 - 04 - 05)), cells("100.00", "overdue", "35"));
    }
}
