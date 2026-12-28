//! Local sanctions screening. The list is public server data. A company's hits, and the reason a hit
//! was cleared, are sealed. Matching never sends a name anywhere: the only outbound call is an optional
//! download of the list itself, and that call goes through `AppState::outbound` (https, and residency).
//!
//! A partial match is potential, with five UAE business days (Saturday and Sunday are the weekend) to
//! file a partial name match report. A confirmed hit freezes the customer: invoices and payments are
//! refused until it is marked a false positive. Cabinet Decision 74/2020.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Weekday};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::AppState;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::CustomerData;
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Input};

const MATCH: f64 = 0.92;

#[derive(Clone, Debug)]
pub struct Listed {
    pub name: String,
    pub name_key: String,
    pub dob: Option<Date>,
    pub kind: String,
}

/// NFKC, no diacritics, Arabic letter forms folded, a small transliteration so Mohamed, Muhammad and
/// Mohammed match, tokens sorted.
pub fn name_key(s: &str) -> String {
    let spaced = s.replace(['-', '\'', '’'], " ").replace('ـ', ""); // the tatweel only stretches a word
    let folded = v::fold(&spaced);
    // NFD leaves hamza and madda as marks after their letter (أ is ا and U+0654): dropped with the harakat.
    let mark = |c: &char| matches!(c, '\u{0300}'..='\u{036f}' | '\u{064b}'..='\u{065f}' | '\u{0670}');
    let plain: String = folded.nfd().filter(|c| !mark(c)).collect();
    let shaped: String = plain.chars().map(arabic_form).collect();
    let mut tokens: Vec<String> = shaped.split_whitespace().map(transliterate).filter(|t| !t.is_empty()).collect();
    tokens.sort();
    tokens.join(" ")
}

fn arabic_form(c: char) -> char {
    match c {
        'ٱ' => 'ا',
        'ة' => 'ه',
        'ى' => 'ي',
        _ => c,
    }
}

fn transliterate(tok: &str) -> String {
    match tok {
        "mohamed" | "mohammed" | "muhammad" | "muhamad" | "mohamad" | "muhammed" => "muhammad".into(),
        "al" | "el" => "al".into(),
        other => other.to_string(),
    }
}

fn jaro(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return 0.0;
    }
    let dist = n.max(m) / 2;
    let dist = dist.saturating_sub(1);
    let mut am = vec![false; n];
    let mut bm = vec![false; m];
    let mut matches = 0usize;
    for i in 0..n {
        let start = i.saturating_sub(dist);
        let end = (i + dist + 1).min(m);
        for j in start..end {
            if bm[j] || a[i] != b[j] {
                continue;
            }
            am[i] = true;
            bm[j] = true;
            matches += 1;
            break;
        }
    }
    if matches == 0 {
        return 0.0;
    }
    let mut k = 0;
    let mut trans = 0.0;
    for i in 0..n {
        if !am[i] {
            continue;
        }
        while !bm[k] {
            k += 1;
        }
        if a[i] != b[k] {
            trans += 1.0;
        }
        k += 1;
    }
    let matches = matches as f64;
    (matches / n as f64 + matches / m as f64 + (matches - trans / 2.0) / matches) / 3.0
}

pub fn winkler(a: &str, b: &str) -> f64 {
    let j = jaro(a, b);
    let prefix = a.chars().zip(b.chars()).take(4).take_while(|(x, y)| x == y).count() as f64;
    j + prefix * 0.1 * (1.0 - j)
}

fn dob_ok(listed: Option<Date>, customer: Option<Date>) -> bool {
    match (listed, customer) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The best listed person this name could be, when the score is high enough and the dates of birth
/// do not contradict each other.
pub fn best_match<'a>(name: &str, dob: Option<Date>, list: &'a [Listed]) -> Option<(&'a Listed, f64)> {
    let key = name_key(name);
    let mut best: Option<(&Listed, f64)> = None;
    for e in list {
        if !dob_ok(e.dob, dob) {
            continue;
        }
        let score = if e.name_key == key { 1.0 } else { winkler(&key, &e.name_key) };
        if score + f64::EPSILON < MATCH {
            continue;
        }
        if best.as_ref().is_none_or(|(_, s)| score > *s) {
            best = Some((e, score));
        }
    }
    best
}

/// Five UAE business days after `from`. Saturday and Sunday are not business days.
pub fn business_days(from: Date, n: i32) -> Date {
    let mut d = from;
    let mut left = n;
    while left > 0 {
        d = d.next_day().expect("date");
        if !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday) {
            left -= 1;
        }
    }
    d
}

/// UN consolidated-list XML, or a workbook whose first sheet has `name` and `dob` columns.
/// Neither panics on a bad file: an unreadable file is an empty list.
pub fn parse_list(bytes: &[u8], filename: &str) -> Vec<Listed> {
    if filename.to_ascii_lowercase().ends_with(".xlsx") || bytes.starts_with(b"PK") {
        parse_xlsx(bytes).unwrap_or_default()
    } else {
        parse_xml(bytes).unwrap_or_default()
    }
}

fn parse_xml(bytes: &[u8]) -> Result<Vec<Listed>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let doc = v::xml(text).map_err(|_| ())?;
    let mut out = Vec::new();
    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        let tag = node.tag_name().name();
        if tag != "INDIVIDUAL" && tag != "ENTITY" {
            continue;
        }
        let mut parts = Vec::new();
        let mut dob = None;
        for child in node.descendants().filter(|n| n.is_element()) {
            let name = child.tag_name().name();
            let value = child.text().unwrap_or("").trim();
            if value.is_empty() {
                continue;
            }
            if matches!(name, "FIRST_NAME" | "SECOND_NAME" | "THIRD_NAME" | "FOURTH_NAME" | "NAME") {
                parts.push(value.to_string());
            }
            if name == "DATE" || name == "YEAR" {
                dob = dob.or_else(|| v::parse_date(value));
            }
        }
        if parts.is_empty() {
            continue;
        }
        let name = parts.join(" ");
        out.push(Listed {
            name_key: name_key(&name),
            name,
            dob,
            kind: if tag == "ENTITY" { "entity" } else { "person" }.into(),
        });
    }
    Ok(out)
}

fn parse_xlsx(bytes: &[u8]) -> Result<Vec<Listed>, ()> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| ())?;
    let shared = read_zip(&mut zip, "xl/sharedStrings.xml").unwrap_or_default();
    let strings = shared_strings(&shared);
    let sheet = read_zip(&mut zip, "xl/worksheets/sheet1.xml")?;
    let doc = v::xml(&sheet).map_err(|_| ())?;
    let mut rows = Vec::new();
    for row in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "row") {
        let mut cells = Vec::new();
        for c in row.children().filter(|n| n.is_element() && n.tag_name().name() == "c") {
            cells.push(cell_text(c, &strings));
        }
        if cells.iter().any(|c| !c.is_empty()) {
            rows.push(cells);
        }
    }
    let Some(header) = rows.first() else { return Ok(Vec::new()) };
    let col = |want: &str| header.iter().position(|h| h.eq_ignore_ascii_case(want));
    let (Some(name_at), dob_at) = (col("name"), col("dob")) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for row in rows.iter().skip(1) {
        let name = row.get(name_at).map(|s| s.trim()).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let dob = dob_at.and_then(|i| row.get(i)).and_then(|s| v::parse_date(s.trim()));
        out.push(Listed { name_key: name_key(name), name: name.to_string(), dob, kind: "person".into() });
    }
    Ok(out)
}

/// One part, refused when it unpacks to more than 64 MB (a small upload must not expand into much more).
fn read_zip(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Result<String, ()> {
    const MAX: u64 = 64 << 20;
    let file = zip.by_name(name).map_err(|_| ())?;
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(file, MAX + 1), &mut s).map_err(|_| ())?;
    if s.len() as u64 > MAX {
        return Err(());
    }
    Ok(s)
}

fn shared_strings(xml: &str) -> Vec<String> {
    let Ok(doc) = v::xml(xml) else { return Vec::new() };
    doc.descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "si")
        .map(|si| {
            si.descendants().filter(|n| n.is_element() && n.tag_name().name() == "t").filter_map(|t| t.text()).collect()
        })
        .collect()
}

fn cell_text(c: roxmltree::Node, shared: &[String]) -> String {
    let inline = c.descendants().find(|n| n.is_element() && n.tag_name().name() == "t").and_then(|t| t.text());
    if let Some(t) = inline {
        return t.to_string();
    }
    let v = c.descendants().find(|n| n.is_element() && n.tag_name().name() == "v").and_then(|t| t.text()).unwrap_or("");
    if c.attribute("t") == Some("s") {
        v.parse::<usize>().ok().and_then(|i| shared.get(i)).cloned().unwrap_or_default()
    } else {
        v.to_string()
    }
}

/// A loaded list: its version's name and the people on it, `ids[i]` the entry of `people[i]`.
struct List {
    id: Uuid,
    version: String,
    ids: Vec<Uuid>,
    people: Vec<Listed>,
}

/// The list this company loaded, when screening is on. Only its own upload counts: a list another company loaded
/// never screens or holds this company's contacts. In a transaction of [`CompanyCtx::begin`] the list, or having
/// none, stays the company's until it ends: one loaded meanwhile waits ([`upload`]), then screens what was saved here.
async fn company_list(db: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Option<List>> {
    let Some(row) = sqlx::query(
        "SELECT l.id, l.version FROM screening_settings s JOIN sanctions_lists l ON l.id = s.list_id \
         WHERE s.company_id = $1 AND s.enabled FOR SHARE OF s",
    )
    .bind(ctx.id)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = row.get("id");
    let rows = sqlx::query("SELECT id, name, dob, kind FROM sanctions_entries WHERE list_id = $1")
        .bind(id)
        .fetch_all(&mut *db)
        .await?;
    // The key from the name as `name_key` spells it now: a list imported before it changed matches the same way.
    let people = rows
        .iter()
        .map(|r| {
            let name: String = r.get("name");
            Listed { name_key: name_key(&name), name, dob: r.get("dob"), kind: r.get("kind") }
        })
        .collect();
    Ok(Some(List { id, version: row.get("version"), ids: rows.iter().map(|r| r.get("id")).collect(), people }))
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct HitData {
    reason: Option<String>,
    score: String,
    /// The contact's name key and date of birth when last screened: a false positive clears only that contact as it
    /// was (none on hits made before they were kept: the next screening opens those again).
    name_key: Option<String>,
    dob: Option<String>,
    /// Who it matched, name and date of birth as on the list then: another server has no copy of the list itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    listed: Option<(String, Option<String>)>,
}

fn born(c: &CustomerData) -> Option<Date> {
    c.cdd.as_ref().and_then(|d| d.dob.as_deref()).and_then(v::parse_date)
}

/// Screens customers in the transaction that writes them, when this company has screening on: none is stored without
/// its hold. Every write of a customer calls it.
pub async fn screen_customers(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    customers: &[(Uuid, &CustomerData)],
) -> AppResult<()> {
    let Some(list) = company_list(tx, ctx).await? else { return Ok(()) };
    for (id, c) in customers {
        screen_against(tx, ctx, &list, "customer", *id, &c.name, born(c)).await?;
    }
    Ok(())
}

/// [`screen_customers`] for a supplier's profile.
pub async fn screen_supplier(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, name: &str) -> AppResult<()> {
    match company_list(tx, ctx).await? {
        Some(list) => screen_against(tx, ctx, &list, "supplier", id, name, None).await,
        None => Ok(()),
    }
}

/// Screens one contact. A new list version, another name or date of birth, or another listed person re-opens a false
/// positive. Editing a contact never lifts a hold: a hit goes only when its listed person is no longer on the list
/// (delisted, the freeze ends; Cabinet Decision 74/2020).
async fn screen_against(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    List { version, ids, people, .. }: &List,
    kind: &str,
    contact: Uuid,
    name: &str,
    dob: Option<Date>,
) -> AppResult<()> {
    let found = best_match(name, dob, people);
    let (key, born) = (name_key(name), dob.map(|d| d.to_string()));
    let person = |p: &Listed| (p.name_key.clone(), p.dob.map(|d| d.to_string()));
    let existing = sqlx::query(
        "SELECT h.id, h.status, h.list_version, h.deadline, h.data, e.name, e.dob FROM screening_hits h \
         LEFT JOIN sanctions_entries e ON e.id = h.entry_id \
         WHERE h.company_id = $1 AND h.kind = $2 AND h.contact_id = $3 FOR UPDATE OF h",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(contact)
    .fetch_optional(&mut *tx)
    .await?;
    let prev: HitData = existing
        .as_ref()
        .and_then(|r| open_doc(&ctx.dek, "screening_hits", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice()).ok())
        .unwrap_or_default();
    // Who the hit was about: hits made before the name was kept in them say it through their list's entry.
    let matched: Option<(String, Option<String>)> =
        prev.listed.as_ref().map(|(n, d)| (name_key(n), d.clone())).or_else(|| {
            let r = existing.as_ref()?;
            let name: String = r.get::<Option<String>, _>("name")?;
            Some((name_key(&name), r.get::<Option<Date>, _>("dob").map(|d| d.to_string())))
        });
    let same_contact = prev.name_key.as_deref() == Some(key.as_str()) && prev.dob == born;
    let Some((entry, score)) = found else {
        if let Some(row) = existing {
            let delisted = match &matched {
                Some(m) => !people.iter().any(|p| person(p) == *m),
                // Unknown (its list stayed on another server): the same contact no longer matches anyone, or an admin
                // decides.
                None => same_contact,
            };
            if delisted {
                sqlx::query("DELETE FROM screening_hits WHERE id = $1")
                    .bind(row.get::<Uuid, _>("id"))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        return Ok(());
    };
    let entry_id = people.iter().position(|p| person(p) == person(entry)).map(|i| ids[i]);
    let deadline = business_days(crate::invoices::today(), 5);
    let listed = Some((entry.name.clone(), entry.dob.map(|d| d.to_string())));
    if let Some(row) = existing {
        let id: Uuid = row.get("id");
        let status: String = row.get("status");
        let same_version = row.get::<String, _>("list_version") == *version;
        let same_entry = same_version && matched == Some(person(entry));
        if same_version && (status == "confirmed" || (same_entry && same_contact)) {
            return Ok(());
        }
        let new_status = if status == "confirmed" { "confirmed" } else { "potential" };
        // An open hit following its contact keeps the report's deadline; a reopened or new match starts it again.
        let deadline =
            if same_entry && status == "potential" { row.get::<Option<Date>, _>("deadline") } else { Some(deadline) };
        let data =
            HitData { reason: prev.reason, score: format!("{score:.3}"), name_key: Some(key), dob: born, listed };
        sqlx::query(
            "UPDATE screening_hits SET list_version = $2, entry_id = $3, status = $4, deadline = $5, data = $6 WHERE id = $1",
        )
        .bind(id)
        .bind(version)
        .bind(entry_id)
        .bind(new_status)
        .bind(deadline)
        .bind(seal_doc(&ctx.dek, "screening_hits", id, &data))
        .execute(&mut *tx)
        .await?;
        if status == "false_positive" {
            ctx.audit_tx(tx, "screening.hit", json!({ "hit_id": id, "kind": kind, "contact_id": contact })).await?;
        }
        return Ok(());
    }
    let id = Uuid::now_v7();
    let data = HitData { reason: None, score: format!("{score:.3}"), name_key: Some(key), dob: born, listed };
    let made = sqlx::query(
        "INSERT INTO screening_hits (id, company_id, kind, contact_id, list_version, entry_id, status, deadline, data) \
         VALUES ($1, $2, $3, $4, $5, $6, 'potential', $7, $8) ON CONFLICT (company_id, kind, contact_id) DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(kind)
    .bind(contact)
    .bind(version)
    .bind(entry_id)
    .bind(deadline)
    .bind(seal_doc(&ctx.dek, "screening_hits", id, &data))
    .execute(&mut *tx)
    .await?;
    if made.rows_affected() > 0 {
        ctx.audit_tx(tx, "screening.hit", json!({ "hit_id": id, "kind": kind, "contact_id": contact })).await?;
    }
    Ok(())
}

/// A stored hit holds on its own while screening is on: also in a company restored on a server without its list.
async fn blocking(st: &AppState, ctx: &CompanyCtx, kind: &str, contact: Uuid, confirmed_only: bool) -> AppResult<bool> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT h.status FROM screening_hits h JOIN screening_settings s ON s.company_id = h.company_id AND s.enabled \
         WHERE h.company_id = $1 AND h.kind = $2 AND h.contact_id = $3",
    )
    .bind(ctx.id)
    .bind(kind)
    .bind(contact)
    .fetch_optional(&st.db)
    .await?;
    Ok(match status.as_deref() {
        Some("confirmed") => true,
        Some("potential") => !confirmed_only,
        _ => false,
    })
}

pub async fn hold_customer(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<()> {
    // A list not screened against everybody yet: this customer now, the others by [`catch_up`].
    if pending(st, ctx).await? {
        match crate::customers::load(&st.db, ctx, customer).await {
            Ok(c) => {
                let mut tx = ctx.begin(&st.db).await?;
                screen_customers(&mut tx, ctx, &[(customer, &c.data)]).await?;
                tx.commit().await?;
            }
            Err(AppError::Api { code: "not_found", .. }) => {} // in the trash: screened when it is taken out
            Err(e) => return Err(e),
        }
    }
    if blocking(st, ctx, "customer", customer, false).await? {
        return Err(AppError::conflict(
            "sanctions_hold",
            "This customer is on hold until the screening hit is cleared",
        ));
    }
    Ok(())
}

/// Also called under the batch's locks. Only a hit an admin confirmed holds a supplier, so a screening still under way
/// has none to add.
pub async fn hold_supplier_confirmed(st: &AppState, ctx: &CompanyCtx, supplier: Uuid) -> AppResult<()> {
    // A supplier profile and a customer record are screened under their own kind. Either confirmed hit blocks.
    if blocking(st, ctx, "supplier", supplier, true).await? || blocking(st, ctx, "customer", supplier, true).await? {
        return Err(AppError::conflict(
            "sanctions_hold",
            "This supplier is a confirmed sanctions hit and the batch cannot be approved",
        ));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UploadIn {
    version: String,
    filename: String,
    file: String,
}

async fn upload(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<UploadIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    ctx.require(Role::Admin)?;
    let version = req.version.trim().to_string();
    if version.is_empty() || version.len() > 80 {
        return Err(AppError::field("version", "invalid"));
    }
    use base64::Engine;
    let raw = req.file.split_once(";base64,").map(|(_, d)| d).unwrap_or(req.file.as_str());
    let bytes =
        base64::engine::general_purpose::STANDARD.decode(raw).map_err(|_| AppError::field("file", "invalid"))?;
    let listed = parse_list(&bytes, &req.filename);
    if listed.is_empty() {
        return Err(AppError::field("file", "empty"));
    }
    let mut tx = crate::db::begin(&st.db).await?;
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO sanctions_lists (id, version, source) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(&version)
        .bind(if req.filename.to_ascii_lowercase().ends_with(".xlsx") { "xlsx" } else { "un" })
        .execute(&mut *tx)
        .await?;
    for e in &listed {
        sqlx::query(
            "INSERT INTO sanctions_entries (id, list_id, name, name_key, dob, kind) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(&e.name)
        .bind(&e.name_key)
        .bind(e.dob)
        .bind(&e.kind)
        .execute(&mut *tx)
        .await?;
    }
    // Every write of a contact holds the company row until it commits (`CompanyCtx::begin`): one that found no list to
    // screen with is waited for here, so that the screening below reads its contacts.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO screening_settings (company_id, enabled, list_version, list_id) VALUES ($1, true, $2, $3) \
         ON CONFLICT (company_id) DO UPDATE SET enabled = true, list_version = EXCLUDED.list_version, \
         list_id = EXCLUDED.list_id, screened = false",
    )
    .bind(ctx.id)
    .bind(&version)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "screening.list_loaded", json!({ "version": version, "entries": listed.len() })).await;
    catch_up(&st, &ctx).await?;
    Ok((StatusCode::CREATED, Json(json!({ "version": version, "entries": listed.len() }))))
}

/// Whether a list was loaded that not every contact was screened against yet.
async fn pending(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM screening_settings WHERE company_id = $1 AND enabled AND NOT screened)",
    )
    .bind(ctx.id)
    .fetch_one(&st.db)
    .await?)
}

/// Screens every customer and supplier against a list loaded since they were last all screened, one pass at a time. A
/// screening that was interrupted is finished at the next visit (`registry::automate`); what a hold would stop meanwhile
/// screens its own customer ([`hold_customer`]).
pub async fn catch_up(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    if !pending(st, ctx).await? {
        return Ok(());
    }
    let passes = async {
        while pending(st, ctx).await? {
            let Some(list) = company_list(&mut *st.db.acquire().await?, ctx).await? else { break };
            // Another list loaded meanwhile: the pass stops, and starts again with that one.
            rescreen_company(st, ctx, &list).await?;
        }
        Ok::<_, AppError>(())
    };
    // Under way in another request: it also takes over a list loaded meanwhile.
    crate::with_lease(&st.db, &format!("screening:{}", ctx.id), passes).await?.unwrap_or(Ok(()))
}

/// One pass over all contacts, while `list` is still the company's.
async fn rescreen_company(st: &AppState, ctx: &CompanyCtx, list: &List) -> AppResult<()> {
    let customers = crate::customers::load_all(&st.db, ctx).await?;
    let suppliers = crate::suppliers::load_all(st, ctx).await?;
    let mut contacts: Vec<_> =
        customers.iter().map(|c| ("customer", c.id, c.data.name.as_str(), born(&c.data))).collect();
    contacts.extend(suppliers.iter().map(|p| ("supplier", p.id, p.data.name.as_str(), None)));
    for (kind, id, name, dob) in contacts {
        let mut tx = ctx.begin(&st.db).await?;
        let current = sqlx::query("SELECT 1 FROM screening_settings WHERE company_id = $1 AND list_id = $2 FOR SHARE")
            .bind(ctx.id)
            .bind(list.id)
            .fetch_optional(&mut *tx)
            .await?;
        if current.is_none() {
            return Ok(());
        }
        screen_against(&mut tx, ctx, list, kind, id, name, dob).await?;
        tx.commit().await?;
    }
    sqlx::query("UPDATE screening_settings SET screened = true WHERE company_id = $1 AND list_id = $2")
        .bind(ctx.id)
        .bind(list.id)
        .execute(&st.db)
        .await?;
    Ok(())
}

/// The company's list: `loaded` is false when screening is on without its list (a company restored from a backup, which
/// holds the decisions but not the public list), so nobody new is screened until an admin loads it again.
async fn current(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let row: Option<(bool, Option<String>, bool)> = sqlx::query_as(
        "SELECT enabled, list_version, list_id IS NOT NULL FROM screening_settings WHERE company_id = $1",
    )
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    let (enabled, version, loaded) = row.unwrap_or_default();
    Ok(Json(json!({ "enabled": enabled, "version": version, "loaded": loaded })))
}

async fn list_hits(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    let rows = sqlx::query(
        "SELECT h.id, h.kind, h.contact_id, h.list_version, h.status, h.deadline, h.data, e.name AS listed \
         FROM screening_hits h LEFT JOIN sanctions_entries e ON e.id = h.entry_id WHERE h.company_id = $1 ORDER BY h.id",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    // Who the hit is about, so the decision can be made: the company's own contact and the listed name.
    let customers: std::collections::HashMap<Uuid, String> =
        crate::customers::load_all(&st.db, &ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect();
    let suppliers: std::collections::HashMap<Uuid, String> =
        crate::suppliers::load_all(&st, &ctx).await?.into_iter().map(|p| (p.id, p.data.name)).collect();
    let mut out = Vec::new();
    for r in &rows {
        let id: Uuid = r.get("id");
        let data: HitData = open_doc(&ctx.dek, "screening_hits", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let (kind, contact): (String, Uuid) = (r.get("kind"), r.get("contact_id"));
        let name = if kind == "supplier" { suppliers.get(&contact) } else { customers.get(&contact) };
        out.push(json!({
            "id": id, "kind": kind, "contact_id": contact, "name": name,
            "listed_name": r.get::<Option<String>, _>("listed").or(data.listed.map(|(n, _)| n)),
            "list_version": r.get::<String, _>("list_version"), "status": r.get::<String, _>("status"),
            "deadline": r.get::<Option<Date>, _>("deadline").map(|d| d.to_string()),
            "reason": data.reason,
        }));
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    decision: String,
    reason: String,
}

async fn decide(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<DecisionIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if !matches!(req.decision.as_str(), "false_positive" | "confirmed" | "potential") {
        return Err(AppError::field("decision", "invalid"));
    }
    if req.decision != "potential" && req.reason.trim().is_empty() {
        return Err(AppError::field("reason", "required"));
    }
    if req.reason.trim().chars().count() > 2000 {
        return Err(AppError::field("reason", "too_long"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let row = sqlx::query("SELECT data FROM screening_hits WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let mut data: HitData = open_doc(&ctx.dek, "screening_hits", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    data.reason = Some(req.reason.trim().to_string());
    sqlx::query("UPDATE screening_hits SET status = $3, data = $4 WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(&req.decision)
        .bind(seal_doc(&ctx.dek, "screening_hits", id, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "screening.decision", json!({ "hit_id": id, "decision": req.decision })).await;
    Ok(Json(json!({ "id": id, "status": req.decision })))
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "screening_hits.data",
    aad: "screening_hits",
    select: "SELECT id, data FROM screening_hits WHERE company_id = $1",
    update: "UPDATE screening_hits SET data = $2 WHERE id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/screening/lists", get(current).post(upload))
        .route("/api/companies/{cid}/screening/hits", get(list_hits))
        .route("/api/companies/{cid}/screening/hits/{id}", axum::routing::put(decide))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mohamed_and_muhammad_with_the_same_birth_date_match() {
        let listed = Listed {
            name: "Muhammad Al-X".into(),
            name_key: name_key("Muhammad Al-X"),
            dob: Some(Date::from_calendar_date(1980, time::Month::January, 15).unwrap()),
            kind: "person".into(),
        };
        assert_eq!(name_key("Mohamed Al X"), name_key("Muhammad Al-X"));
        let dob = listed.dob;
        assert!(best_match("Mohamed Al X", dob, std::slice::from_ref(&listed)).is_some());
        let other = Date::from_calendar_date(1981, time::Month::January, 15).unwrap();
        assert!(best_match("Mohamed Al X", Some(other), &[listed]).is_none());
    }

    #[test]
    fn five_business_days_skip_the_weekend() {
        let fri = Date::from_calendar_date(2026, time::Month::May, 1).unwrap();
        assert_eq!(fri.weekday(), Weekday::Friday);
        assert_eq!(business_days(fri, 1).weekday(), Weekday::Monday);
        assert_eq!(business_days(fri, 5), Date::from_calendar_date(2026, time::Month::May, 8).unwrap());
    }

    #[test]
    fn a_broken_list_is_empty() {
        assert!(parse_list(b"not xml and not a zip", "list.xml").is_empty());
        assert!(parse_list(b"PK\x03\x04garbage", "list.xlsx").is_empty());
        let xml = br#"<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>Muhammad</FIRST_NAME><SECOND_NAME>Al-X</SECOND_NAME><INDIVIDUAL_DATE_OF_BIRTH><DATE>1980-01-15</DATE></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL></CONSOLIDATED_LIST>"#;
        let got = parse_list(xml, "un.xml");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name_key, name_key("Muhammad Al-X"));
    }

    #[test]
    fn arabic_spellings_of_one_name_match() {
        // Hamza and madda forms of alef, taa marbuta, alef maqsura and hamza seats are one letter for screening.
        assert_eq!(name_key("أحمد إبراهيم"), name_key("احمد ابراهيم"));
        assert_eq!(name_key("فاطمة مصطفى"), name_key("فاطمه مصطفي"));
        assert_eq!(name_key("مؤمن هانئ"), name_key("مومن هاني"));
        // Harakat and the tatweel are not letters.
        assert_eq!(name_key("مُحَمَّد السَّالِم"), name_key("محمد السالم"));
        assert_eq!(name_key("محـــمد"), name_key("محمد"));
        let listed =
            Listed { name: "آمنة".into(), name_key: name_key("آمنة"), dob: None, kind: "person".into() };
        assert_eq!(best_match("امنه", None, std::slice::from_ref(&listed)).map(|(_, s)| s), Some(1.0));
        assert_eq!((jaro("", "amna"), jaro("abc", "xyz"), jaro("amna", "amna")), (0.0, 0.0, 1.0));
    }

    #[test]
    fn an_xlsx_list_is_read_and_a_zip_bomb_is_not() {
        use std::io::Write;
        let xlsx = |parts: &[(&str, &[u8])]| {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (name, bytes) in parts {
                let deflated =
                    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
                w.start_file(*name, deflated).unwrap();
                w.write_all(bytes).unwrap();
            }
            w.finish().unwrap().into_inner()
        };
        let shared =
            br#"<sst><si><t>Name</t></si><si><t>DOB</t></si><si><r><t>Ivan </t></r><r><t>Petrov</t></r></si></sst>"#;
        let sheet = br#"<worksheet><sheetData>
            <row><c t="s"><v>0</v></c><c t="s"><v>1</v></c></row>
            <row><c t="s"><v>2</v></c><c><v>1970-03-01</v></c></row>
            <row><c t="inlineStr"><is><t>Acme Front LLC</t></is></c></row>
            <row><c t="inlineStr"><is><t> </t></is></c><c><v>1980-01-01</v></c></row>
            <row></row>
        </sheetData></worksheet>"#;
        let book = xlsx(&[("xl/sharedStrings.xml", shared), ("xl/worksheets/sheet1.xml", sheet)]);
        let got: Vec<(String, Option<Date>)> =
            parse_list(&book, "consolidated.xlsx").into_iter().map(|l| (l.name, l.dob)).collect();
        let born = Date::from_calendar_date(1970, time::Month::March, 1).unwrap();
        assert_eq!(got, [("Ivan Petrov".to_string(), Some(born)), ("Acme Front LLC".to_string(), None)]);
        // Without a name column, or a sheet, it lists nobody; a part unpacking to more than 64 MB is refused.
        let unnamed =
            br#"<worksheet><sheetData><row><c t="inlineStr"><is><t>Person</t></is></c></row></sheetData></worksheet>"#;
        assert!(parse_list(&xlsx(&[("xl/worksheets/sheet1.xml", unnamed)]), "x.xlsx").is_empty());
        assert!(parse_list(&xlsx(&[("xl/sharedStrings.xml", shared)]), "x.xlsx").is_empty());
        let bomb = vec![b' '; (64 << 20) + 1];
        assert!(parse_xlsx(&xlsx(&[("xl/worksheets/sheet1.xml", &bomb)])).is_err());
    }
}
