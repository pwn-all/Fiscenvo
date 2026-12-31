//! Registers of partners/shareholders and beneficial owners (Cabinet Decision 109/2023).
//!
//! Art. 5: a beneficial owner is a natural person who owns 25% or more, through a chain of legal persons,
//! or who controls the company by other means; if nobody is identified, the senior manager is the owner.
//! Arts. 8 and 10 require updates within 15 days. Art. 11(8) requires at least five years of retention after
//! dissolution or liquidation. Art. 3: financial free zones and companies wholly owned by the government are
//! outside the filing reminder. Corporate Tax Art. 39: tax losses continue when the same persons keep 50%.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

const BO_MIN: i64 = 25;
const CONTINUITY_MIN: i64 = 50;
/// A longer company policy can extend the statutory five calendar years.
const DEFAULT_RETENTION: i32 = 1825;
/// Arts. 8, 10 and 15: tell the registrar within 15 days of the change.
const FILING_DAYS: i64 = 15;

/// Cabinet Decision 109/2023 Art. 8(2)(a)–(c). Older and partially collected records can have gaps.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Particulars {
    pub nationality: Option<String>,
    pub birth: Option<String>,
    pub birth_place: Option<String>,
    pub address: Option<String>,
    pub id_number: Option<String>,
    pub id_country: Option<String>,
    pub id_issued: Option<String>,
    pub id_expiry: Option<String>,
    #[serde(skip)]
    conflict: bool,
}

impl Particulars {
    /// The same person can own both directly and through another shareholder. Keep only
    /// consistent information across the paths and flag conflicting records for correction.
    fn include(&mut self, other: &Self) {
        self.conflict |= other.conflict;
        for (field, value) in [
            (&mut self.nationality, &other.nationality),
            (&mut self.birth, &other.birth),
            (&mut self.birth_place, &other.birth_place),
            (&mut self.address, &other.address),
            (&mut self.id_number, &other.id_number),
            (&mut self.id_country, &other.id_country),
            (&mut self.id_issued, &other.id_issued),
            (&mut self.id_expiry, &other.id_expiry),
        ] {
            if let Some(value) = value.as_ref().filter(|v| !v.trim().is_empty()) {
                if field.as_ref().is_some_and(|p| p.trim() != value.trim()) {
                    self.conflict = true;
                } else {
                    *field = Some(value.clone());
                }
            }
        }
    }

    fn complete(&self) -> bool {
        !self.conflict
            && [
                &self.nationality,
                &self.birth,
                &self.birth_place,
                &self.address,
                &self.id_number,
                &self.id_country,
                &self.id_issued,
                &self.id_expiry,
            ]
            .into_iter()
            .all(|v| v.as_deref().is_some_and(|s| !s.trim().is_empty()))
            && self.birth.as_deref().and_then(v::parse_date).is_some()
    }
}

/// A person on the shareholder register. A legal person carries the people who own it (`owners`);
/// a nominee carries the person they represent (`represented`) and is not themself a beneficial owner.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Person {
    pub name: String,
    /// `natural` or `legal`.
    pub kind: String,
    pub percent: Decimal,
    pub control: bool,
    pub senior: bool,
    #[serde(flatten)]
    pub particulars: Particulars,
    pub owners: Vec<Person>,
    pub represented: Option<Box<Person>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Beneficial {
    // The match key only, never serialized: the ID the register export needs is in `particulars`.
    #[serde(skip)]
    identity: Identity,
    pub name: String,
    pub percent: Decimal,
    /// `ownership` (25% or more), `control`, or `senior` (Art. 5(6), only when nobody else is identified).
    pub basis: String,
    #[serde(default)]
    pub complete: bool,
    #[serde(flatten)]
    pub particulars: Particulars,
}

fn dec(n: i64) -> Decimal {
    Decimal::from(n)
}

/// CD 109/2023 Arts. 5, 8, 10. Only unnumbered entries fall back to a
/// folded name. A legal person and a natural person have different identities.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Identity {
    legal: bool,
    numbered: bool,
    value: String,
    /// Who issued the numbered document: two countries can give the same number to two people. Empty: not recorded.
    issuer: String,
    /// The folded name beside a number whose issuer is not recorded: such a number alone says nobody.
    name: String,
}

impl Person {
    fn number(&self) -> String {
        v::fold(self.particulars.id_number.as_deref().unwrap_or_default())
    }

    /// The country that issued its document, one way however it is written ("UAE", "United Arab Emirates", "AE").
    fn issuer(&self) -> String {
        let country = self.particulars.id_country.as_deref().unwrap_or_default();
        crate::crm_import::country(country).unwrap_or_else(|| v::fold(country))
    }

    fn identity(&self) -> Identity {
        let (legal, id, issuer) = (self.kind == "legal", self.number(), self.issuer());
        if id.is_empty() {
            return Identity { legal, value: v::fold(&self.name), ..Default::default() };
        }
        let name = if issuer.is_empty() { v::fold(&self.name) } else { String::new() };
        Identity { legal, numbered: true, value: id, issuer, name }
    }
}

/// `p` and everybody behind it: its owners and the person it represents.
fn each(p: &mut Person, f: &mut dyn FnMut(&mut Person)) {
    f(p);
    p.owners.iter_mut().for_each(|o| each(o, f));
    if let Some(r) = p.represented.as_deref_mut() {
        each(r, f);
    }
}

/// Entries whose document's issuer is not recorded take that of the one entry with the same number and name that has it.
/// `any_name`: whatever the name, for asking whether it matters who they are (`continuity_keeps`).
fn fill_issuers(people: &mut [&mut Person], any_name: bool) {
    let key = |p: &Person| (p.kind == "legal", p.number(), if any_name { String::new() } else { v::fold(&p.name) });
    let mut known: BTreeMap<_, BTreeMap<String, Option<String>>> = BTreeMap::new();
    for p in people.iter_mut() {
        each(p, &mut |q| {
            if !q.number().is_empty() && !q.issuer().is_empty() {
                known.entry(key(q)).or_default().insert(q.issuer(), q.particulars.id_country.clone());
            }
        });
    }
    for p in people.iter_mut() {
        each(p, &mut |q| {
            if q.issuer().is_empty()
                && let Some(one) = known.get(&key(q)).filter(|m| m.len() == 1)
            {
                q.particulars.id_country = one.values().next().cloned().flatten();
            }
        });
    }
}

/// `people` as `beneficial` reads them: the issuer one entry gives a document, and the document one entry gives a name,
/// count for the same person's others (which of two documents, `check_documents` asks).
fn joined(people: &[Person]) -> Vec<Person> {
    let mut out = people.to_vec();
    fill_issuers(&mut out.iter_mut().collect::<Vec<_>>(), false);
    fill_ids(&mut out.iter_mut().collect::<Vec<_>>());
    out
}

/// The legal persons 25% or more of the company ends in without anybody named behind them, and how much: a natural
/// person may own that share through them (CD 109/2023 Art. 5(1)).
fn unexplained(people: &[Person]) -> Vec<(String, Decimal)> {
    let mut people = joined(people);
    let mut open: BTreeMap<Identity, Decimal> = BTreeMap::new();
    for (id, share) in holdings(&people).into_iter().filter(|(id, _)| id.legal) {
        *open.entry(id).or_default() += share;
    }
    open.retain(|_, share| *share >= dec(BO_MIN));
    let mut out = Vec::new();
    for p in &mut people {
        each(p, &mut |q| {
            if let Some(share) = open.remove(&q.identity()) {
                out.push((q.name.trim().to_owned(), share.normalize()));
            }
        });
    }
    out
}

fn unexplained_json(people: &[Person]) -> Value {
    json!(
        unexplained(people)
            .iter()
            .map(|(name, percent)| json!({ "name": name, "percent": percent }))
            .collect::<Vec<_>>()
    )
}

/// Beneficial owners of `people`, who together own 100% of the company. Legal persons are not listed:
/// their stake is walked through `owners`. Exactly 25% counts; 24.99% does not. `warn` is set when
/// nobody reaches 25%, nobody has control, and no senior manager was named.
pub fn beneficial(people: &[Person]) -> (Vec<Beneficial>, bool) {
    let mut owned: BTreeMap<Identity, Person> = BTreeMap::new();
    for p in &joined(people) {
        walk(p, p.percent, &mut owned);
    }
    let senior_only = !owned.values().any(|p| p.percent >= dec(BO_MIN) || p.control);
    let mut out: Vec<_> = owned
        .into_iter()
        .filter_map(|(identity, p)| {
            let basis = if p.percent >= dec(BO_MIN) {
                "ownership"
            } else if p.control {
                "control"
            } else if p.senior && senior_only {
                "senior"
            } else {
                return None;
            };
            let particulars = if p.particulars.conflict { Particulars::default() } else { p.particulars };
            Some(Beneficial {
                identity,
                name: p.name,
                percent: p.percent,
                basis: basis.into(),
                complete: particulars.complete(),
                particulars,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.basis.cmp(&b.basis)));
    let warn = out.is_empty();
    (out, warn)
}

fn walk(p: &Person, slice: Decimal, owned: &mut BTreeMap<Identity, Person>) {
    if let Some(rep) = &p.represented {
        walk(rep, slice, owned);
    } else if p.kind == "legal" {
        for o in &p.owners {
            walk(o, slice * o.percent / dec(100), owned);
        }
    } else if !p.name.trim().is_empty() {
        let e = owned.entry(p.identity()).or_insert_with(|| Person {
            name: p.name.trim().to_owned(),
            kind: "natural".into(),
            ..Default::default()
        });
        e.percent += slice;
        e.control |= p.control;
        e.senior |= p.senior;
        e.particulars.include(&p.particulars);
    }
}

/// Every holder's share of the company, any size, through chains: a legal person's stake goes to the owners it
/// lists and the part it does not explain stays with the legal person; a nominee's goes to the person represented.
/// CT Law Art. 39(1)(a) tests "the same Person or Persons", and Art. 39(2) counts a change in the direct or the
/// indirect ownership, so the beneficial-owner list (25% and more, natural persons only) is not the test.
fn holdings(people: &[Person]) -> Vec<(Identity, Decimal)> {
    fn go(p: &Person, weight: Decimal, out: &mut Vec<(Identity, Decimal)>) {
        let slice = weight * p.percent / dec(100);
        if let Some(rep) = &p.represented {
            let via = Person { percent: dec(100), ..(**rep).clone() };
            return go(&via, slice, out);
        }
        if p.kind == "legal" {
            let listed: Decimal = p.owners.iter().map(|o| o.percent).sum();
            for o in &p.owners {
                go(o, slice, out);
            }
            let rest = slice * (dec(100) - listed.min(dec(100))) / dec(100);
            if rest > Decimal::ZERO {
                out.push((p.identity(), rest));
            }
            return;
        }
        out.push((p.identity(), slice));
    }
    let mut out = Vec::new();
    for p in people {
        go(p, dec(100), &mut out);
    }
    out
}

/// The share the same persons held throughout `snapshots` (CT Law Art. 39(1)(a), "continuously owned"): for each
/// person the least they held on any of them, summed. Exactly 50 keeps tax losses; 49.99 forfeits them.
fn continuity(snapshots: &[Vec<(Identity, Decimal)>]) -> Decimal {
    let mut least: Option<BTreeMap<Identity, Decimal>> = None;
    for snap in snapshots {
        let mut now: BTreeMap<Identity, Decimal> = BTreeMap::new();
        for (n, p) in snap {
            *now.entry(n.clone()).or_default() += *p;
        }
        least = Some(match least {
            None => now,
            Some(before) => before.into_iter().filter_map(|(k, p)| now.get(&k).map(|q| (k, p.min(*q)))).collect(),
        });
    }
    least.map_or(Decimal::ZERO, |m| m.values().copied().sum())
}

/// Entries saved without an ID number (before particulars were kept) take the document of the one numbered entry of the
/// same name and kind, as `tenure` follows an owner: adding a passport number to an unchanged holder is no change of
/// persons (CT Law Art. 39(1)(a)). A name under two numbers stays apart. An issuer typed without the number is the
/// document's when the entry with the number does not say; one that differs is a conflict to correct.
#[allow(clippy::type_complexity)]
fn fill_ids(people: &mut [&mut Person]) {
    let key = |p: &Person| (p.kind == "legal", v::fold(&p.name));
    let mut ids: BTreeMap<(bool, String), BTreeMap<Identity, (Option<String>, Option<String>)>> = BTreeMap::new();
    let mut issuers: BTreeMap<(bool, String), BTreeMap<String, Option<String>>> = BTreeMap::new();
    for p in people.iter_mut() {
        each(p, &mut |q| {
            let k = q.identity();
            if k.numbered {
                let document = (q.particulars.id_number.clone(), q.particulars.id_country.clone());
                ids.entry(key(q)).or_default().insert(k, document);
            } else if !q.issuer().is_empty() {
                issuers.entry(key(q)).or_default().insert(q.issuer(), q.particulars.id_country.clone());
            }
        });
    }
    for p in people.iter_mut() {
        each(p, &mut |q| {
            let Some(one) = ids.get(&key(q)).filter(|m| m.len() == 1) else { return };
            let Some((document, (number, country))) = one.iter().next() else { return };
            let (mut issuer, mut country) = (document.issuer.clone(), country.clone());
            if issuer.is_empty()
                && let Some((code, name)) = issuers.get(&key(q)).filter(|m| m.len() == 1).and_then(|m| m.iter().next())
            {
                (issuer, country) = (code.clone(), name.clone());
            }
            q.particulars.conflict |= !q.issuer().is_empty() && q.issuer() != issuer;
            (q.particulars.id_number, q.particulars.id_country) = (number.clone(), country);
        });
    }
}

pub fn keeps_losses(held: Decimal) -> bool {
    held >= dec(CONTINUITY_MIN)
}

/// DIFC, ADGM and other financial free zones, and a company wholly owned by government (Art. 3).
pub fn exempt(jurisdiction: &str) -> bool {
    matches!(
        jurisdiction.trim().to_ascii_lowercase().as_str(),
        "difc" | "adgm" | "financial_free_zone" | "ffz" | "government"
    )
}

/// Entries that name different people under one document number say who issued it (`id_country: required`): the same
/// number from two issuers is two people, from one issuer one person, and which it is cannot be guessed. Nor can whose
/// share an entry without a number is, when its name stands under two (`id_number: required`).
fn check_documents(people: &[Person], e: &mut Errors) {
    fn go(p: &Person, at: String, out: &mut Vec<(String, Identity, String)>) {
        out.push((at.clone(), p.identity(), v::fold(&p.name)));
        p.owners.iter().enumerate().for_each(|(i, o)| go(o, format!("{at}.owners.{i}"), out));
        if let Some(r) = &p.represented {
            go(r, format!("{at}.represented.0"), out);
        }
    }
    let mut all = Vec::new();
    people.iter().enumerate().for_each(|(i, p)| go(p, format!("people.{i}"), &mut all));
    let mut names: BTreeMap<(bool, String), std::collections::BTreeSet<String>> = BTreeMap::new();
    for (_, id, name) in all.iter().filter(|(_, id, _)| id.numbered) {
        names.entry((id.legal, id.value.clone())).or_default().insert(name.clone());
    }
    for (at, id, _) in all.iter().filter(|(_, id, _)| id.numbered && id.issuer.is_empty()) {
        if names[&(id.legal, id.value.clone())].len() > 1 {
            e.add(format!("{at}.id_country"), "required");
        }
    }
    // An entry left without a number beside a numbered one of its name found two of them.
    let mut all = Vec::new();
    joined(people).iter().enumerate().for_each(|(i, p)| go(p, format!("people.{i}"), &mut all));
    let (known, open): (Vec<_>, Vec<_>) = all.iter().partition(|(_, id, _)| id.numbered);
    for (at, id, name) in open {
        if known.iter().any(|(_, k, n)| k.legal == id.legal && n == name) {
            e.add(format!("{at}.id_number"), "required");
        }
    }
}

/// `top`: the company's own shareholders must add up to 100%. A legal person's owners may be a partial
/// look-through (C owns 70% of B; the other 30% identifies nobody).
fn check_people(people: &[Person], e: &mut Errors, path: &str, top: bool) {
    if top && people.is_empty() {
        e.add(path, "required");
    }
    let mut sum = Decimal::ZERO;
    for (i, p) in people.iter().enumerate() {
        let at = format!("{path}.{i}");
        if p.name.trim().is_empty() || p.name.trim().chars().count() > 200 {
            e.add(format!("{at}.name"), "invalid");
        }
        if p.kind != "natural" && p.kind != "legal" {
            e.add(format!("{at}.kind"), "invalid");
        }
        let d = &p.particulars;
        for (field, value, max) in [
            ("nationality", &d.nationality, 100),
            ("birth", &d.birth, 100),
            ("birth_place", &d.birth_place, 200),
            ("address", &d.address, 500),
            ("id_number", &d.id_number, 50),
            ("id_country", &d.id_country, 100),
        ] {
            e.opt_text(&format!("{at}.{field}"), value, max);
        }
        let mut date = |field: &str, value: &Option<String>| {
            let text = value.as_deref().filter(|s| !s.trim().is_empty())?;
            let parsed = v::parse_date(text);
            if parsed.is_none() {
                e.add(format!("{at}.{field}"), "invalid_date");
            }
            parsed
        };
        let issued = date("id_issued", &d.id_issued);
        let expiry = date("id_expiry", &d.id_expiry);
        if issued.zip(expiry).is_some_and(|(start, end)| end < start) {
            e.add(format!("{at}.id_expiry"), "out_of_range");
        }
        if d.birth.as_deref().and_then(v::parse_date).zip(issued).is_some_and(|(birth, start)| birth > start) {
            e.add(format!("{at}.id_issued"), "out_of_range");
        }
        if p.percent < Decimal::ZERO || p.percent > dec(100) {
            e.add(format!("{at}.percent"), "invalid");
        }
        sum = sum.saturating_add(p.percent); // a percent beyond 100 is refused above and must not overflow first
        if p.kind == "legal" {
            check_people(&p.owners, e, &format!("{at}.owners"), false);
        }
        if let Some(rep) = &p.represented {
            check_people(std::slice::from_ref(rep), e, &format!("{at}.represented"), false);
        }
    }
    if (top && !people.is_empty() && sum != dec(100)) || sum > dec(100) {
        e.add(path, "percent_total");
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Settings {
    jurisdiction: String,
    retention_days: i32,
    dissolved_on: Option<String>,
}

async fn settings_of(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Settings> {
    let row =
        sqlx::query("SELECT jurisdiction, retention_days, dissolved_on FROM register_settings WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(db)
            .await?;
    Ok(match row {
        Some(r) => Settings {
            jurisdiction: r.get("jurisdiction"),
            retention_days: r.get("retention_days"),
            dissolved_on: r.get::<Option<Date>, _>("dissolved_on").map(|day| day.to_string()),
        },
        None => Settings { jurisdiction: "mainland".into(), retention_days: DEFAULT_RETENTION, dissolved_on: None },
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    jurisdiction: String,
    retention_days: Option<i32>,
    dissolved_on: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    v::Patch(req, cleared): v::Patch<SettingsIn>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    let jurisdiction = req.jurisdiction.trim().to_ascii_lowercase();
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let old = settings_of(&mut *tx, &ctx).await?;
    let days = req.retention_days.unwrap_or(old.retention_days);
    let end = if cleared.iter().any(|k| k == "dissolved_on") {
        None
    } else {
        req.dissolved_on
            .or(old.dissolved_on)
            .map(|s| v::parse_date(&s).ok_or_else(|| AppError::field("dissolved_on", "invalid_date")))
            .transpose()?
    };
    if let Some(end) = end {
        let later: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM registers WHERE company_id = $1 AND effective_on > $2)")
                .bind(ctx.id)
                .bind(end)
                .fetch_one(&mut *tx)
                .await?;
        if later || end > crate::invoices::today() {
            return Err(AppError::field("dissolved_on", "out_of_range"));
        }
    }
    let mut e = Errors::default();
    if !matches!(jurisdiction.as_str(), "mainland" | "difc" | "adgm" | "financial_free_zone" | "ffz" | "government") {
        e.add("jurisdiction", "invalid");
    }
    // Art. 11(8) and Art. 15(1): the records are kept, at least five years; a longer period is the company's choice.
    if !(DEFAULT_RETENTION..=36500).contains(&days) {
        e.add("retention_days", "invalid");
    }
    e.finish()?;
    sqlx::query(
        "INSERT INTO register_settings (company_id, jurisdiction, retention_days, dissolved_on) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (company_id) DO UPDATE SET jurisdiction = EXCLUDED.jurisdiction, \
         retention_days = EXCLUDED.retention_days, dissolved_on = EXCLUDED.dissolved_on",
    )
    .bind(ctx.id)
    .bind(&jurisdiction)
    .bind(days)
    .bind(end)
    .execute(&mut *tx)
    .await?;
    ctx.audit_tx(&mut tx, "register.settings", json!({ "jurisdiction": jurisdiction, "dissolved": end.is_some() }))
        .await?;
    tx.commit().await?;
    Ok(Json(Settings { jurisdiction, retention_days: days, dissolved_on: end.map(|d| d.to_string()) }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    Ok(Json(settings_of(&st.db, &ctx).await?))
}

struct Held {
    id: Uuid,
    effective_on: Date,
    ended_on: Option<Date>,
    created_at: OffsetDateTime,
    person: Person,
}

/// Every row of the register, history included.
async fn all_rows(st: &AppState, ctx: &CompanyCtx, kind: &str) -> AppResult<Vec<Held>> {
    let all = sqlx::query(
        "SELECT id, effective_on, ended_on, created_at, data FROM registers \
         WHERE company_id = $1 AND kind = $2 ORDER BY effective_on, created_at",
    )
    .bind(ctx.id)
    .bind(kind)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for r in &all {
        let id: Uuid = r.get("id");
        out.push(Held {
            id,
            effective_on: r.get("effective_on"),
            ended_on: r.get("ended_on"),
            created_at: r.get("created_at"),
            person: open_doc(&ctx.dek, "registers", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        });
    }
    Ok(out)
}

/// The date a replacement starts is the first day the previous holding no longer counts.
fn in_force(r: &Held, day: Date) -> bool {
    r.effective_on <= day && r.ended_on.is_none_or(|end| end > day)
}

async fn rows(st: &AppState, ctx: &CompanyCtx, kind: &str, as_of: Option<Date>) -> AppResult<Vec<Held>> {
    let day = as_of.unwrap_or_else(crate::invoices::today);
    Ok(all_rows(st, ctx, kind).await?.into_iter().filter(|r| in_force(r, day)).collect())
}

fn person_json(r: &Held) -> Value {
    json!({
        "id": r.id, "effective_on": r.effective_on.to_string(), "ended_on": r.ended_on.map(|d| d.to_string()),
        "created_at": rfc3339(r.created_at), "person": r.person,
    })
}

#[derive(Deserialize)]
struct AsOf {
    as_of: Option<String>,
}

fn as_of_date(q: &AsOf) -> AppResult<Option<Date>> {
    match q.as_of.as_deref().filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => v::parse_date(s).map(Some).ok_or_else(|| AppError::field("as_of", "invalid_date")),
    }
}

async fn list_shareholders(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<AsOf>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = as_of_date(&q)?;
    let rows = rows(&st, &ctx, "shareholder", day).await?;
    Ok(Json(json!({ "people": rows.iter().map(person_json).collect::<Vec<_>>() })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SaveIn {
    effective_on: String,
    people: Vec<Person>,
}

async fn insert_people(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    (day, until): (Date, Option<Date>),
    people: &[Person],
) -> AppResult<Vec<Uuid>> {
    let mut ids = Vec::new();
    for p in people {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO registers (id, company_id, kind, effective_on, ended_on, data) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(kind)
        .bind(day)
        .bind(until)
        .bind(seal_doc(&ctx.dek, "registers", id, p))
        .execute(&mut *tx)
        .await?;
        ids.push(id);
    }
    Ok(ids)
}

async fn save_shareholders(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SaveIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Admin)?;
    let day = v::parse_date(&req.effective_on).ok_or_else(|| AppError::field("effective_on", "invalid_date"))?;
    let mut e = Errors::default();
    check_people(&req.people, &mut e, "people", true);
    check_documents(&req.people, &mut e);
    e.finish()?;
    let (bos, warn) = beneficial(&req.people);
    // The company row is held, so a double submit cannot add the same register twice.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let cfg = settings_of(&mut *tx, &ctx).await?;
    if cfg.dissolved_on.as_deref().and_then(v::parse_date).is_some_and(|end| day > end) {
        return Err(AppError::field("effective_on", "out_of_range"));
    }
    // A change dated before a later one is history: it ends where the later change starts, and the rows in force on
    // its day end there.
    let until: Option<Date> = sqlx::query_scalar(
        "SELECT min(effective_on) FROM registers WHERE company_id = $1 AND kind = 'shareholder' AND effective_on > $2",
    )
    .bind(ctx.id)
    .bind(day)
    .fetch_one(&mut *tx)
    .await?;
    for kind in ["shareholder", "beneficial"] {
        sqlx::query(
            "UPDATE registers SET ended_on = $2 WHERE company_id = $1 AND kind = $3 AND effective_on <= $2 \
             AND (ended_on IS NULL OR ended_on > $2)",
        )
        .bind(ctx.id)
        .bind(day)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    }
    let ids = insert_people(&mut tx, &ctx, "shareholder", (day, until), &req.people).await?;
    let flat: Vec<Person> = bos
        .iter()
        .map(|b| Person {
            name: b.name.clone(),
            kind: "natural".into(),
            percent: b.percent,
            control: b.basis == "control",
            senior: b.basis == "senior",
            particulars: b.particulars.clone(),
            ..Default::default()
        })
        .collect();
    insert_people(&mut tx, &ctx, "beneficial", (day, until), &flat).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "register.saved", json!({ "effective_on": day.to_string(), "rows": ids.len() })).await;
    // Arts. 8, 10 and 15: a change is filed within 15 days. Exempt companies (Art. 3) are not reminded.
    let due = day + Duration::days(FILING_DAYS);
    if !exempt(&cfg.jurisdiction) {
        let source = format!("register:change:{}", day);
        crate::crm::ensure_task(&st, &ctx, &source, "File the register change with the registrar", due, None).await?;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "effective_on": day.to_string(),
            "due_on": due.to_string(),
            "beneficial": bos,
            "warn": warn,
            "unexplained": unexplained_json(&req.people),
            "filing": !exempt(&cfg.jurisdiction),
        })),
    ))
}

async fn list_beneficial(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<AsOf>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = as_of_date(&q)?;
    let people: Vec<Person> = rows(&st, &ctx, "shareholder", day).await?.into_iter().map(|r| r.person).collect();
    let (bos, warn) = beneficial(&people);
    let unexplained = unexplained_json(&people);
    Ok(Json(
        json!({ "beneficial": bos, "warn": warn, "unexplained": unexplained, "as_of": day.map(|d| d.to_string()) }),
    ))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    // Saving a new register or changing retention takes the same lock.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    let cfg = settings_of(&mut *tx, &ctx).await?;
    let ended: Option<Date> =
        sqlx::query_scalar("SELECT ended_on FROM registers WHERE id = $1 AND company_id = $2 AND kind = 'shareholder'")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
    // Articles 8, 10, 11(8) and 15: the current register stays. The clock
    // for superseded entries starts at dissolution or liquidation.
    let until = cfg
        .dissolved_on
        .as_deref()
        .and_then(v::parse_date)
        .filter(|start| ended.is_some_and(|end| end <= *start))
        .and_then(|start| {
            let statutory = crate::sales::add_months(start, 60)?;
            let policy = start.checked_add(Duration::days(i64::from(cfg.retention_days)))?;
            Some(statutory.max(policy))
        });
    if until.is_none_or(|last| crate::invoices::today() <= last) {
        return Err(AppError::conflict(
            "register_retained",
            "The register is active or its post-dissolution retention period has not ended",
        ));
    }
    sqlx::query("DELETE FROM registers WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "register.deleted", json!({ "register_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExportQuery {
    as_of: Option<String>,
    format: String,
    lang: String,
}

/// A new shareholder snapshot need not interrupt beneficial ownership. Join adjacent
/// intervals for the same owner, ignoring rows superseded on the day they began (Art. 8(2)(d)–(e)).
/// The owner is followed by identity; a row without an identifier (saved before particulars were kept), or a number
/// whose issuer one of the two lacks, by name.
fn tenure(history: &[Held], owner: &Beneficial, on: Date) -> Option<(Date, Option<Date>)> {
    let same = |p: &Person| {
        let (k, o) = (p.identity(), &owner.identity);
        let both = |a: &str, b: &str| !a.is_empty() && !b.is_empty();
        let named = v::fold(&p.name) == v::fold(&owner.name);
        if k.numbered && o.numbered {
            k.value == o.value && if both(&k.issuer, &o.issuer) { k.issuer == o.issuer } else { named }
        } else {
            named
        }
    };
    let mut period: Option<(Date, Option<Date>)> = None;
    for row in history.iter().filter(|r| r.ended_on != Some(r.effective_on) && same(&r.person)) {
        if let Some((_, end)) = &mut period
            && *end == Some(row.effective_on)
        {
            *end = row.ended_on;
        } else if row.effective_on <= on {
            period = Some((row.effective_on, row.ended_on));
        } else {
            break;
        }
    }
    period.filter(|(_, end)| end.is_none_or(|d| d > on))
}

/// The beneficial owners of every register the company had, worked out from its shareholders: the list kept with an
/// earlier register can miss an owner whose holdings were not joined then.
fn owners_over_time(holders: &[Held]) -> Vec<Held> {
    let counted = || holders.iter().filter(|r| r.ended_on != Some(r.effective_on));
    let days: std::collections::BTreeSet<Date> = counted().map(|r| r.effective_on).collect();
    let mut out = Vec::new();
    for day in days {
        let there: Vec<&Held> = counted().filter(|r| in_force(r, day)).collect();
        let ended_on = there.iter().filter_map(|r| r.ended_on).min();
        let people: Vec<Person> = there.iter().map(|r| r.person.clone()).collect();
        out.extend(beneficial(&people).0.into_iter().map(|b| Held {
            id: Uuid::nil(),
            effective_on: day,
            ended_on,
            created_at: there[0].created_at,
            person: Person { name: b.name, kind: "natural".into(), particulars: b.particulars, ..Default::default() },
        }));
    }
    out
}

/// The register in English or Arabic (`lang=ar`), as a spreadsheet or a PDF (the report font draws Arabic names).
async fn export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ExportQuery>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let day = as_of_date(&AsOf { as_of: q.as_of.clone() })?;
    let people = rows(&st, &ctx, "shareholder", day).await?;
    let held = people.iter().map(|r| r.person.clone()).collect::<Vec<_>>();
    let ((bos, _), open) = (beneficial(&held), unexplained(&held));
    let stamp = day.map(|d| d.to_string()).unwrap_or_else(|| "current".into());
    let lang = if q.lang == "ar" { "ar" } else { "en" };
    let l = |en: &str, ar: &str| if lang == "ar" { ar } else { en }.to_string();
    let note = match day {
        Some(d) => format!("{} {d}", l("As of", "اعتبارًا من")),
        None => l("Current register", "السجل الحالي"),
    };
    let sheet = |title: String, header: Vec<String>, rows: Vec<Vec<String>>| crate::io::Sheet {
        title,
        note: note.clone(),
        numeric: (0..header.len()).map(|i| i == 1).collect(),
        header,
        rows,
        strong: vec![],
    };
    let holders = people
        .iter()
        .map(|r| {
            let kind = if r.person.kind == "legal" {
                l("Legal person", "الشخص الاعتباري")
            } else {
                l("Natural person", "الشخص الطبيعي")
            };
            vec![r.person.name.clone(), r.person.percent.to_string(), kind, r.effective_on.to_string()]
        })
        .collect();
    let owners = bos
        .iter()
        .map(|b| {
            let basis = match b.basis.as_str() {
                "control" => l("Control by other means", "التحكم بوسائل أخرى"),
                "senior" => l("Senior manager", "شاغل منصب في الإدارة العليا"),
                _ => l("Ownership of 25% or more", "ملكية بنسبة 25% أو أكثر"),
            };
            vec![b.name.clone(), b.percent.to_string(), basis]
        })
        .chain(open.iter().map(|(name, percent)| {
            let basis = l(
                "Not explained: the owners of this legal person are not entered",
                "غير مفسَّرة: لم يُدخَل مالكو هذا الشخص الاعتباري",
            );
            vec![name.clone(), percent.to_string(), basis]
        }))
        .collect();
    let history = owners_over_time(&all_rows(&st, &ctx, "shareholder").await?);
    let mut details = Vec::new();
    let mut incomplete = bos.is_empty() || !open.is_empty();
    for (i, b) in bos.iter().enumerate() {
        let span = people.first().and_then(|r| tenure(&history, b, r.effective_on));
        let d = &b.particulars;
        incomplete |= !d.complete() || span.is_none();
        let value = |s: &Option<String>| s.clone().unwrap_or_default();
        for (label, text) in [
            (l("Full name", "الاسم الكامل"), b.name.clone()),
            (l("Nationality", "الجنسية"), value(&d.nationality)),
            (l("Date of birth", "تاريخ الميلاد"), value(&d.birth)),
            (l("Place of birth", "مكان الميلاد"), value(&d.birth_place)),
            (l("Residence or notice address", "عنوان الإقامة أو الإخطار"), value(&d.address)),
            (l("Passport or ID number", "رقم جواز السفر أو الهوية"), value(&d.id_number)),
            (l("Country of issue", "بلد الإصدار"), value(&d.id_country)),
            (l("Issue date", "تاريخ الإصدار"), value(&d.id_issued)),
            (l("Expiry date", "تاريخ الانتهاء"), value(&d.id_expiry)),
            (l("Became an owner", "تاريخ اكتساب الصفة"), span.map(|(start, _)| start.to_string()).unwrap_or_default()),
            (
                l("Ceases to be an owner", "تاريخ زوال الصفة"),
                span.and_then(|(_, end)| end).map(|d| d.to_string()).unwrap_or_default(),
            ),
        ] {
            details.push(vec![(i + 1).to_string(), label, text]);
        }
    }
    let mut particulars = sheet(
        l("Beneficial owner details", "بيانات المستفيدين الحقيقيين"),
        vec![l("Owner", "المالك"), l("Field", "الحقل"), l("Value", "القيمة")],
        details,
    );
    particulars.numeric.fill(false);
    if incomplete {
        particulars.note += &l(" · Incomplete owner details", " · بيانات المستفيدين الحقيقيين غير مكتملة");
    }
    if q.format == "pdf" {
        particulars.note += &l(" · Summary, see XLSX for full text", " · ملخص، راجع ملف إكسل للنص الكامل");
    }
    let sheets = vec![
        sheet(
            l("Partners or shareholders", "الشركاء أو المساهمون"),
            vec![
                l("Name", "الاسم"),
                l("Percent", "النسبة المئوية"),
                l("Kind", "النوع"),
                l("Effective on", "يسري اعتبارًا من"),
            ],
            holders,
        ),
        sheet(
            l("Beneficial owners", "المستفيدون الحقيقيون"),
            vec![l("Name", "الاسم"), l("Percent", "النسبة المئوية"), l("Basis", "الأساس")],
            owners,
        ),
        particulars,
    ];
    let format = if q.format == "pdf" { "pdf" } else { "xlsx" };
    ctx.audit(&st.db, "register.exported", json!({ "as_of": stamp, "format": format, "lang": lang })).await;
    if format == "pdf" {
        let company = ctx.profile(&st.db).await?.display_name().to_string();
        let title = l(
            "Register of beneficial owners and partners or shareholders",
            "سجل المستفيدين الحقيقيين والشركاء أو المساهمين",
        );
        let pdf = crate::reports::render_pdf(company, title, sheets).await?;
        return Ok(crate::io::download("application/pdf", format!("register-{stamp}.pdf"), pdf));
    }
    Ok(crate::io::download(crate::io::XLSX_TYPE, format!("register-{stamp}.xlsx"), crate::io::xlsx(&sheets)))
}

/// Direct holding of the parent at group formation (Corporate Tax Arts. 40–41). Prefer the legal identifier, falling
/// back to the name only where the register does not give one. Do not combine a namesake with a known parent.
pub async fn held_by_company(
    st: &AppState,
    ctx: &CompanyCtx,
    name: &str,
    id: &str,
    on: Date,
) -> AppResult<Option<Decimal>> {
    let (name, id) = (v::fold(name), v::fold(id));
    let people = rows(st, ctx, "shareholder", Some(on)).await?;
    let (mut matched, mut unnamed, mut ambiguous) = (Decimal::ZERO, Decimal::ZERO, false);
    for r in &people {
        let person = &r.person;
        let key = person.identity();
        if !key.legal || person.represented.is_some() {
            continue;
        }
        if key.numbered && key.value == id {
            matched += person.percent;
        } else if v::fold(&person.name) == name {
            ambiguous |= key.numbered;
            unnamed += person.percent;
        }
    }
    if matched > Decimal::ZERO {
        return Ok(Some(matched));
    }
    Ok((!ambiguous && unnamed > Decimal::ZERO).then_some(unnamed))
}

/// CT Law Art. 39(1)(a) (and MD 24/2026 Art. 5(1)(a)) from each of `froms` (the start of a Tax Period a loss or credit
/// arose in) to `to` (the end of the period using it): whether the same persons held at least 50% on that day and after
/// every change up to `to`. `None` when the register does not say who held the company on that day (the return keeps
/// its own answer, which defaults to losses continuing), or when the answer turns on whether two names under one document
/// number, whose issuer is not recorded, are one person.
pub async fn continuity_keeps(
    st: &AppState,
    ctx: &CompanyCtx,
    froms: &[Date],
    to: Date,
) -> AppResult<Vec<Option<bool>>> {
    let mut all = all_rows(st, ctx, "shareholder").await?;
    // An entry corrected on the day it starts never counted: neither does the ID number it had. Nor does one after the
    // period: who joins the register later says nothing about the years before.
    all.retain(|r| r.ended_on != Some(r.effective_on) && r.effective_on <= to);
    let filled = |any_name: bool| {
        let mut people: Vec<Person> = all.iter().map(|r| r.person.clone()).collect();
        fill_issuers(&mut people.iter_mut().collect::<Vec<_>>(), any_name);
        fill_ids(&mut people.iter_mut().collect::<Vec<_>>());
        people
    };
    let (apart, together) = (filled(false), filled(true));
    let keeps = |from: Date| {
        if !all.iter().any(|r| in_force(r, from)) {
            return None;
        }
        let mut days: Vec<Date> = all.iter().map(|r| r.effective_on).filter(|d| *d > from && *d <= to).collect();
        days.push(from);
        days.sort();
        days.dedup();
        let held = |people: &[Person]| -> Vec<Vec<(Identity, Decimal)>> {
            let on = |d: &Date| {
                let there = all.iter().zip(people).filter(|(r, _)| in_force(r, *d));
                holdings(&there.map(|(_, p)| p.clone()).collect::<Vec<_>>())
            };
            days.iter().map(on).collect()
        };
        let mut one = held(&together);
        one.iter_mut().flatten().for_each(|(id, _)| id.name.clear());
        let kept = keeps_losses(continuity(&held(&apart)));
        (kept == keeps_losses(continuity(&one))).then_some(kept)
    };
    Ok(froms.iter().map(|f| keeps(*f)).collect())
}

/// Owners at 50% or more, for the transfer-pricing list. A suggestion only: nothing is saved onto the profile.
async fn related(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let people = rows(&st, &ctx, "shareholder", None).await?;
    let people = joined(&people.into_iter().map(|r| r.person).collect::<Vec<_>>());
    let (bos, _) = beneficial(&people);
    let mut seen: BTreeMap<Identity, (String, Decimal)> = BTreeMap::new();
    for p in &people {
        seen.entry(p.identity()).or_insert_with(|| (p.name.clone(), Decimal::ZERO)).1 += p.percent;
    }
    for b in bos {
        // A direct holding may already be included in the beneficial owner's total.
        let entry = seen.entry(b.identity).or_insert((b.name, Decimal::ZERO));
        entry.1 = entry.1.max(b.percent);
    }
    let suggestions = seen.into_values().filter(|(_,pct)| *pct >= dec(CONTINUITY_MIN))
        .map(|(name,percent)| json!({ "name": name, "percent": percent, "related_party": true, "connected_person": true }))
        .collect::<Vec<_>>();
    Ok(Json(json!({ "suggestions": suggestions })))
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "registers.data",
    aad: "registers",
    select: "SELECT id, data FROM registers WHERE company_id = $1",
    update: "UPDATE registers SET data = $2 WHERE id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/registers/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/registers/shareholders", get(list_shareholders).put(save_shareholders))
        .route("/api/companies/{cid}/registers/shareholders/{id}", axum::routing::delete(remove))
        .route("/api/companies/{cid}/registers/beneficial", get(list_beneficial))
        .route("/api/companies/{cid}/registers/export", get(export))
        .route("/api/companies/{cid}/registers/related-parties", get(related))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn n(name: &str, pct: i64) -> Person {
        Person { name: name.into(), kind: "natural".into(), percent: Decimal::from(pct), ..Default::default() }
    }
    fn pct(name: &str, kind: &str, p: &str) -> Person {
        Person { name: name.into(), kind: kind.into(), percent: p.parse().unwrap(), ..Default::default() }
    }

    #[test]
    fn chain_attributes_the_natural_person_and_not_the_company() {
        let mut b = pct("B Ltd", "legal", "40");
        b.owners = vec![pct("C", "natural", "70")];
        let (bos, warn) = beneficial(&[n("A", 60), b]);
        assert!(!warn);
        assert_eq!(bos.len(), 2, "B Ltd is not a beneficial owner");
        assert_eq!(bos[0].name, "A");
        assert_eq!(bos[0].percent, Decimal::from(60));
        assert_eq!(bos[1].name, "C");
        assert_eq!(bos[1].percent, Decimal::from(28));
    }

    #[test]
    fn twenty_five_is_a_beneficial_owner_and_just_under_is_not() {
        let (yes, _) = beneficial(&[pct("A", "natural", "25.00"), pct("B", "natural", "75")]);
        assert!(yes.iter().any(|b| b.name == "A" && b.basis == "ownership"));
        let mut mid = pct("Mid", "legal", "50");
        mid.owners = vec![pct("E", "natural", "50"), pct("F", "natural", "50")];
        let (bos, _) = beneficial(&[mid, pct("G", "natural", "50")]);
        assert!(bos.iter().any(|b| b.name == "E" && b.percent == Decimal::from(25) && b.basis == "ownership"));
        let (no, _) = beneficial(&[pct("H", "natural", "24.99"), pct("I", "natural", "75.01")]);
        assert!(!no.iter().any(|b| b.name == "H"));
        // Nobody at 25% and no senior manager: the register warns (Art. 5(6) has no one to fall back to).
        let under = [n("P", 10), n("Q", 10), n("R", 20), n("S", 20), n("T", 20), n("U", 20)];
        let (two, warn) = beneficial(&under);
        assert!(warn && two.is_empty(), "nobody at 25% and no senior manager");
        let mut senior = n("M", 0);
        senior.senior = true;
        let mut with_senior = under.to_vec();
        with_senior.push(senior);
        let (with, warn5) = beneficial(&with_senior);
        assert!(!warn5 && with.iter().any(|b| b.basis == "senior" && b.name == "M"));
        let mut ctrl = n("Z", 10);
        ctrl.control = true;
        let (c, warn6) = beneficial(&[ctrl, n("Y", 90)]);
        assert!(!warn6 && c.iter().any(|b| b.name == "Z" && b.basis == "control"));
    }

    #[test]
    fn continuity_keeps_losses_at_exactly_fifty() {
        let v = |pairs: &[(&str, &str)]| {
            pairs.iter().map(|(n, p)| (pct(n, "natural", p).identity(), p.parse().unwrap())).collect::<Vec<_>>()
        };
        let before = v(&[("A", "100")]);
        let half = v(&[("A", "50"), ("D", "50")]);
        assert_eq!(continuity(&[before.clone(), half.clone()]), Decimal::from(50));
        assert!(keeps_losses(continuity(&[before.clone(), half])));
        let under = v(&[("A", "49.99"), ("D", "50.01")]);
        assert!(!keeps_losses(continuity(&[before.clone(), under])));
        let moved = v(&[("A", "40"), ("D", "60")]);
        assert_eq!(continuity(&[before.clone(), moved.clone()]), Decimal::from(40));
        // Continuously: down to 40 and back to 100 inside the period still broke it.
        assert!(!keeps_losses(continuity(&[before.clone(), moved, before.clone()])));
        // Five holders of 20% each, unchanged: nobody is a beneficial owner, and the losses still continue.
        let five = v(&[("P", "20"), ("Q", "20"), ("R", "20"), ("S", "20"), ("T", "20")]);
        assert!(keeps_losses(continuity(&[five.clone(), five])));
    }

    #[test]
    fn an_id_number_added_later_is_the_same_holder() {
        let numbered = |name: &str, id: &str| {
            let mut p = n(name, 100);
            p.particulars.id_number = Some(id.into());
            p
        };
        let held = |a: &mut Person, b: &mut Person| {
            fill_ids(&mut [&mut *a, &mut *b]);
            continuity(&[holdings(std::slice::from_ref(a)), holdings(std::slice::from_ref(b))])
        };
        assert_eq!(held(&mut n("Ahmed  ALI", 100), &mut numbered("Ahmed Ali", "P1")), Decimal::from(100));
        // Through a holding company too.
        let (mut h1, mut h2) = (pct("H Ltd", "legal", "100"), pct("H Ltd", "legal", "100"));
        h1.owners = vec![n("Ahmed Ali", 100)];
        h2.owners = vec![numbered("Ahmed Ali", "P1")];
        assert_eq!(held(&mut h1, &mut h2), Decimal::from(100));
        // Another person, or a name two numbered holders share, is not matched.
        assert_eq!(held(&mut n("Omar", 100), &mut numbered("Ahmed Ali", "P1")), Decimal::ZERO);
        let mut twins = [n("Ahmed Ali", 50), numbered("Ahmed Ali", "P1"), numbered("Ahmed Ali", "P2")];
        let [a, b, c] = &mut twins;
        fill_ids(&mut [a, b, c]);
        assert!(twins[0].particulars.id_number.is_none());
    }

    #[test]
    fn a_document_number_is_one_person_only_with_its_issuer() {
        let doc = |name: &str, pct: i64, id: &str, country: &str| {
            let mut p = n(name, pct);
            p.particulars.id_number = Some(id.into());
            p.particulars.id_country = Some(country.into()).filter(|c: &String| !c.is_empty());
            p
        };
        // 15% each under one number of two countries: two people, so only the holder of 70% is a beneficial owner.
        let owners = |a: &str, b: &str| {
            let people = [doc("Ravi", 15, "P1", a), doc("Imran", 15, "P1", b), doc("Nora", 70, "P2", "AE")];
            let mut e = Errors::default();
            check_documents(&people, &mut e);
            (beneficial(&people).0.iter().map(|b| b.percent).collect::<Vec<_>>(), e.0.len())
        };
        assert_eq!(owners("India", "Pakistan"), (vec![dec(70)], 0));
        assert_eq!(owners("India", "in"), (vec![dec(70), dec(30)], 0), "one issuer, one person");
        assert_eq!(owners("India", ""), (vec![dec(70)], 1), "asked for the one without an issuer");
        assert_eq!(owners("", ""), (vec![dec(70)], 2));
        // The same person directly and through a company, the issuer given once: 10% + 20% = 30%.
        let mut mid = pct("Mid", "legal", "20");
        mid.owners = vec![doc("Ravi", 100, "P1", "")];
        let people = [doc("Ravi", 10, "P1", "India"), mid, doc("Nora", 70, "P2", "AE")];
        let mut e = Errors::default();
        check_documents(&people, &mut e);
        assert!(e.0.is_empty());
        assert_eq!(beneficial(&people).0.iter().map(|b| b.percent).collect::<Vec<_>>(), [dec(70), dec(30)]);
        // All of it passes to somebody else whose passport has the same number: nothing was held throughout.
        let held = |a: Person, b: Person| continuity(&[holdings(&[a]), holdings(&[b])]);
        assert_eq!(held(doc("Ravi", 100, "P1", "India"), doc("Imran", 100, "P1", "Pakistan")), Decimal::ZERO);
        assert_eq!(held(doc("Ravi", 100, "P1", "India"), doc("Ravi Kumar", 100, "P1", "IN")), dec(100));
        assert_eq!(held(doc("Ravi", 100, "P1", ""), doc("Imran", 100, "P1", "")), Decimal::ZERO);
    }

    /// Amal holds 15% directly and half of a company with 20%: 15 + 20 × 50% = 25%, whether her number is on both entries,
    /// one or none.
    #[test]
    fn a_number_typed_once_is_the_same_person() {
        let own = |name: &str, percent: &str, id: Option<&str>| {
            let mut p = pct(name, "natural", percent);
            p.particulars.id_number = id.map(str::to_string);
            p.particulars.id_country = id.map(|_| "AE".into());
            p
        };
        let register = |direct: Option<&str>, through: Option<&str>| {
            let mut holding = pct("Holding LLC", "legal", "20");
            holding.owners = vec![own("Amal", "50", through), own("Other", "50", None)];
            vec![own("Amal", "15", direct), holding, own("Bader", "65", Some("784-2"))]
        };
        for (direct, through) in
            [(Some("784-1"), None), (None, Some("784-1")), (Some("784-1"), Some("784-1")), (None, None)]
        {
            let (owners, warn) = beneficial(&register(direct, through));
            let named: Vec<(&str, Decimal)> = owners.iter().map(|b| (b.name.as_str(), b.percent)).collect();
            assert_eq!(named, [("Amal", dec(25)), ("Bader", dec(65))], "{direct:?} {through:?}");
            assert!(!warn);
        }
        // Two people of the name: which of them the entry without a number is, the register asks.
        let mut people = register(Some("784-1"), None);
        people[2] = own("Amal", "65", Some("784-9"));
        let mut e = Errors::default();
        check_documents(&people, &mut e);
        assert_eq!(e.0, [("people.1.owners.0.id_number".to_string(), "required")]);
    }

    #[test]
    fn a_quarter_that_ends_in_a_company_is_named_as_unexplained() {
        assert_eq!(unexplained(&[pct("Holding", "legal", "70"), n("Bader", 30)]), [("Holding".to_string(), dec(70))]);
        // 40% × 70% = 28% has an owner; the other 12% is under a quarter.
        let mut b = pct("B Ltd", "legal", "40");
        b.owners = vec![pct("C", "natural", "70")];
        assert!(unexplained(&[n("A", 60), b]).is_empty());
        // 50% × 50% through a second company without owners: exactly 25%.
        let mut top = pct("Top", "legal", "50");
        top.owners = vec![pct("Deep", "legal", "50"), n("D", 50)];
        assert_eq!(unexplained(&[top, n("A", 50)]), [("Deep".to_string(), dec(25))]);
    }

    #[test]
    fn holdings_look_through_chains_and_keep_the_unexplained_part() {
        let mut b = pct("B Ltd", "legal", "40");
        b.owners = vec![pct("C", "natural", "70")];
        let got = holdings(&[n("A", 60), b]);
        let of = |name: &str| got.iter().filter(|(n, _)| n.value == v::fold(name)).map(|(_, p)| *p).sum::<Decimal>();
        assert_eq!((of("A"), of("C"), of("B Ltd")), (Decimal::from(60), Decimal::from(28), Decimal::from(12)));
        // The direct holder changes, the person behind it does not: X held 100% then moved the shares into H Ltd.
        let mut h = pct("H Ltd", "legal", "100");
        h.owners = vec![pct("X", "natural", "100")];
        assert_eq!(continuity(&[holdings(&[n("X", 100)]), holdings(&[h.clone()])]), Decimal::from(100));
        // The other way round: H Ltd stays, the person behind it is sold (Art. 39(2), indirect ownership).
        let mut sold = pct("H Ltd", "legal", "100");
        sold.owners = vec![pct("Y", "natural", "100")];
        assert!(!keeps_losses(continuity(&[holdings(&[h]), holdings(&[sold])])));
        assert!(exempt("DIFC") && exempt("adgm") && exempt("government") && !exempt("mainland"));
    }

    #[test]
    fn a_nominee_holds_for_the_person_represented() {
        let mut nominee = pct("Nominee Services LLC", "legal", "40");
        nominee.represented = Some(Box::new(n("Real Owner", 0)));
        let (bos, _) = beneficial(&[n("A", 60), nominee.clone()]);
        let named: Vec<(&str, Decimal)> = bos.iter().map(|b| (b.name.as_str(), b.percent)).collect();
        assert_eq!(named, [("A", Decimal::from(60)), ("Real Owner", Decimal::from(40))], "never the nominee");
        let held = holdings(&[n("A", 60), nominee]);
        assert_eq!(
            held,
            [(n("A", 60).identity(), Decimal::from(60)), (n("Real Owner", 40).identity(), Decimal::from(40))]
        );
        // The nominee hands the shares to the person it held them for: the same persons hold all (CT Law Art. 39).
        assert_eq!(continuity(&[held, holdings(&[n("A", 60), n("Real Owner", 40)])]), Decimal::from(100));
        // A holder without a name is nobody's share.
        let (nobody, warn) = beneficial(&[n(" ", 100)]);
        assert!(nobody.is_empty() && warn);
    }

    #[test]
    fn holders_are_checked_through_chains_and_nominees() {
        let mut e = Errors::default();
        check_people(&[], &mut e, "people", true);
        assert_eq!(e.0, [("people".to_string(), "required")]);
        let mut chain = pct("B Ltd", "legal", "60");
        chain.owners = vec![pct("", "natural", "120")];
        let mut nominee = n("N", 40);
        nominee.represented = Some(Box::new(pct("X", "robot", "100")));
        let mut e = Errors::default();
        check_people(&[chain, nominee], &mut e, "people", true);
        let mut got: Vec<String> = e.0.iter().map(|(f, c)| format!("{f}:{c}")).collect();
        got.sort();
        assert_eq!(
            got,
            [
                "people.0.owners.0.name:invalid",
                "people.0.owners.0.percent:invalid",
                "people.0.owners:percent_total",
                "people.1.represented.0.kind:invalid",
            ]
        );
        // Two shares that fit a decimal alone but not together are refused, not added up first.
        let max = Decimal::MAX.to_string();
        let mut e = Errors::default();
        check_people(&[pct("A", "natural", &max), pct("B", "natural", &max)], &mut e, "people", true);
        let got: Vec<String> = e.0.iter().map(|(f, c)| format!("{f}:{c}")).collect();
        assert_eq!(got, ["people.0.percent:invalid", "people.1.percent:invalid", "people:percent_total"]);
    }

    /// Amal owns 15% herself and 50% of a company that owns 20%: 15 + 10 = 25%.
    fn amal(direct: (&str, &str), through: (&str, &str)) -> [Person; 3] {
        let with = |percent: i64, (number, country): (&str, &str)| {
            let mut p = n("Amal", percent);
            let given = |s: &str| Some(s.to_string()).filter(|s| !s.is_empty());
            (p.particulars.id_number, p.particulars.id_country) = (given(number), given(country));
            p
        };
        let mut holding = pct("Holding", "legal", "20");
        holding.owners = vec![with(50, through)];
        [with(15, direct), holding, n("Bader", 65)]
    }

    #[test]
    fn what_two_entries_say_of_one_document_is_joined() {
        let amal_of = |people: &[Person]| {
            let all: Vec<_> = beneficial(people).0.into_iter().filter(|b| b.name == "Amal").collect();
            assert_eq!(all.len(), 1, "{all:?}");
            all.into_iter().next().unwrap()
        };
        let b = amal_of(&amal(("P1", ""), ("", "AE")));
        assert_eq!(b.percent, Decimal::from(25));
        assert_eq!((b.particulars.id_number.as_deref(), b.particulars.id_country.as_deref()), (Some("P1"), Some("AE")));
        // Two issuers of one document cannot both be right: nothing of it is shown until it is corrected.
        let b = amal_of(&amal(("P1", "IN"), ("", "AE")));
        assert_eq!((b.percent, b.complete, b.particulars.id_country), (Decimal::from(25), false, None));
    }

    #[test]
    fn owners_of_an_earlier_register_are_worked_out_anew() {
        let d = |s: &str| v::parse_date(s).unwrap();
        let rows = |from: &str, to: Option<&str>| {
            let (from, to) = (d(from), to.map(d));
            amal(("P1", "AE"), ("", "")).map(|person| Held {
                id: Uuid::nil(),
                effective_on: from,
                ended_on: to,
                created_at: OffsetDateTime::UNIX_EPOCH,
                person,
            })
        };
        let mut holders: Vec<Held> = rows("2026-01-10", Some("2026-02-10")).into();
        holders.extend(rows("2026-02-10", None));
        let owner = beneficial(&amal(("P1", "AE"), ("", ""))).0.remove(0);
        assert_eq!(owner.name, "Amal");
        assert_eq!(tenure(&owners_over_time(&holders), &owner, d("2026-02-10")), Some((d("2026-01-10"), None)));
    }

    #[test]
    fn tenure_follows_the_id_and_falls_back_to_the_name_for_rows_without_one() {
        let d = |s: &str| v::parse_date(s).unwrap();
        let held = |name: &str, id: Option<&str>, from: &str, to: Option<&str>| {
            let mut person = n(name, 100);
            person.particulars.id_number = id.map(str::to_string);
            person.particulars.id_country = id.map(|_| "UAE".into());
            Held {
                id: Uuid::nil(),
                effective_on: d(from),
                ended_on: to.map(d),
                created_at: OffsetDateTime::UNIX_EPOCH,
                person,
            }
        };
        let history = [
            held("Zain", None, "2025-01-01", Some("2025-03-01")),
            held("Zain", Some("P1"), "2025-03-01", Some("2025-07-01")),
            held("Zain Ahmad", Some("P1"), "2025-07-01", None),
        ];
        let owner = |name: &str| {
            let mut p = n(name, 100);
            p.particulars.id_number = Some("P1".into());
            p.particulars.id_country = Some("United Arab Emirates".into());
            beneficial(&[p]).0.remove(0)
        };
        assert_eq!(tenure(&history, &owner("Zain"), d("2025-08-01")), Some((d("2025-01-01"), None)));
        // The row without an ID matches only its own name.
        assert_eq!(tenure(&history, &owner("Zain Ahmad"), d("2025-08-01")), Some((d("2025-03-01"), None)));
        // A namesake with another ID is someone else.
        let mut other = n("Zain", 100);
        other.particulars.id_number = Some("P2".into());
        let (owners, _) = beneficial(&[other]);
        assert_eq!(tenure(&history[1..], &owners[0], d("2025-04-01")), None);
    }
}
