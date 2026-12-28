//! Tracking dimensions (B115, docs/DIMENSIONS.md): a company's own ways to cut its books, such as cost centre, branch
//! or department, each with a list of values. A document line names a value of each (or shares itself between values
//! of one dimension by percentages: rent 60/40 between two branches); its postings carry those values on their
//! income and expense lines (`ledger::PostLine::dims`), and the ledger reports, budgets and the custom-report postings
//! source filter or split by them. Balances, VAT and the FTA Audit File do not change: a dimension only labels what is
//! posted.
//!
//! Dimensions are kept with the ledger settings (sealed with the company key). Values are never deleted, only archived,
//! so earlier records keep theirs; an archived value or dimension is refused on what is saved from then on.
use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::ledger::{self, Posting};
use crate::registry::{Access, Tool, ToolResult};
use crate::validate::{self as v, Edit, Errors, Input};

/// The dimension values of a line: value id → its share in percent (100 unless the line is split between values).
pub type Dims = BTreeMap<Uuid, Decimal>;

/// Dimensions in use at once (archived ones stay in the reports).
pub const MAX_ACTIVE: usize = 4;
pub const MAX_VALUES: usize = 200;
/// Where a dimension can be required: lines a member enters on sales documents, purchases, journals, bank lines.
pub const KINDS: [&str; 4] = ["sales", "purchases", "journals", "bank"];
const HUNDRED: Decimal = Decimal::ONE_HUNDRED;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Dimension {
    pub id: Uuid,
    pub name: String,
    pub values: Vec<DimValue>,
    /// `KINDS` where a line of an income or expense account must name one of its values.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub required_on: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The version an edit is checked against; the settings that hold every dimension have a version of their own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DimValue {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl Dimension {
    /// [`Dimension::updated_at`]; one saved without it is as old as time, so its first edit is checked too.
    fn version(&self) -> AppResult<time::OffsetDateTime> {
        Ok(v::version(&self.updated_at)?.unwrap_or(time::OffsetDateTime::UNIX_EPOCH))
    }
    fn holds(&self, value: &Uuid) -> bool {
        self.values.iter().any(|v| v.id == *value)
    }
    pub fn value_ids(&self) -> Vec<Uuid> {
        self.values.iter().map(|v| v.id).collect()
    }
}

/// The company's dimensions, archived ones included.
pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Dimension>> {
    Ok(ledger::settings(st, ctx).await?.dimensions)
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/// Checks the values a line names (`field`: the key of its errors): each a value of the company's dimensions
/// (`invalid`), neither it nor its dimension archived (`archived`: kept on earlier records, refused on anything saved
/// now), each share above 0 and at most 100 with two decimals and the shares of one dimension adding up to 100
/// (`percent`), and a split in one dimension at most (`one_split`). `required`: a member enters an income or expense
/// line of that kind (`KINDS`), which must name a value of each active dimension required there (`required`).
pub fn check(all: &[Dimension], dims: &Dims, field: &str, required: Option<&str>, e: &mut Errors) {
    if dims.len() > 20 {
        return e.add(field, "too_many");
    }
    let mut sums: BTreeMap<Uuid, (Decimal, usize)> = BTreeMap::new();
    for (value, share) in dims {
        let Some(d) = all.iter().find(|d| d.holds(value)) else { return e.add(field, "invalid") };
        if d.archived || d.values.iter().any(|v| v.id == *value && v.archived) {
            return e.add(field, "archived");
        }
        if *share <= Decimal::ZERO || *share > HUNDRED || share.normalize().scale() > 2 {
            return e.add(field, "percent");
        }
        let s = sums.entry(d.id).or_default();
        *s = (s.0 + share, s.1 + 1);
    }
    if sums.values().any(|(sum, _)| *sum != HUNDRED) {
        return e.add(field, "percent");
    }
    if sums.values().filter(|(_, n)| *n > 1).count() > 1 {
        return e.add(field, "one_split");
    }
    if let Some(kind) = required {
        let missing = all.iter().filter(|d| !d.archived && d.required_on.iter().any(|k| k == kind));
        if missing.into_iter().any(|d| !sums.contains_key(&d.id)) {
            e.add(field, "required");
        }
    }
}

/// `all` as an edit of a record naming the values in `held` is checked: those stay on it, archived since or not.
pub fn keeping<'a>(all: &[Dimension], held: impl IntoIterator<Item = &'a Dims>) -> Vec<Dimension> {
    let held: Vec<&Uuid> = held.into_iter().flat_map(|d| d.keys()).collect();
    let mut out = all.to_vec();
    for d in &mut out {
        if d.archived && d.values.iter().any(|v| held.contains(&&v.id)) {
            d.archived = false;
            d.required_on.clear();
            d.values.iter_mut().for_each(|v| v.archived = true);
        }
        d.values.iter_mut().filter(|v| held.contains(&&v.id)).for_each(|v| v.archived = false);
    }
    out
}

/// Checks the default values a customer, supplier, item, employee, location, asset or lease names (`field`); `old`: the
/// ones it had, on an edit.
pub async fn check_default(
    st: &AppState,
    ctx: &CompanyCtx,
    dims: &Dims,
    old: Option<&Dims>,
    field: &str,
) -> AppResult<()> {
    if dims.is_empty() {
        return Ok(());
    }
    let mut e = Errors::default();
    check(&keeping(&load(st, ctx).await?, old), dims, field, None, &mut e);
    e.finish()
}

/// Fills each active dimension a line names no value of from the first of `defaults` that names one (an item's, then
/// a customer's or supplier's, then a stock location's), unless a value it names there is archived.
/// `dims` without each dimension that names a value archived since (a branch closed): a new document dated today takes
/// that dimension's defaults (`fill`), the others stay.
pub fn without_archived(all: &[Dimension], dims: &mut Dims) {
    let stale: Vec<&Dimension> =
        all.iter().filter(|d| d.archived || d.values.iter().any(|v| v.archived && dims.contains_key(&v.id))).collect();
    dims.retain(|v, _| !stale.iter().any(|d| d.holds(v)));
}

pub fn fill(all: &[Dimension], dims: &mut Dims, defaults: &[&Dims]) {
    for d in all.iter().filter(|d| !d.archived) {
        if dims.keys().any(|v| d.holds(v)) {
            continue;
        }
        let active = |v: &Uuid| d.values.iter().any(|x| x.id == *v && !x.archived);
        if let Some(from) = defaults.iter().find(|x| x.keys().any(|v| d.holds(v))) {
            if from.keys().filter(|v| d.holds(v)).all(active) {
                dims.extend(from.iter().filter(|(v, _)| d.holds(v)).map(|(v, s)| (*v, *s)));
            }
        }
    }
}

/// Dimension values an assistant or MCP tool passes (`{value id: percent}`, the percent a string or a number) for
/// `field`; one that cannot be read is refused, never left out.
pub fn from_json(v: &Value, field: &str) -> AppResult<Dims> {
    let read = |(k, x): (&String, &Value)| {
        let share = match x {
            Value::String(s) => s.trim().parse().ok()?,
            Value::Number(n) => n.to_string().parse().ok()?,
            _ => return None,
        };
        Some((k.parse().ok()?, share))
    };
    let all: Option<Dims> = v.as_object().into_iter().flatten().map(read).collect();
    all.ok_or_else(|| AppError::field(field, "invalid"))
}

/// The JSON schema of `dims` on a tool's line.
pub fn schema() -> Value {
    json!({ "type": "object", "description": "tracking dimension values (list_dimensions): {value id: percent}, \"100\" for one value; shares of one dimension add up to 100", "additionalProperties": { "type": "string" } })
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// `amount` shared over the values of one dimension (`of`) a line names, by their percentages: the running total of the
/// shares rounded, so no share takes the other sign of the line, the last value taking what is left; what no value
/// takes is unassigned (`None`).
pub fn split(amount: Decimal, dims: &Dims, of: &[Uuid]) -> Vec<(Option<Uuid>, Decimal)> {
    // Shares were checked when saved; clamped all the same, so no stored value can overflow a report.
    let named: Vec<(Uuid, Decimal)> =
        dims.iter().filter(|(v, _)| of.contains(v)).map(|(v, s)| (*v, (*s).clamp(Decimal::ZERO, HUNDRED))).collect();
    let whole = named.iter().map(|x| x.1).sum::<Decimal>() == HUNDRED;
    let (mut out, mut upto, mut given) = (Vec::new(), Decimal::ZERO, Decimal::ZERO);
    for (i, (value, share)) in named.iter().enumerate() {
        upto += share;
        let to = if whole && i + 1 == named.len() { amount } else { round2(amount * upto / HUNDRED) };
        out.push((Some(*value), to - given));
        given = to;
    }
    let left = amount - given;
    if named.is_empty() || !left.is_zero() {
        out.push((None, left));
    }
    out
}

/// One value of a dimension (`None`: what none of its values takes): the books as far as they are that value's.
#[derive(Clone, Debug)]
pub struct Filter {
    pub of: Vec<Uuid>,
    pub value: Option<Uuid>,
}

impl Filter {
    /// Reads `dimension` and `value` (a value id, or `none` for the unassigned part) of a report query.
    pub fn parse(all: &[Dimension], dimension: Option<Uuid>, value: Option<&str>) -> AppResult<Option<Self>> {
        let Some(id) = dimension else {
            return if value.is_some() { Err(AppError::field("dimension", "required")) } else { Ok(None) };
        };
        let d = all.iter().find(|d| d.id == id).ok_or_else(AppError::not_found)?;
        let value = match value {
            None => return Err(AppError::field("value", "required")),
            Some("none") => None,
            Some(v) => Some(v.parse::<Uuid>().ok().filter(|v| d.holds(v)).ok_or_else(AppError::not_found)?),
        };
        Ok(Some(Self { of: d.value_ids(), value }))
    }

    /// Each line's debit and credit as far as they are this value's; lines and entries left with nothing dropped. A
    /// filtered trial balance need not balance: balance-sheet lines are usually unassigned.
    pub fn apply(&self, postings: Vec<Posting>) -> Vec<Posting> {
        postings
            .into_iter()
            .filter_map(|mut p| {
                p.lines.retain_mut(|l| {
                    let mine = |x: Decimal| {
                        split(x, &l.dims, &self.of)
                            .into_iter()
                            .find(|s| s.0 == self.value)
                            .map_or(Decimal::ZERO, |s| s.1)
                    };
                    let (debit, credit) = (mine(l.debit), mine(l.credit));
                    if (debit, credit) != (l.debit, l.credit) {
                        l.fcy = None; // part of a line: its amount in another currency no longer applies
                    }
                    (l.debit, l.credit) = (debit, credit);
                    !debit.is_zero() || !credit.is_zero()
                });
                (!p.lines.is_empty()).then_some(p)
            })
            .collect()
    }
}

/// The filter of one value of the company's dimensions (`None`: no dimension has it).
pub fn filter_of(all: &[Dimension], value: Uuid) -> Option<Filter> {
    let d = all.iter().find(|d| d.holds(&value))?;
    Some(Filter { of: d.value_ids(), value: Some(value) })
}

/// The columns of a report by `dimension`: each value (archived ones too) and the unassigned part, as filters.
pub fn columns(d: &Dimension) -> Vec<(Option<&DimValue>, Filter)> {
    let of = d.value_ids();
    d.values.iter().map(Some).chain([None]).map(|v| (v, Filter { of: of.clone(), value: v.map(|v| v.id) })).collect()
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct DimensionIn {
    name: String,
    values: Vec<ValueIn>,
    required_on: Vec<String>,
    archived: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ValueIn {
    id: Option<Uuid>,
    name: String,
    archived: bool,
}

/// Applies `input` to `d` (`new`: not saved yet): names checked, values matched by id (new ones get one), values left
/// out kept (never deleted), required kinds known, at most `MAX_ACTIVE` dimensions in use.
fn apply(all: &[Dimension], d: &mut Dimension, input: DimensionIn, new: bool) -> AppResult<()> {
    // Before the name checks below, which compare every value with every other.
    if input.values.len() > MAX_VALUES {
        return Err(AppError::field("values", "too_many"));
    }
    let mut e = Errors::default();
    let name = input.name.trim().to_string();
    e.text("name", &name, 1, 60);
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    if all.iter().any(|x| x.id != d.id && same(&x.name, &name)) {
        e.add("name", "taken");
    }
    for (i, k) in input.required_on.iter().enumerate() {
        if !KINDS.contains(&k.as_str()) {
            e.add(format!("required_on.{i}"), "invalid");
        }
    }
    let mut values = d.values.clone();
    for (i, v) in input.values.into_iter().enumerate() {
        let name = v.name.trim().to_string();
        e.text(&format!("values.{i}.name"), &name, 1, 60);
        let at = match v.id {
            Some(id) => match values.iter().position(|x| x.id == id) {
                Some(at) => at,
                None => {
                    e.add(format!("values.{i}.id"), "invalid");
                    continue;
                }
            },
            None => {
                values.push(DimValue { id: Uuid::now_v7(), ..Default::default() });
                values.len() - 1
            }
        };
        if values.iter().enumerate().any(|(j, x)| j != at && same(&x.name, &name)) {
            e.add(format!("values.{i}.name"), "taken");
        }
        (values[at].name, values[at].archived) = (name, v.archived);
    }
    if values.len() > MAX_VALUES {
        e.add("values", "too_many");
    }
    let active = all.iter().filter(|x| x.id != d.id && !x.archived).count() + usize::from(!input.archived);
    if active > MAX_ACTIVE && (new || (d.archived && !input.archived)) {
        e.add("name", "too_many");
    }
    e.finish()?;
    let mut kinds = input.required_on;
    kinds.sort();
    kinds.dedup();
    (d.name, d.values, d.required_on, d.archived) = (name, values, kinds, input.archived);
    Ok(())
}

async fn save(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
    input: DimensionIn,
    seen: Option<time::OffsetDateTime>,
) -> AppResult<Dimension> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // The settings are rewritten whole: one writer at a time (as the chart's accounts).
    ledger::lock_chart(&mut tx, ctx).await?;
    let mut s = ledger::settings(st, ctx).await?;
    let mut d = match id {
        Some(id) => s.dimensions.iter().find(|d| d.id == id).cloned().ok_or_else(AppError::not_found)?,
        None => Dimension { id: Uuid::now_v7(), ..Default::default() },
    };
    v::check_seen(seen, d.version()?)?;
    apply(&s.dimensions, &mut d, input, id.is_none())?;
    d.updated_at = Some(crate::rfc3339(time::OffsetDateTime::now_utc()));
    match s.dimensions.iter_mut().find(|x| x.id == d.id) {
        Some(x) => *x = d.clone(),
        None => s.dimensions.push(d.clone()),
    }
    ledger::save_settings(&mut tx, ctx, &s).await?;
    tx.commit().await?;
    let action = if id.is_some() { "dimension.updated" } else { "dimension.created" };
    ctx.audit(&st.db, action, json!({ "dimension_id": d.id })).await;
    Ok(d)
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Dimension>>> {
    let mut list = load(&st, &ctx).await?;
    for d in &mut list {
        d.updated_at = Some(crate::rfc3339(d.version()?));
    }
    Ok(Json(list))
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(input): Input<DimensionIn>) -> AppResult<Response> {
    let d = save(&st, &ctx, None, input, None).await?;
    Ok((StatusCode::CREATED, Json(d)).into_response())
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(input, seen): Edit<DimensionIn>,
) -> AppResult<Json<Dimension>> {
    Ok(Json(save(&st, &ctx, Some(id), input, seen).await?))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/dimensions", get(list).post(create))
        .route("/api/companies/{cid}/dimensions/{id}", put(update))
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[Tool {
    name: "list_dimensions",
    description: "The company's tracking dimensions (cost centre, branch, department...) with their values and ids. Lines of invoices, purchases and journals take them as dims: {value id: percent as a string}, \"100\" for one value, or shares of one dimension adding up to 100 (rent 60/40 between two branches).",
    access: Access::Read,
    min_role: Role::Viewer,
    schema: || json!({ "type": "object", "properties": {} }),
}];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, _input: &Value) -> ToolResult {
    if name != "list_dimensions" {
        return None;
    }
    Some(load(st, ctx).await.map(|all| (json!({ "dimensions": all }), None)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn branch() -> Dimension {
        let value = |n: u128, name: &str| DimValue { id: Uuid::from_u128(n), name: name.into(), archived: false };
        Dimension {
            id: Uuid::from_u128(1),
            name: "Branch".into(),
            values: vec![value(10, "Dubai"), value(11, "Abu Dhabi"), value(12, "Old")],
            required_on: vec!["purchases".into()],
            archived: false,
            updated_at: None,
        }
    }

    fn errors(all: &[Dimension], dims: &Dims, required: Option<&str>) -> Vec<&'static str> {
        let mut e = Errors::default();
        check(all, dims, "dims", required, &mut e);
        e.0.into_iter().map(|x| x.1).collect()
    }

    #[test]
    fn shares_add_up_to_the_line_and_the_rest_is_unassigned() {
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let rent = Dims::from([(a, d("60")), (b, d("40"))]);
        let of = [a, b];
        // 60/40 of 1,000.01: 600.01 rounds half away from zero, the last share takes what is left.
        assert_eq!(split(d("1000.01"), &rent, &of), vec![(Some(a), d("600.01")), (Some(b), d("400.00"))]);
        assert_eq!(split(d("0.01"), &rent, &of), vec![(Some(a), d("0.01")), (Some(b), d("0.00"))]);
        // 0.02 over four quarters: rounded by the running total, never a share of the other sign.
        let four: Vec<Uuid> = (20..24).map(Uuid::from_u128).collect();
        let quarters: Dims = four.iter().map(|v| (*v, d("25"))).collect();
        let parts: Vec<Decimal> = split(d("0.02"), &quarters, &four).into_iter().map(|x| x.1).collect();
        assert_eq!(parts, [d("0.01"), d("0.00"), d("0.01"), d("0.00")]);
        let parts: Vec<Decimal> = split(d("-0.02"), &quarters, &four).into_iter().map(|x| x.1).collect();
        assert_eq!(parts, [d("-0.01"), d("0.00"), d("-0.01"), d("0.00")]);
        assert_eq!(split(d("10"), &Dims::new(), &of), vec![(None, d("10"))]);
        // A value of another dimension is no share of this one.
        assert_eq!(split(d("10"), &Dims::from([(Uuid::from_u128(99), d("100"))]), &of), vec![(None, d("10"))]);
    }

    /// A re-issued invoice in a branch closed since: the branch gives way (60/40 with the closed one goes whole), another
    /// dimension stays.
    #[test]
    fn archived_values_give_way_on_a_new_document() {
        let mut all = vec![
            branch(),
            Dimension {
                id: Uuid::from_u128(2),
                values: vec![DimValue { id: Uuid::from_u128(20), ..Default::default() }],
                ..Default::default()
            },
        ];
        all[0].values[2].archived = true;
        let (a, old, centre) = (Uuid::from_u128(10), Uuid::from_u128(12), Uuid::from_u128(20));
        let mut dims = Dims::from([(a, d("60")), (old, d("40")), (centre, d("100"))]);
        without_archived(&all, &mut dims);
        assert_eq!(dims, Dims::from([(centre, d("100"))]));
        let mut kept = Dims::from([(a, d("100"))]);
        without_archived(&all, &mut kept);
        assert_eq!(kept, Dims::from([(a, d("100"))]));
    }

    #[test]
    fn filters_keep_each_values_share() {
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let line = ledger::PostLine::debit("6100", d("1000")).with_dims(&Dims::from([(a, d("60")), (b, d("40"))]));
        let p = Posting {
            date: time::macros::date!(2027 - 01 - 31),
            source: "journal",
            source_id: None,
            reference: String::new(),
            memo: String::new(),
            lines: vec![line, ledger::PostLine::credit("1010", d("1000"))],
        };
        let of = vec![a, b];
        let only = |value| Filter { of: of.clone(), value }.apply(vec![p.clone()]);
        assert_eq!(only(Some(a))[0].lines.iter().map(|l| l.debit).collect::<Vec<_>>(), [d("600")]);
        assert_eq!(only(Some(b))[0].lines[0].debit, d("400"));
        // The bank line names no branch: unassigned.
        let none = only(None);
        assert_eq!((none[0].lines.len(), none[0].lines[0].credit), (1, d("1000")));
    }

    #[test]
    fn lines_name_known_active_values_that_add_up() {
        let mut all = vec![branch()];
        let (a, b, old) = (Uuid::from_u128(10), Uuid::from_u128(11), Uuid::from_u128(12));
        assert!(errors(&all, &Dims::from([(a, d("100"))]), Some("purchases")).is_empty());
        assert!(errors(&all, &Dims::from([(a, d("60")), (b, d("40"))]), None).is_empty());
        assert_eq!(errors(&all, &Dims::from([(a, d("60")), (b, d("39.99"))]), None), ["percent"]);
        assert_eq!(errors(&all, &Dims::from([(a, d("100.001"))]), None), ["percent"]);
        assert_eq!(errors(&all, &Dims::from([(Uuid::from_u128(77), d("100"))]), None), ["invalid"]);
        assert_eq!(errors(&all, &Dims::new(), Some("purchases")), ["required"]);
        assert!(errors(&all, &Dims::new(), Some("sales")).is_empty());
        all[0].values[2].archived = true;
        assert_eq!(errors(&all, &Dims::from([(old, d("100"))]), None), ["archived"]);
        // A split in two dimensions at once cannot be cut both ways in one report row.
        let mut dept = branch();
        dept.id = Uuid::from_u128(2);
        dept.values = vec![
            DimValue { id: Uuid::from_u128(20), name: "Sales".into(), archived: false },
            DimValue { id: Uuid::from_u128(21), name: "Admin".into(), archived: false },
        ];
        all.push(dept);
        let two =
            Dims::from([(a, d("50")), (b, d("50")), (Uuid::from_u128(20), d("50")), (Uuid::from_u128(21), d("50"))]);
        assert_eq!(errors(&all, &two, None), ["one_split"]);
    }

    #[test]
    fn defaults_fill_only_dimensions_the_line_leaves_out() {
        let mut all = vec![branch()];
        all[0].values[2].archived = true;
        let (a, b, old) = (Uuid::from_u128(10), Uuid::from_u128(11), Uuid::from_u128(12));
        let mut dims = Dims::new();
        fill(&all, &mut dims, &[&Dims::new(), &Dims::from([(a, d("100"))]), &Dims::from([(b, d("100"))])]);
        assert_eq!(dims, Dims::from([(a, d("100"))]));
        let mut kept = Dims::from([(b, d("100"))]);
        fill(&all, &mut kept, &[&Dims::from([(a, d("100"))])]);
        assert_eq!(kept, Dims::from([(b, d("100"))]));
        // An archived default is not copied onto a new line.
        let mut none = Dims::new();
        fill(&all, &mut none, &[&Dims::from([(old, d("100"))])]);
        assert!(none.is_empty());
    }

    #[test]
    fn values_are_kept_renamed_or_archived_never_removed() {
        let mut d0 = branch();
        let input = DimensionIn {
            name: "Branches".into(),
            values: vec![ValueIn { id: Some(Uuid::from_u128(12)), name: "Old".into(), archived: true }],
            required_on: vec!["sales".into(), "sales".into()],
            archived: false,
        };
        apply(&[], &mut d0, input, false).unwrap();
        assert_eq!((d0.values.len(), d0.values[2].archived, d0.required_on.clone()), (3, true, vec!["sales".into()]));
        let taken = DimensionIn {
            name: "X".into(),
            values: vec![ValueIn { id: None, name: "dubai".into(), archived: false }],
            ..Default::default()
        };
        assert!(apply(&[], &mut d0, taken, false).is_err());
        // More values than a dimension may ever hold are refused before their names are compared.
        let flood = DimensionIn {
            name: "X".into(),
            values: (0..=MAX_VALUES).map(|i| ValueIn { id: None, name: format!("v{i}"), archived: false }).collect(),
            ..Default::default()
        };
        assert!(apply(&[], &mut d0, flood, false).is_err());
        let five: Vec<Dimension> = (0..4)
            .map(|i| Dimension { id: Uuid::from_u128(100 + i), name: format!("D{i}"), ..Default::default() })
            .collect();
        let mut new = Dimension { id: Uuid::from_u128(200), ..Default::default() };
        assert!(apply(&five, &mut new, DimensionIn { name: "Fifth".into(), ..Default::default() }, true).is_err());
        // Archived dimensions leave room for a new one.
        let mut four = five.clone();
        four[0].archived = true;
        assert!(apply(&four, &mut new, DimensionIn { name: "Fifth".into(), ..Default::default() }, true).is_ok());
    }
}
