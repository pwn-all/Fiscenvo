//! Registers of partners/shareholders and beneficial owners (Cabinet Decision 109/2023).
//!
//! Art. 5: a beneficial owner is a natural person who owns 25% or more, through a chain of legal persons,
//! or who controls the company by other means; if nobody is identified, the senior manager is the owner.
//! Art. 8 and Art. 10: each register is updated within 15 days. Art. 11(8): keep the records at least five
//! years. Art. 3: financial free zones (DIFC, ADGM) and companies wholly owned by the government are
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
/// Art. 11(8): five years.
const DEFAULT_RETENTION: i32 = 1825;
/// Arts. 8, 10 and 15: tell the registrar within 15 days of the change.
const FILING_DAYS: i64 = 15;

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
    pub nationality: Option<String>,
    pub birth: Option<String>,
    pub address: Option<String>,
    pub id_number: Option<String>,
    pub owners: Vec<Person>,
    pub represented: Option<Box<Person>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Beneficial {
    // The identity document stays in the sealed register. Never include it in suggestions or exports.
    #[serde(skip)]
    identity: Identity,
    pub name: String,
    pub percent: Decimal,
    /// `ownership` (25% or more), `control`, or `senior` (Art. 5(6), only when nobody else is identified).
    pub basis: String,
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
}

impl Person {
    fn identity(&self) -> Identity {
        let id = v::fold(self.id_number.as_deref().unwrap_or_default());
        let numbered = !id.is_empty();
        Identity { legal: self.kind == "legal", numbered, value: if numbered { id } else { v::fold(&self.name) } }
    }
}

/// Beneficial owners of `people`, who together own 100% of the company. Legal persons are not listed:
/// their stake is walked through `owners`. Exactly 25% counts; 24.99% does not. `warn` is set when
/// nobody reaches 25%, nobody has control, and no senior manager was named.
pub fn beneficial(people: &[Person]) -> (Vec<Beneficial>, bool) {
    let mut owned: BTreeMap<Identity, (String, Decimal)> = BTreeMap::new();
    let mut control = BTreeMap::new();
    let mut senior = BTreeMap::new();
    for p in people {
        walk(p, dec(100), &mut owned, &mut control, &mut senior);
    }
    let mut out: Vec<Beneficial> = Vec::new();
    for (k, (name, pct)) in &owned {
        if *pct >= dec(BO_MIN) {
            out.push(Beneficial { identity: k.clone(), name: name.clone(), percent: *pct, basis: "ownership".into() });
        } else if control.contains_key(k) {
            out.push(Beneficial { identity: k.clone(), name: name.clone(), percent: *pct, basis: "control".into() });
        }
    }
    if out.is_empty() {
        for (k, (name, pct)) in &senior {
            out.push(Beneficial { identity: k.clone(), name: name.clone(), percent: *pct, basis: "senior".into() });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.basis.cmp(&b.basis)));
    let warn = out.is_empty();
    (out, warn)
}

fn walk(
    p: &Person,
    weight: Decimal,
    owned: &mut BTreeMap<Identity, (String, Decimal)>,
    control: &mut BTreeMap<Identity, String>,
    senior: &mut BTreeMap<Identity, (String, Decimal)>,
) {
    let slice = weight * p.percent / dec(100);
    if let Some(rep) = &p.represented {
        let mut via = (**rep).clone();
        via.percent = dec(100);
        walk(&via, slice, owned, control, senior);
        return;
    }
    if p.kind == "legal" {
        for o in &p.owners {
            walk(o, slice, owned, control, senior);
        }
        return;
    }
    let name = p.name.trim().to_string();
    if name.is_empty() {
        return;
    }
    let k = p.identity();
    let e = owned.entry(k.clone()).or_insert_with(|| (name.clone(), Decimal::ZERO));
    e.1 += slice;
    if p.control {
        control.insert(k.clone(), name.clone());
    }
    if p.senior {
        senior.insert(k, (name, slice));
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
        for (field, value, max) in [
            ("nationality", &p.nationality, 100),
            ("birth", &p.birth, 100),
            ("address", &p.address, 500),
            ("id_number", &p.id_number, 50),
        ] {
            e.opt_text(&format!("{at}.{field}"), value, max);
        }
        if p.percent < Decimal::ZERO || p.percent > dec(100) {
            e.add(format!("{at}.percent"), "invalid");
        }
        sum += p.percent;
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
}

async fn settings_of(st: &AppState, ctx: &CompanyCtx) -> AppResult<Settings> {
    let row = sqlx::query("SELECT jurisdiction, retention_days FROM register_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    Ok(match row {
        Some(r) => Settings { jurisdiction: r.get("jurisdiction"), retention_days: r.get("retention_days") },
        None => Settings { jurisdiction: "mainland".into(), retention_days: DEFAULT_RETENTION },
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    jurisdiction: String,
    retention_days: Option<i32>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    let jurisdiction = req.jurisdiction.trim().to_ascii_lowercase();
    let days = req.retention_days.unwrap_or(DEFAULT_RETENTION);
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
        "INSERT INTO register_settings (company_id, jurisdiction, retention_days) VALUES ($1, $2, $3) \
         ON CONFLICT (company_id) DO UPDATE SET jurisdiction = EXCLUDED.jurisdiction, retention_days = EXCLUDED.retention_days",
    )
    .bind(ctx.id)
    .bind(&jurisdiction)
    .bind(days)
    .execute(&st.db)
    .await?;
    ctx.audit(&st.db, "register.settings", json!({ "jurisdiction": jurisdiction })).await;
    Ok(Json(Settings { jurisdiction, retention_days: days }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Settings>> {
    ctx.require(Role::Admin)?;
    Ok(Json(settings_of(&st, &ctx).await?))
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

/// On `day`: started and not yet ended. `None`: the rows that have not ended (the latest register).
fn in_force(r: &Held, day: Option<Date>) -> bool {
    match day {
        Some(day) => r.effective_on <= day && r.ended_on.is_none_or(|end| end > day),
        None => r.ended_on.is_none(),
    }
}

async fn rows(st: &AppState, ctx: &CompanyCtx, kind: &str, as_of: Option<Date>) -> AppResult<Vec<Held>> {
    Ok(all_rows(st, ctx, kind).await?.into_iter().filter(|r| in_force(r, as_of)).collect())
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
    e.finish()?;
    let (bos, warn) = beneficial(&req.people);
    let cfg = settings_of(&st, &ctx).await?;
    // The company row is held, so a double submit cannot add the same register twice.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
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
            "filing": !exempt(&cfg.jurisdiction),
        })),
    ))
}

async fn list_beneficial(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<AsOf>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let day = as_of_date(&q)?;
    let people: Vec<Person> = rows(&st, &ctx, "shareholder", day).await?.into_iter().map(|r| r.person).collect();
    let (bos, warn) = beneficial(&people);
    Ok(Json(json!({ "beneficial": bos, "warn": warn, "as_of": day.map(|d| d.to_string()) })))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let cfg = settings_of(&st, &ctx).await?;
    let created: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT created_at FROM registers WHERE id = $1 AND company_id = $2 AND kind = 'shareholder'",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    let created = created.ok_or_else(AppError::not_found)?;
    let until = created + Duration::days(i64::from(cfg.retention_days.max(DEFAULT_RETENTION)));
    if OffsetDateTime::now_utc() < until {
        return Err(AppError::conflict(
            "register_retained",
            format!("This register entry is kept until {}", until.date()),
        ));
    }
    sqlx::query("DELETE FROM registers WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    ctx.audit(&st.db, "register.deleted", json!({ "register_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExportQuery {
    as_of: Option<String>,
    format: String,
    lang: String,
}

/// The register in English or Arabic (`lang=ar`), as a spreadsheet or a PDF (the report font draws Arabic names).
async fn export(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ExportQuery>) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let day = as_of_date(&AsOf { as_of: q.as_of.clone() })?;
    let people = rows(&st, &ctx, "shareholder", day).await?;
    let (bos, _) = beneficial(&people.iter().map(|r| r.person.clone()).collect::<Vec<_>>());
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
                "senior" => l("Senior manager", "مدير أول"),
                _ => l("Ownership of 25% or more", "ملكية بنسبة 25% أو أكثر"),
            };
            vec![b.name.clone(), b.percent.to_string(), basis]
        })
        .collect();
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
            l("Beneficial owners", "المالكين الفعليين"),
            vec![l("Name", "الاسم"), l("Percent", "النسبة المئوية"), l("Basis", "Basis")],
            owners,
        ),
    ];
    let format = if q.format == "pdf" { "pdf" } else { "xlsx" };
    ctx.audit(&st.db, "register.exported", json!({ "as_of": stamp, "format": format, "lang": lang })).await;
    if format == "pdf" {
        let company = ctx.profile(&st.db).await?.display_name().to_string();
        let title = l(
            "Register of beneficial owners and partners or shareholders",
            "سجل المالكين الفعليين والشركاء أو المساهمين",
        );
        let pdf = crate::reports::render_pdf(company, title, sheets).await?;
        return Ok(crate::io::download("application/pdf", format!("register-{stamp}.pdf"), pdf));
    }
    Ok(crate::io::download(crate::io::XLSX_TYPE, format!("register-{stamp}.xlsx"), crate::io::xlsx(&sheets)))
}

/// Prefer the legal identifier, falling back to the name only where the
/// register does not give one. Do not combine a namesake with a known parent.
pub async fn held_by_company(st: &AppState, ctx: &CompanyCtx, name: &str, id: &str) -> AppResult<Option<Decimal>> {
    let (name, id) = (v::fold(name), v::fold(id));
    let people = rows(st, ctx, "shareholder", None).await?;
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
/// its own answer, which defaults to losses continuing).
pub async fn continuity_keeps(
    st: &AppState,
    ctx: &CompanyCtx,
    froms: &[Date],
    to: Date,
) -> AppResult<Vec<Option<bool>>> {
    let all = all_rows(st, ctx, "shareholder").await?;
    let keeps = |from: Date| {
        if !all.iter().any(|r| in_force(r, Some(from))) {
            return None;
        }
        let mut days: Vec<Date> = all.iter().map(|r| r.effective_on).filter(|d| *d > from && *d <= to).collect();
        days.push(from);
        days.sort();
        days.dedup();
        let snapshots: Vec<_> = days
            .iter()
            .map(|d| {
                holdings(&all.iter().filter(|r| in_force(r, Some(*d))).map(|r| r.person.clone()).collect::<Vec<_>>())
            })
            .collect();
        Some(keeps_losses(continuity(&snapshots)))
    };
    Ok(froms.iter().map(|f| keeps(*f)).collect())
}

/// Owners at 50% or more, for the transfer-pricing list. A suggestion only: nothing is saved onto the profile.
async fn related(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let people = rows(&st, &ctx, "shareholder", None).await?;
    let (bos, _) = beneficial(&people.iter().map(|r| r.person.clone()).collect::<Vec<_>>());
    let mut seen: BTreeMap<Identity, (String, Decimal)> = BTreeMap::new();
    for r in &people {
        let p = &r.person;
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
    }
}
