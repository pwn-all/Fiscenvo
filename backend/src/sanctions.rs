//! Local sanctions screening. The list is public server data. A company's hits, and the reason a hit
//! was cleared, are sealed. Matching never sends a name anywhere: the only outbound call is an optional
//! download of the list itself, and that call goes through `AppState::outbound` (https, and residency).
//!
//! A partial match is potential, with five UAE business days (Saturday and Sunday are the weekend) to
//! file a partial name match report. A confirmed hit freezes the customer: invoices and payments are
//! refused until it is marked a false positive. Cabinet Decision 74/2020.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Weekday};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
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
    /// The first full date of birth listed: with the name, which entry a match is about ([`screen_against`]).
    pub dob: Option<Date>,
    pub kind: String,
    /// Its further names: aliases of any quality, and names in their original script.
    pub aliases: Vec<Alias>,
    /// The days it may be born on, each from and to (ISO dates); none: not known.
    pub born: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Alias {
    pub name: String,
    /// The list calls the alias of low quality: it matches too, and is shown as such to who decides.
    pub low: bool,
    #[serde(skip)]
    pub key: String,
}

impl Listed {
    /// `others`: its names besides `name`, as written on the list, and whether of low quality.
    fn new(name: String, others: &[(&str, bool)], dob: Option<Date>, born: Vec<(String, String)>, kind: &str) -> Self {
        let main = name_key(&name);
        let mut aliases: Vec<Alias> = std::iter::once(&(name.as_str(), false))
            .chain(others)
            .flat_map(|(raw, low)| {
                names_in(raw).into_iter().map(|name| Alias { key: name_key(&name), name, low: *low })
            })
            .filter(|a| !a.key.is_empty() && a.key != main)
            .collect();
        // Listed twice, the better quality counts.
        aliases.sort_by(|a, b| (&a.key, a.low).cmp(&(&b.key, b.low)));
        aliases.dedup_by(|a, b| a.key == b.key);
        Self { name_key: main, name, dob, kind: kind.into(), aliases, born }
    }
}

/// The names written in one field of a list: "A; B", "A (B; C)" and "A (original script: B)" hold several, "A, born
/// in …" one and a remark. One plain word in brackets is an abbreviation or a remark ("(LJ)", "(KENYA)"), not a name.
fn names_in(raw: &str) -> Vec<String> {
    let (mut outside, mut inside, mut depth) = (String::new(), String::new(), 0u32);
    for c in raw.chars() {
        match c {
            '(' => {
                depth += 1;
                inside.push(';');
            }
            ')' => depth = depth.saturating_sub(1),
            _ if depth > 0 => inside.push(c),
            _ => outside.push(c),
        }
    }
    let outside = outside.split(';').filter_map(|s| s.split(" born ").next());
    let inside = inside
        .split(';')
        .filter_map(|s| s.rsplit(':').next())
        .filter(|s| !s.is_ascii() || s.split_whitespace().count() > 1);
    outside
        .chain(inside)
        .map(|s| s.replace([',', '"', '“', '”'], " ").split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect()
}

/// NFKC, no diacritics, Arabic letter forms folded, no punctuation ("L.L.C." is one word), a small transliteration so
/// Mohamed, Muhammad and Mohammed match, tokens sorted. A key of its own output is the same key.
pub fn name_key(s: &str) -> String {
    let folded = v::fold(&s.replace('ـ', "")); // the tatweel only stretches a word
    // NFD leaves hamza and madda as marks after their letter (أ is ا and U+0654): dropped with the harakat.
    let mark = |c: &char| matches!(c, '\u{0300}'..='\u{036f}' | '\u{064b}'..='\u{065f}' | '\u{0670}');
    // The letters U+02B9 to U+02BF are apostrophes of transliterations.
    let written = |c: char| (c.is_alphanumeric() || is_combining_mark(c)) && !('\u{02b9}'..='\u{02bf}').contains(&c);
    let spaced: String =
        folded.nfd().filter(|c| !mark(c)).map(|c| if written(c) || c == '.' { arabic_form(c) } else { ' ' }).collect();
    let mut tokens: Vec<String> =
        spaced.split_whitespace().flat_map(words).map(|t| transliterate(&t)).filter(|t| !t.is_empty()).collect();
    tokens.sort();
    tokens.join(" ")
}

/// Letters with a point after each are one word ("l.l.c."); other points stand between words ("j.smith").
fn words(token: &str) -> Vec<String> {
    let parts: Vec<&str> = token.split('.').filter(|p| !p.is_empty()).collect();
    if parts.iter().all(|p| p.chars().count() == 1) {
        vec![parts.concat()]
    } else {
        parts.into_iter().map(str::to_string).collect()
    }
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

/// A date contradicts a listed entry only when it fits none of its dates of birth.
fn dob_ok(born: &[(String, String)], contact: Option<&str>) -> bool {
    contact.is_none_or(|d| born.is_empty() || born.iter().any(|(from, to)| from.as_str() <= d && d <= to.as_str()))
}

/// The keys of a contact's names, each once, the display name first.
fn name_keys(names: &[&str]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in names.iter().map(|n| name_key(n)) {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

pub struct Found<'a> {
    pub entry: &'a Listed,
    /// The further name of the entry that matched, when not its main one.
    pub alias: Option<&'a Alias>,
    pub score: f64,
}

/// Whether two keys can reach `MATCH` at all, without comparing them: Jaro counts at most the letters both have. `bag`:
/// how often `a` has each letter (some share a place, which only lets more through).
fn may_match(a: &[char], bag: &[u8; 64], b: &str) -> bool {
    let (mut left, mut n, mut common) = (*bag, 0u32, 0u32);
    for c in b.chars() {
        n += 1;
        let place = &mut left[c as usize % 64];
        if *place > 0 {
            *place -= 1;
            common += 1;
        }
    }
    if common == 0 {
        return false;
    }
    let common = f64::from(common);
    let jaro = (common / a.len() as f64 + common / f64::from(n) + 1.0) / 3.0;
    jaro + 0.4 * (1.0 - jaro) + 1e-9 >= MATCH
}

/// The best listed person or entity a contact of these names could be, when the score is high enough and the dates of
/// birth do not contradict each other, besides those of `skip` (somebody said it is not them). Of equal scores a main
/// name comes before an alias, and one of low quality last.
fn best_other<'a>(
    names: &[&str],
    dob: Option<Date>,
    list: &'a [Listed],
    skip: impl Fn(&Listed) -> bool,
) -> Option<Found<'a>> {
    let dob = dob.map(|d| d.to_string());
    let keys: Vec<(String, Vec<char>, [u8; 64])> = name_keys(names)
        .into_iter()
        .map(|key| {
            let (letters, mut bag) = (key.chars().collect::<Vec<_>>(), [0u8; 64]);
            letters.iter().for_each(|c| bag[*c as usize % 64] = bag[*c as usize % 64].saturating_add(1));
            (key, letters, bag)
        })
        .collect();
    let mut best: Option<((f64, u8), Found)> = None;
    for entry in list.iter().filter(|e| dob_ok(&e.born, dob.as_deref())) {
        let listed = std::iter::once((entry.name_key.as_str(), None, 2))
            .chain(entry.aliases.iter().map(|a| (a.key.as_str(), Some(a), u8::from(!a.low))));
        for (key, alias, grade) in listed {
            for (contact, letters, bag) in &keys {
                if !may_match(letters, bag, key) {
                    continue;
                }
                let score = if key == contact { 1.0 } else { winkler(contact, key) };
                if score + f64::EPSILON >= MATCH
                    && best.as_ref().is_none_or(|(b, _)| (score, grade) > *b)
                    && !skip(entry)
                {
                    best = Some(((score, grade), Found { entry, alias, score }));
                }
            }
        }
    }
    best.map(|(_, found)| found)
}

/// [`best_other`] with nobody left out.
pub fn best_match<'a>(names: &[&str], dob: Option<Date>, list: &'a [Listed]) -> Option<Found<'a>> {
    best_other(names, dob, list, |_| false)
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
        let (mut parts, mut others) = (Vec::new(), Vec::new());
        let (mut dob, mut born) = (None, Vec::new());
        for child in node.descendants().filter(|n| n.is_element()) {
            let value = child.text().unwrap_or("").trim();
            match child.tag_name().name() {
                "FIRST_NAME" | "SECOND_NAME" | "THIRD_NAME" | "FOURTH_NAME" | "NAME" if !value.is_empty() => {
                    parts.push(value)
                }
                "NAME_ORIGINAL_SCRIPT" => others.push((value, false)),
                "INDIVIDUAL_ALIAS" | "ENTITY_ALIAS" => {
                    if let Some(name) = field(child, "ALIAS_NAME") {
                        others.push((name, field(child, "QUALITY").is_some_and(|q| q.eq_ignore_ascii_case("low"))));
                    }
                }
                "INDIVIDUAL_DATE_OF_BIRTH" => {
                    dob = dob.or_else(|| field(child, "DATE").and_then(v::parse_date));
                    born.extend(born_in(child));
                }
                // An alias's own.
                "DATE_OF_BIRTH" => born.extend(days(value)),
                _ => {}
            }
        }
        if parts.is_empty() {
            continue;
        }
        let kind = if tag == "ENTITY" { "entity" } else { "person" };
        out.push(Listed::new(parts.join(" "), &others, dob, born, kind));
    }
    Ok(out)
}

/// The text of `node`'s child element `tag`, when it has any.
fn field<'a>(node: roxmltree::Node<'a, '_>, tag: &str) -> Option<&'a str> {
    let child = node.children().find(|c| c.tag_name().name() == tag)?;
    child.text().map(str::trim).filter(|t| !t.is_empty())
}

/// The days a full date or a year alone stands for.
fn days(s: &str) -> Option<(String, String)> {
    if let Some(d) = v::parse_date(s) {
        return Some((d.to_string(), d.to_string()));
    }
    let year = s.len() == 4 && s.parse::<u16>().is_ok_and(|y| (1900..2200).contains(&y));
    year.then(|| (format!("{s}-01-01"), format!("{s}-12-31")))
}

/// The days one listed date of birth stands for. An approximate one, or one only described ("Nov. 1973", "30-35 years
/// old"), contradicts no date.
fn born_in(d: roxmltree::Node) -> Option<(String, String)> {
    const ANY: (&str, &str) = ("0000-01-01", "9999-12-31");
    let get = |tag: &str| field(d, tag);
    let exact = match get("TYPE_OF_DATE") {
        Some(t) if t.eq_ignore_ascii_case("approximately") => None,
        _ => get("DATE").or(get("YEAR")).and_then(days).or_else(|| {
            let (from, to) = (days(get("FROM_YEAR")?)?, days(get("TO_YEAR")?)?);
            Some((from.0, to.1))
        }),
    };
    exact.or_else(|| {
        let said = ["DATE", "YEAR", "FROM_YEAR", "TO_YEAR", "NOTE"].iter().any(|t| get(t).is_some());
        said.then(|| (ANY.0.into(), ANY.1.into()))
    })
}

fn parse_xlsx(bytes: &[u8]) -> Result<Vec<Listed>, ()> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| ())?;
    let shared = read_zip(&mut zip, "xl/sharedStrings.xml").unwrap_or_default();
    let strings = shared_strings(&shared);
    let first = first_sheet(&mut zip).unwrap_or_else(|| "xl/worksheets/sheet1.xml".into());
    let sheet = read_zip(&mut zip, &first)?;
    let doc = v::xml(&sheet).map_err(|_| ())?;
    let mut rows = Vec::new();
    for row in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "row") {
        // Each cell with its column: Excel leaves empty cells out of the file.
        let mut cells: Vec<(usize, String)> = Vec::new();
        for c in row.children().filter(|n| n.is_element() && n.tag_name().name() == "c") {
            let next = cells.last().map_or(0, |(at, _)| at + 1);
            cells.push((c.attribute("r").and_then(column).unwrap_or(next), cell_text(c, &strings)));
        }
        if cells.iter().any(|(_, c)| !c.is_empty()) {
            rows.push(cells);
        }
    }
    let Some(header) = rows.first() else { return Ok(Vec::new()) };
    let col = |want: &str| header.iter().find(|(_, h)| h.trim().eq_ignore_ascii_case(want)).map(|(at, _)| *at);
    let (Some(name_at), dob_at) = (col("name"), col("dob")) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for row in rows.iter().skip(1) {
        let cell = |at: usize| row.iter().find(|(i, _)| *i == at).map_or("", |(_, s)| s.trim());
        let name = cell(name_at);
        if name.is_empty() {
            continue;
        }
        let dob = dob_at.map_or("", cell);
        out.push(Listed::new(name.into(), &[], v::parse_date(dob), days(dob).into_iter().collect(), "person"));
    }
    Ok(out)
}

/// The file of the first worksheet a user sees: the workbook says the order, not the files' names.
fn first_sheet(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>) -> Option<String> {
    let (book, rels) = (read_zip(zip, "xl/workbook.xml").ok()?, read_zip(zip, "xl/_rels/workbook.xml.rels").ok()?);
    let (book, rels) = (v::xml(&book).ok()?, v::xml(&rels).ok()?);
    let shown = |s: &roxmltree::Node| s.attribute("state").is_none_or(|state| state == "visible");
    book.descendants().filter(|n| n.tag_name().name() == "sheet" && shown(n)).find_map(|sheet| {
        let id = sheet.attributes().find(|a| a.name() == "id" && a.namespace().is_some())?.value();
        let part = rels.descendants().find(|r| r.attribute("Id") == Some(id))?;
        let target =
            part.attribute("Target").filter(|_| part.attribute("Type").is_some_and(|t| t.ends_with("/worksheet")))?;
        Some(target.strip_prefix('/').map_or_else(|| format!("xl/{target}"), str::to_string))
    })
}

/// The column of a cell reference, from 0: "C3" is 2.
fn column(reference: &str) -> Option<usize> {
    let letters = reference.bytes().take_while(u8::is_ascii_alphabetic).take(4);
    letters.fold(0, |n, b| n * 26 + usize::from(b.to_ascii_uppercase() - b'A') + 1).checked_sub(1)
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
        .map(|si| runs(si).unwrap_or_default())
        .collect()
}

/// A cell's text: one run, or one for each stretch of formatting. `None`: it has none.
fn runs(node: roxmltree::Node) -> Option<String> {
    let mut texts = node.descendants().filter(|n| n.is_element() && n.tag_name().name() == "t").peekable();
    texts.peek()?;
    Some(texts.filter_map(|t| t.text()).collect())
}

fn cell_text(c: roxmltree::Node, shared: &[String]) -> String {
    if let Some(t) = runs(c) {
        return t;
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
    let rows =
        sqlx::query("SELECT id, name, dob, kind, aliases, born FROM sanctions_entries WHERE list_id = $1 ORDER BY id")
            .bind(id)
            .fetch_all(&mut *db)
            .await?;
    // The key from the name as `name_key` spells it now: a list imported before it changed matches the same way.
    let people = rows
        .iter()
        .map(|r| {
            let (name, dob): (String, Option<Date>) = (r.get("name"), r.get("dob"));
            let mut aliases = r.get::<sqlx::types::Json<Vec<Alias>>, _>("aliases").0;
            for a in &mut aliases {
                a.key = name_key(&a.name);
            }
            let mut born = r.get::<sqlx::types::Json<Vec<(String, String)>>, _>("born").0;
            // An entry of a list loaded before all dates were kept has its first one only.
            if born.is_empty() {
                born.extend(dob.map(|d| (d.to_string(), d.to_string())));
            }
            Listed { name_key: name_key(&name), name, dob, kind: r.get("kind"), aliases, born }
        })
        .collect();
    Ok(Some(List { id, version: row.get("version"), ids: rows.iter().map(|r| r.get("id")).collect(), people }))
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct HitData {
    reason: Option<String>,
    score: String,
    /// The keys of all the contact's names (each with its line end) and its date of birth when last screened: a false positive
    /// clears only that contact as it was (none on hits made before they were kept: the next screening opens those again).
    name_key: Option<String>,
    dob: Option<String>,
    /// Who it matched, name and date of birth as on the list then: another server has no copy of the list itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    listed: Option<(String, Option<String>)>,
    /// The further name of the listed one that matched, and whether the list calls it of low quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    alias: Option<(String, bool)>,
    /// Everybody listed whom somebody said this contact is not.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cleared: Vec<Cleared>,
}

/// One decision that a contact is not somebody listed: about that person, on that version of the list, and about the
/// contact as it was then ([`HitData::name_key`]). Anything else is looked at anew.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Cleared {
    listed: (String, Option<String>),
    /// Its name as on the list.
    name: String,
    version: String,
    name_key: String,
    dob: Option<String>,
    reason: Option<String>,
}

/// Who is listed: the main name's key and the date of birth, or without a full one the days listed instead (`Listed::born`).
type Person = (String, Option<String>);

fn person(p: &Listed) -> Person {
    let days = || p.born.iter().map(|(from, to)| format!("{from}..{to}")).collect::<Vec<_>>().join(",");
    (p.name_key.clone(), p.dob.map(|d| d.to_string()).or_else(|| (!p.born.is_empty()).then(days)))
}

/// Whether `who` is `p`. One kept without any day is each one of that name without a full date of birth.
fn is(who: &Person, p: &Listed) -> bool {
    *who == person(p) || who.1.is_none() && p.dob.is_none() && who.0 == p.name_key
}

/// A listed person's days of birth ([`Person`]) as somebody reads them: "1970-05-01", "1970", "1970-1975".
fn born_text(days: &str) -> Option<String> {
    let said = days.split(',').filter_map(|span| {
        let (from, to) = span.split_once("..").unwrap_or((span, span));
        let (year, last) = (from.get(..4)?, to.get(..4)?);
        match (from == to, year == last) {
            _ if last == "9999" => None, // described only
            (true, _) => Some(from.to_string()),
            (_, true) => Some(year.to_string()),
            _ => Some(format!("{year}-{last}")),
        }
    });
    let said = said.collect::<Vec<_>>().join(", ");
    (!said.is_empty()).then_some(said)
}

/// A stored hit.
struct Hit {
    id: Uuid,
    status: String,
    version: String,
    entry_id: Option<Uuid>,
    deadline: Option<Date>,
    /// Who it is about: hits made before the name was kept in them say it through their list's entry.
    matched: Option<Person>,
    data: HitData,
}

const HIT: &str = "SELECT h.id, h.kind, h.contact_id, h.status, h.list_version, h.entry_id, h.deadline, h.data, e.name, e.dob \
                   FROM screening_hits h LEFT JOIN sanctions_entries e ON e.id = h.entry_id WHERE h.company_id = $1";

impl Hit {
    fn read(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> Self {
        let id: Uuid = r.get("id");
        let data: HitData =
            open_doc(&ctx.dek, "screening_hits", id, r.get::<Vec<u8>, _>("data").as_slice()).unwrap_or_default();
        let matched = data.listed.as_ref().map(|(n, d)| (name_key(n), d.clone())).or_else(|| {
            let name: String = r.get::<Option<String>, _>("name")?;
            Some((name_key(&name), r.get::<Option<Date>, _>("dob").map(|d| d.to_string())))
        });
        Self {
            id,
            status: r.get("status"),
            version: r.get("list_version"),
            entry_id: r.get("entry_id"),
            deadline: r.get("deadline"),
            matched,
            data,
        }
    }

    /// Changes with whom the hit is about, the contact's names and date of birth, the list and the decision: what a
    /// person has to have seen to decide.
    fn revision(&self) -> String {
        let seen = (&self.matched, &self.data.name_key, &self.data.dob, &self.version, &self.status);
        crate::crypto::hex(&crate::crypto::sha256(&serde_json::to_vec(&seen).expect("a hit serialises"))[..16])
    }

    /// The decisions made on it, the one of a version that kept no list of them too.
    fn cleared(&self) -> Vec<Cleared> {
        let mut all = self.data.cleared.clone();
        if self.status == "false_positive"
            && let (Some(listed), Some(name_key)) = (&self.matched, &self.data.name_key)
            && !all.iter().any(|c| c.listed == *listed)
        {
            all.push(Cleared {
                listed: listed.clone(),
                name: self.data.listed.as_ref().map_or(&listed.0, |(n, _)| n).clone(),
                version: self.version.clone(),
                name_key: name_key.clone(),
                dob: self.data.dob.clone(),
                reason: self.data.reason.clone(),
            });
        }
        all
    }
}

fn born(c: &CustomerData) -> Option<Date> {
    c.cdd.as_ref().and_then(|d| d.dob.as_deref()).and_then(v::parse_date)
}

/// What a customer goes by: the names on its documents, in both languages, as well as the one on screen.
fn names(c: &CustomerData) -> Vec<&str> {
    [Some(&c.name), c.legal_name.as_ref(), c.legal_name_ar.as_ref()].into_iter().flatten().map(String::as_str).collect()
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
        screen_against(tx, ctx, &list, "customer", *id, &names(c), born(c)).await?;
    }
    Ok(())
}

/// A contact's names and date of birth as they are now, its row held until the transaction ends: an edit of it waits, or
/// is read here once saved. `None`: it is in the trash, and screened when it is taken out.
async fn contact_now(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    kind: &str,
    id: Uuid,
) -> AppResult<Option<(Vec<String>, Option<Date>)>> {
    let supplier = kind == "supplier";
    let row: Option<Vec<u8>> = sqlx::query_scalar(if supplier {
        "SELECT data FROM suppliers WHERE id = $1 AND company_id = $2 FOR SHARE"
    } else {
        "SELECT data FROM customers WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL FOR SHARE"
    })
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(tx)
    .await?;
    let Some(data) = row else { return Ok(None) };
    if supplier {
        let s: crate::suppliers::SupplierData = open_doc(&ctx.dek, "suppliers", id, &data)?;
        return Ok(Some((vec![s.name], None)));
    }
    let c: CustomerData = open_doc(&ctx.dek, "customers", id, &data)?;
    Ok(Some((names(&c).into_iter().map(str::to_string).collect(), born(&c))))
}

/// Screens one contact as it is now.
async fn screen_now(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, list: &List, kind: &str, id: Uuid) -> AppResult<()> {
    let Some((names, dob)) = contact_now(tx, ctx, kind, id).await? else { return Ok(()) };
    screen_against(tx, ctx, list, kind, id, &refs(&names), dob).await
}

fn refs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

/// [`screen_customers`] for a supplier's profile.
pub async fn screen_supplier(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid, name: &str) -> AppResult<()> {
    match company_list(tx, ctx).await? {
        Some(list) => screen_against(tx, ctx, &list, "supplier", id, &[name], None).await,
        None => Ok(()),
    }
}

/// The keys of a contact's names as a hit keeps them ([`HitData::name_key`]).
fn names_line(names: &[&str]) -> String {
    name_keys(names).iter().flat_map(|k| [k.as_str(), "\n"]).collect()
}

/// Whether a hit was about these names. One kept when only the display name was screened (no line end) still covers its
/// contact when none of the further names matches anyone.
fn same_names(kept: &str, names: &[&str], dob: Option<Date>, people: &[Listed]) -> bool {
    // As the keys are spelled now: one kept by an earlier version still had its punctuation.
    let kept = if kept.ends_with('\n') { names_line(&kept.lines().collect::<Vec<_>>()) } else { name_key(kept) };
    let display = names.first().is_some_and(|n| name_key(n) == kept);
    let further: Vec<&str> = names.iter().copied().filter(|n| name_key(n) != kept).collect();
    kept == names_line(names) || (display && best_match(&further, dob, people).is_none())
}

/// What screening a contact makes of its hit.
enum Verdict<'a> {
    Same,
    /// The listed person is no longer on the list.
    Gone,
    /// The hit as it is from now on.
    Hit {
        found: Found<'a>,
        status: &'static str,
        deadline: Option<Date>,
    },
}

/// Screens a contact against `list`, `hit` being what is kept about it. The best match nobody cleared counts, so a contact
/// like several listed people is held until each of them is. A decision covers one person, one version of the list and the
/// contact as it was; anything else opens it again. Editing a contact never lifts a hold: a hit goes only when its
/// listed person is no longer on the list (delisted, the freeze ends; Cabinet Decision 74/2020), and a confirmed one
/// stays about that person until then.
fn judge<'a>(list: &'a List, names: &[&str], dob: Option<Date>, hit: Option<&Hit>) -> Verdict<'a> {
    let (people, born) = (&list.people, dob.map(|d| d.to_string()));
    let new = || Some(business_days(crate::invoices::today(), 5));
    let Some(h) = hit else {
        return match best_match(names, dob, people) {
            Some(found) => Verdict::Hit { found, status: "potential", deadline: new() },
            None => Verdict::Same,
        };
    };
    let as_then = |key: &str, day: &Option<String>| *day == born && same_names(key, names, dob, people);
    let same_contact = h.data.name_key.as_deref().is_some_and(|k| as_then(k, &h.data.dob));
    let same_version = h.version == list.version;
    let listed = |who: &Person| people.iter().find(|p| is(who, p));
    let on_list = h.matched.as_ref().and_then(listed);
    if h.status == "confirmed" && (on_list.is_some() || h.matched.is_none()) {
        return match on_list {
            Some(entry) if !same_version => {
                let alias = h.data.alias.as_ref().and_then(|(n, _)| entry.aliases.iter().find(|a| a.name == *n));
                let score = h.data.score.parse().unwrap_or_default();
                Verdict::Hit { found: Found { entry, alias, score }, status: "confirmed", deadline: h.deadline }
            }
            // Who it is about is unknown (its list stayed on another server): the same contact no longer matches anyone,
            // or an admin decides.
            None if same_contact && best_match(names, dob, people).is_none() => Verdict::Gone,
            _ => Verdict::Same,
        };
    }
    let cleared = h.cleared();
    let skip = |p: &Listed| {
        cleared.iter().any(|c| is(&c.listed, p) && c.version == list.version && as_then(&c.name_key, &c.dob))
    };
    let Some(found) = best_other(names, dob, people, skip) else {
        // The decisions about others are worth keeping only where nothing is held.
        let decided = || h.status == "false_positive" && cleared.iter().any(|c| listed(&c.listed).is_some());
        let someone = on_list.is_some() || decided();
        let delisted = if h.matched.is_some() { !someone } else { same_contact };
        return if delisted { Verdict::Gone } else { Verdict::Same };
    };
    let same_person = same_version && h.matched.as_ref().is_some_and(|m| is(m, found.entry));
    if h.status == "potential" && same_person && same_contact {
        return Verdict::Same;
    }
    // An open hit following its contact keeps the report's deadline; a reopened or new match starts it again.
    let deadline = if h.status == "potential" && same_person { h.deadline } else { new() };
    Verdict::Hit { found, status: "potential", deadline }
}

/// Screens one contact of the names given, in the transaction that holds its row ([`judge`]).
async fn screen_against(
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    list: &List,
    kind: &str,
    contact: Uuid,
    names: &[&str],
    dob: Option<Date>,
) -> AppResult<()> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{HIT} AND h.kind = $2 AND h.contact_id = $3 FOR UPDATE OF h")))
        .bind(ctx.id)
        .bind(kind)
        .bind(contact)
        .fetch_optional(&mut *tx)
        .await?;
    let hit = row.as_ref().map(|r| Hit::read(ctx, r));
    let (Found { entry, alias, score }, status, deadline) = match judge(list, names, dob, hit.as_ref()) {
        Verdict::Same => return Ok(()),
        Verdict::Gone => {
            let id = hit.expect("only a hit goes").id;
            sqlx::query("DELETE FROM screening_hits WHERE id = $1").bind(id).execute(&mut *tx).await?;
            return Ok(());
        }
        Verdict::Hit { found, status, deadline } => (found, status, deadline),
    };
    let entry_id = list.people.iter().position(|p| person(p) == person(entry)).map(|i| list.ids[i]);
    let mut data = HitData {
        reason: None,
        score: format!("{score:.3}"),
        name_key: Some(names_line(names)),
        dob: dob.map(|d| d.to_string()),
        listed: Some((entry.name.clone(), person(entry).1)),
        alias: alias.map(|a| (a.name.clone(), a.low)),
        cleared: Vec::new(),
    };
    let id = hit.as_ref().map_or_else(Uuid::now_v7, |h| h.id);
    // A reopened or new match is told; one that only follows its contact, or a new list, is not.
    let told = hit.as_ref().is_none_or(|h| h.status != status);
    let written = if let Some(h) = hit {
        data.cleared = h.cleared();
        if h.matched.as_ref().is_some_and(|m| is(m, entry)) {
            data.reason = h.data.reason;
        }
        if status == "confirmed" {
            (data.name_key, data.dob) = (h.data.name_key, h.data.dob); // as it was when confirmed
        }
        sqlx::query(
            "UPDATE screening_hits SET list_version = $2, entry_id = $3, status = $4, deadline = $5, data = $6 WHERE id = $1",
        )
        .bind(id)
        .bind(&list.version)
        .bind(entry_id)
        .bind(status)
        .bind(deadline)
        .bind(seal_doc(&ctx.dek, "screening_hits", id, &data))
        .execute(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "INSERT INTO screening_hits (id, company_id, kind, contact_id, list_version, entry_id, status, deadline, data) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT (company_id, kind, contact_id) DO NOTHING",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(kind)
        .bind(contact)
        .bind(&list.version)
        .bind(entry_id)
        .bind(status)
        .bind(deadline)
        .bind(seal_doc(&ctx.dek, "screening_hits", id, &data))
        .execute(&mut *tx)
        .await?
    };
    if told && written.rows_affected() > 0 {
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

/// Whether money of this customer is on hold: a match nobody cleared, or a confirmed one.
pub async fn on_hold(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<bool> {
    // A list not screened against everybody yet: this customer now, the others by [`catch_up`].
    if pending(st, ctx).await? {
        let mut tx = ctx.begin(&st.db).await?;
        if let Some(list) = company_list(&mut tx, ctx).await? {
            screen_now(&mut tx, ctx, &list, "customer", customer).await?;
        }
        tx.commit().await?;
    }
    blocking(st, ctx, "customer", customer, false).await
}

/// [`on_hold`] as far as screened, for the invoice that names the hold: reading it writes nothing.
pub async fn known_hold(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<bool> {
    blocking(st, ctx, "customer", customer, false).await
}

/// `409 sanctions_hold` for a customer on hold. Every way to issue to a customer, to take its money or to send it money
/// asks this first; money that is there already is recorded without, and its invoice names the hold
/// (docs/COMPLIANCE.md "What a hold stops").
pub async fn hold_customer(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<()> {
    if on_hold(st, ctx, customer).await? {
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
    sqlx::query("INSERT INTO sanctions_lists (id, version, source, complete) VALUES ($1, $2, $3, true)")
        .bind(id)
        .bind(&version)
        .bind(if req.filename.to_ascii_lowercase().ends_with(".xlsx") { "xlsx" } else { "un" })
        .execute(&mut *tx)
        .await?;
    for e in &listed {
        sqlx::query(
            "INSERT INTO sanctions_entries (id, list_id, name, name_key, dob, kind, aliases, born) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(&e.name)
        .bind(&e.name_key)
        .bind(e.dob)
        .bind(&e.kind)
        .bind(sqlx::types::Json(&e.aliases))
        .bind(sqlx::types::Json(&e.born))
        .execute(&mut *tx)
        .await?;
    }
    // Every write of a contact holds the company row until it commits (`CompanyCtx::begin`): one that found no list to
    // screen with is waited for here, so that the screening below reads its contacts.
    sqlx::query("SELECT 1 FROM companies WHERE id = $1 FOR UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO screening_settings (company_id, enabled, list_version, list_id) VALUES ($1, true, $2, $3) \
         ON CONFLICT (company_id) DO UPDATE SET enabled = true, list_version = EXCLUDED.list_version, \
         list_id = EXCLUDED.list_id, screened = false, screened_to = NULL",
    )
    .bind(ctx.id)
    .bind(&version)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "screening.list_loaded", json!({ "version": version, "entries": listed.len() })).await;
    catch_up(&st, &ctx, Duration::from_secs(60)).await?;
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

/// Contacts matched at a time: how far a screening got is kept after each.
const BATCH: usize = 500;

/// Screens every customer and supplier against a list loaded since they were last all screened, one pass at a time, for
/// `time` at most. What is left, also of a screening that was interrupted, goes on from there at the next visit
/// (`registry::automate`); what a hold would stop meanwhile screens its own customer ([`on_hold`]).
pub async fn catch_up(st: &AppState, ctx: &CompanyCtx, time: Duration) -> AppResult<()> {
    if !pending(st, ctx).await? {
        return Ok(());
    }
    let until = Instant::now() + time;
    let passes = async {
        while pending(st, ctx).await? {
            let Some(list) = company_list(&mut *st.db.acquire().await?, ctx).await? else { break };
            // Another list loaded meanwhile: the pass stops, and starts again with that one.
            if !rescreen_company(st, ctx, Arc::new(list), until).await? {
                break;
            }
        }
        Ok::<_, AppError>(())
    };
    // Under way in another request: it also takes over a list loaded meanwhile.
    crate::with_lease(&st.db, &format!("screening:{}", ctx.id), passes).await?.unwrap_or(Ok(()))
}

/// One pass over all contacts, while `list` is still the company's; `false` when its time was up first. Names are matched
/// in memory, and only a contact whose hit changes is read again and written.
async fn rescreen_company(st: &AppState, ctx: &CompanyCtx, list: Arc<List>, until: Instant) -> AppResult<bool> {
    type Contact = (Uuid, &'static str, Vec<String>, Option<Date>);
    let from: Option<Uuid> =
        sqlx::query_scalar("SELECT screened_to FROM screening_settings WHERE company_id = $1 AND list_id = $2")
            .bind(ctx.id)
            .bind(list.id)
            .fetch_optional(&st.db)
            .await?
            .flatten();
    let own = |names: Vec<&str>| names.into_iter().map(str::to_string).collect::<Vec<_>>();
    let customers = crate::customers::load_all(&st.db, ctx).await?;
    let suppliers = crate::suppliers::load_all(st, ctx).await?;
    let mut contacts: Vec<Contact> =
        customers.iter().map(|c| (c.id, "customer", own(names(&c.data)), born(&c.data))).collect();
    contacts.extend(suppliers.iter().map(|p| (p.id, "supplier", vec![p.data.name.clone()], None)));
    // One saved since is screened by who saved it, wherever its id stands.
    contacts.retain(|c| from.is_none_or(|done| c.0 > done));
    contacts.sort_by_key(|c| c.0);
    let rows = sqlx::query(HIT).bind(ctx.id).fetch_all(&st.db).await?;
    let hits: Arc<HashMap<(Uuid, String), Hit>> =
        Arc::new(rows.iter().map(|r| ((r.get("contact_id"), r.get("kind")), Hit::read(ctx, r))).collect());
    let mut rest = contacts.into_iter().peekable();
    while rest.peek().is_some() {
        let batch: Vec<Contact> = rest.by_ref().take(BATCH).collect();
        let last = batch.last().map(|c| c.0);
        let (people, kept) = (list.clone(), hits.clone());
        let changed = tokio::task::spawn_blocking(move || {
            let hit = |c: &Contact| kept.get(&(c.0, c.1.to_string()));
            let same = |c: &Contact| matches!(judge(&people, &refs(&c.2), c.3, hit(c)), Verdict::Same);
            batch.iter().filter(|c| !same(c)).map(|c| (c.0, c.1)).collect::<Vec<_>>()
        })
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
        for (id, kind) in changed {
            let mut tx = ctx.begin(&st.db).await?;
            let current =
                sqlx::query("SELECT 1 FROM screening_settings WHERE company_id = $1 AND list_id = $2 FOR SHARE")
                    .bind(ctx.id)
                    .bind(list.id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if current.is_none() {
                return Ok(true);
            }
            screen_now(&mut tx, ctx, &list, kind, id).await?;
            tx.commit().await?;
        }
        let kept = sqlx::query("UPDATE screening_settings SET screened_to = $3 WHERE company_id = $1 AND list_id = $2")
            .bind(ctx.id)
            .bind(list.id)
            .bind(last)
            .execute(&st.db)
            .await?;
        if kept.rows_affected() == 0 {
            return Ok(true);
        }
        if rest.peek().is_some() && Instant::now() >= until {
            return Ok(false);
        }
    }
    sqlx::query(
        "UPDATE screening_settings SET screened = true, screened_to = NULL WHERE company_id = $1 AND list_id = $2",
    )
    .bind(ctx.id)
    .bind(list.id)
    .execute(&st.db)
    .await?;
    Ok(true)
}

/// The company's list: `loaded` is false when screening is on without its list (a company restored from a backup, which
/// holds the decisions but not the public list), so nobody new is screened until an admin loads it again. `complete` is
/// false for one loaded before every name and date of birth of an entry was read: it misses matches until loaded again.
#[allow(clippy::type_complexity)]
async fn state(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let row: Option<(bool, Option<String>, Option<Uuid>, Option<bool>, Option<time::OffsetDateTime>)> = sqlx::query_as(
        "SELECT s.enabled, s.list_version, l.id, l.complete, l.loaded_at FROM screening_settings s \
         LEFT JOIN sanctions_lists l ON l.id = s.list_id WHERE s.company_id = $1",
    )
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    let (enabled, version, id, complete, at) = row.unwrap_or_default();
    Ok(
        json!({ "enabled": enabled, "version": version, "loaded": id.is_some(), "complete": complete.unwrap_or_default(),
               "loaded_at": at.map(crate::rfc3339), "id": id }),
    )
}

async fn current(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(state(&st, &ctx).await?))
}

/// The bell asks owners and admins once (`key`) for a list that has to be loaded again.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Admin {
        return Ok(Vec::new());
    }
    let list = state(st, ctx).await?;
    if list["enabled"] == false || list["complete"] == true {
        return Ok(Vec::new());
    }
    Ok(vec![json!({
        "code": "sanctions_reload", "key": format!("sanctions_reload:{}", list["id"].as_str().unwrap_or_default()),
        "tone": "warn", "date": crate::invoices::today().to_string(),
        "href": format!("/c/{}/settings?tab=compliance", ctx.id),
    })])
}

async fn list_hits(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("{HIT} ORDER BY h.id"))).bind(ctx.id).fetch_all(&st.db).await?;
    // Who the hit is about, so the decision can be made: the company's own contact and the listed name.
    let customers: std::collections::HashMap<Uuid, String> =
        crate::customers::load_all(&st.db, &ctx).await?.into_iter().map(|c| (c.id, c.data.name)).collect();
    let suppliers: std::collections::HashMap<Uuid, String> =
        crate::suppliers::load_all(&st, &ctx).await?.into_iter().map(|p| (p.id, p.data.name)).collect();
    let mut out = Vec::new();
    for r in &rows {
        let hit = Hit::read(&ctx, r);
        let (kind, contact): (String, Uuid) = (r.get("kind"), r.get("contact_id"));
        let name = if kind == "supplier" { suppliers.get(&contact) } else { customers.get(&contact) };
        let (revision, data) = (hit.revision(), &hit.data);
        // Whom else it is not, as somebody decided: the name as on the list.
        let others = data.cleared.iter().filter(|c| Some(&c.listed) != hit.matched.as_ref());
        out.push(json!({
            "id": hit.id, "kind": kind, "contact_id": contact, "name": name, "revision": revision,
            "listed_name": r.get::<Option<String>, _>("name").or(data.listed.as_ref().map(|(n, _)| n.clone())),
            "listed_born": hit.matched.as_ref().and_then(|(_, days)| born_text(days.as_deref()?)),
            "alias": data.alias.as_ref().map(|(n, _)| n), "alias_low": data.alias.as_ref().is_some_and(|(_, low)| *low),
            "list_version": hit.version, "status": hit.status, "deadline": hit.deadline.map(|d| d.to_string()),
            "reason": data.reason,
            "cleared": others.map(|c| json!({ "listed_name": c.name, "reason": c.reason })).collect::<Vec<_>>(),
        }));
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DecisionIn {
    decision: String,
    reason: String,
    /// The hit's `revision` as the person saw it.
    revision: String,
}

async fn locked_hit(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Option<Hit>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{HIT} AND h.id = $2 FOR UPDATE OF h")))
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(tx)
        .await?;
    Ok(row.map(|r| Hit::read(ctx, &r)))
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
    if req.revision.is_empty() {
        return Err(AppError::field("revision", "required"));
    }
    let of: Option<(String, Uuid)> =
        sqlx::query_as("SELECT kind, contact_id FROM screening_hits WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    let (kind, contact) = of.ok_or_else(AppError::not_found)?;
    let mut tx = ctx.begin(&st.db).await?;
    // The contact first, then its hit, as saving the contact locks them.
    let now = contact_now(&mut tx, &ctx, &kind, contact).await?;
    let list = company_list(&mut tx, &ctx).await?;
    let mut hit = locked_hit(&mut tx, &ctx, id).await?;
    // A list loaded since that has not reached this contact yet does now: the match as it is on that one is decided.
    if let (Some(list), Some((names, dob)), Some(h)) = (&list, &now, &hit)
        && h.version != list.version
    {
        screen_against(&mut tx, &ctx, list, &kind, contact, &refs(names), *dob).await?;
        hit = locked_hit(&mut tx, &ctx, id).await?;
    }
    let Some(mut hit) = hit.filter(|h| h.revision() == req.revision) else {
        tx.commit().await?;
        return Err(AppError::conflict(
            "screening_changed",
            "The contact, the list or the decision changed meanwhile: look at the match again",
        ));
    };
    // Hits made before the names were kept: what they are now.
    if let (None, Some((names, dob))) = (&hit.data.name_key, &now) {
        (hit.data.name_key, hit.data.dob) = (Some(names_line(&refs(names))), dob.map(|d| d.to_string()));
    }
    hit.data.cleared.retain(|c| Some(&c.listed) != hit.matched.as_ref());
    hit.data.reason = Some(req.reason.trim().to_string());
    hit.status = req.decision.clone();
    let about = |p: &Listed| hit.matched.as_ref().is_some_and(|m| is(m, p));
    if let Some((list, at)) = list.as_ref().and_then(|l| Some((l, l.people.iter().position(about)?))) {
        (hit.version, hit.entry_id) = (list.version.clone(), Some(list.ids[at])); // decided while this one is in force
    }
    hit.data.cleared = hit.cleared();
    sqlx::query("UPDATE screening_hits SET status = $2, data = $3, list_version = $4, entry_id = $5 WHERE id = $1")
        .bind(id)
        .bind(&hit.status)
        .bind(seal_doc(&ctx.dek, "screening_hits", id, &hit.data))
        .bind(&hit.version)
        .bind(hit.entry_id)
        .execute(&mut *tx)
        .await?;
    // Somebody else listed whom the contact could be as well: the hold goes on about that one.
    if let (Some(list), Some((names, dob)), "false_positive") = (&list, &now, req.decision.as_str()) {
        screen_against(&mut tx, &ctx, list, &kind, contact, &refs(names), *dob).await?;
    }
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM screening_hits WHERE id = $1").bind(id).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "screening.decision", json!({ "hit_id": id, "decision": req.decision })).await;
    Ok(Json(json!({ "id": id, "status": status })))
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
        let born = v::parse_date("1980-01-15");
        let listed = Listed::new("Muhammad Al-X".into(), &[], born, days("1980-01-15").into_iter().collect(), "person");
        assert_eq!(name_key("Mohamed Al X"), name_key("Muhammad Al-X"));
        let dob = listed.dob;
        assert!(best_match(&["Mohamed Al X"], dob, std::slice::from_ref(&listed)).is_some());
        let other = Date::from_calendar_date(1981, time::Month::January, 15).unwrap();
        assert!(best_match(&["Mohamed Al X"], Some(other), &[listed]).is_none());
    }

    #[test]
    fn punctuation_is_not_part_of_a_name() {
        // As the list writes an alias of QDi.028, and as a customer is entered.
        assert_eq!(name_key("Mohammed, Shariff Omar"), name_key("Mohammed Shariff Omar"));
        let xml = "<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>SOMEBODY</FIRST_NAME><INDIVIDUAL_ALIAS><QUALITY>Good</QUALITY>\
            <ALIAS_NAME>Mohammed, Shariff Omar</ALIAS_NAME></INDIVIDUAL_ALIAS></INDIVIDUAL></CONSOLIDATED_LIST>";
        let list = parse_list(xml.as_bytes(), "un.xml");
        let score = best_match(&["Mohammed, Shariff Omar"], None, &list).map(|f| f.score);
        assert_eq!(score, Some(1.0));
        for (a, b) in [
            ("Gulf Trading L.L.C.", "Gulf Trading LLC"),
            ("ش.ذ.م.م الخليج", "الخليج شذمم"),
            ("J.Smith", "Smith, J"),
            ("Abd-al-Rahman/Saleh", "Abd al Rahman Saleh"),
            ("Nu\u{02bf}man", "Nu'man"),
        ] {
            assert_eq!(name_key(a), name_key(b), "{a}");
            assert_eq!(name_key(&name_key(a)), name_key(a), "{a}");
        }
        assert_ne!(name_key("A. Smith"), name_key("B. Smith"));
        // A decision kept when punctuation still counted covers the same contact.
        assert!(same_names("gulf l.l.c. trading\n", &["Gulf Trading L.L.C."], None, &list));
    }

    #[test]
    fn names_ruled_out_unread_could_not_match() {
        let names =
            ["muhammad omar shariff", "omar", "muhamad omar sharif", "abubakar ahmed", "ahmad bakr", "zorbak", "ab"];
        for a in names {
            let (letters, mut bag) = (a.chars().collect::<Vec<_>>(), [0u8; 64]);
            letters.iter().for_each(|c| bag[*c as usize % 64] += 1);
            for b in names {
                assert!(winkler(a, b) < MATCH || may_match(&letters, &bag, b), "{a} / {b}");
            }
        }
        let mut bag = [0u8; 64];
        "zorbak".chars().for_each(|c| bag[c as usize % 64] += 1);
        assert!(!may_match(&"zorbak".chars().collect::<Vec<_>>(), &bag, "muhammad omar"));
    }

    fn hit(list: &List, name: &str, status: &str, names: &[&str], cleared: Vec<Cleared>) -> Hit {
        let listed = Some((name.to_string(), None));
        Hit {
            id: Uuid::nil(),
            status: status.into(),
            version: list.version.clone(),
            entry_id: None,
            deadline: None,
            matched: Some((name_key(name), None)),
            data: HitData { listed, name_key: Some(names_line(names)), cleared, ..Default::default() },
        }
    }

    #[test]
    fn each_listed_person_a_contact_could_be_is_decided_apart() {
        // "Abubakar Ahmed" is a good alias of two people.
        let entry = |name: &str| Listed::new(name.into(), &[("Abubakar Ahmed", false)], None, Vec::new(), "person");
        let people = vec![entry("Khalfan Ghailani"), entry("Fuad Qalaf")];
        let mut list = List { id: Uuid::nil(), version: "v1".into(), ids: vec![Uuid::nil(); 2], people };
        let names = ["Abubakar Ahmed"];
        let now = |list: &List, names: &[&str], h: Option<&Hit>| match judge(list, names, None, h) {
            Verdict::Hit { found, status, .. } => format!("{status} {}", found.entry.name),
            Verdict::Same => "same".into(),
            Verdict::Gone => "gone".into(),
        };
        assert_eq!(now(&list, &names, None), "potential Khalfan Ghailani");
        // The first is cleared: the hold goes on about the second. Both cleared, nobody is left.
        let first = hit(&list, "Khalfan Ghailani", "false_positive", &names, Vec::new());
        assert_eq!(now(&list, &names, Some(&first)), "potential Fuad Qalaf");
        let both = hit(&list, "Fuad Qalaf", "false_positive", &names, first.cleared());
        assert_eq!(now(&list, &names, Some(&both)), "same");
        // Another name on the contact, or another version of the list, and each is looked at anew.
        assert_eq!(now(&list, &["Abubakar Ahmed", "New Name LLC"], Some(&both)), "potential Khalfan Ghailani");
        list.version = "v2".into();
        assert_eq!(now(&list, &names, Some(&both)), "potential Khalfan Ghailani");
        list.version = "v1".into();
        // A confirmed one stays about its person, and ends with that person's listing: the other is another question.
        let confirmed = hit(&list, "Fuad Qalaf", "confirmed", &names, Vec::new());
        assert_eq!(now(&list, &["Renamed"], Some(&confirmed)), "same");
        list.people.pop();
        assert_eq!(now(&list, &names, Some(&confirmed)), "potential Khalfan Ghailani");
        assert_eq!(now(&list, &["Renamed"], Some(&confirmed)), "gone");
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
    fn every_name_and_every_date_of_birth_of_an_entry_counts() {
        let xml = r#"<CONSOLIDATED_LIST><INDIVIDUAL><FIRST_NAME>JAMIL</FIRST_NAME><SECOND_NAME>MUKULU</SECOND_NAME>
            <NAME_ORIGINAL_SCRIPT>جميل موكولو</NAME_ORIGINAL_SCRIPT>
            <INDIVIDUAL_ALIAS><QUALITY>Good</QUALITY><ALIAS_NAME>Julius Elius Mashauri</ALIAS_NAME></INDIVIDUAL_ALIAS>
            <INDIVIDUAL_ALIAS><QUALITY>Low</QUALITY><ALIAS_NAME>Hassan Mutanda; Alirabaki Steven (Kyagulanyi Musisi)</ALIAS_NAME></INDIVIDUAL_ALIAS>
            <INDIVIDUAL_ALIAS><QUALITY/><ALIAS_NAME/></INDIVIDUAL_ALIAS>
            <INDIVIDUAL_DATE_OF_BIRTH><TYPE_OF_DATE>EXACT</TYPE_OF_DATE><DATE>1965-03-14</DATE></INDIVIDUAL_DATE_OF_BIRTH>
            <INDIVIDUAL_DATE_OF_BIRTH><TYPE_OF_DATE>EXACT</TYPE_OF_DATE><YEAR>1974</YEAR></INDIVIDUAL_DATE_OF_BIRTH>
            <INDIVIDUAL_DATE_OF_BIRTH><TYPE_OF_DATE>BETWEEN</TYPE_OF_DATE><FROM_YEAR>1977</FROM_YEAR><TO_YEAR>1979</TO_YEAR></INDIVIDUAL_DATE_OF_BIRTH>
            </INDIVIDUAL>
            <ENTITY><FIRST_NAME>FOREIGN TRADE BANK (FTB)</FIRST_NAME>
            <ENTITY_ALIAS><QUALITY>a.k.a.</QUALITY><ALIAS_NAME>Army of the Pure and Righteous</ALIAS_NAME></ENTITY_ALIAS></ENTITY>
            <INDIVIDUAL><FIRST_NAME>Omar Approximate</FIRST_NAME><INDIVIDUAL_DATE_OF_BIRTH><TYPE_OF_DATE>APPROXIMATELY</TYPE_OF_DATE><YEAR>1958</YEAR></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL>
            <INDIVIDUAL><FIRST_NAME>Saleh Described</FIRST_NAME><INDIVIDUAL_DATE_OF_BIRTH><TYPE_OF_DATE>EXACT</TYPE_OF_DATE><NOTE>Nov. 1973</NOTE></INDIVIDUAL_DATE_OF_BIRTH></INDIVIDUAL>
            </CONSOLIDATED_LIST>"#;
        let list = parse_list(xml.as_bytes(), "un.xml");
        assert_eq!(list.len(), 4);
        let hit = |names: &[&str], dob: Option<&str>| {
            best_match(names, dob.and_then(v::parse_date), &list)
                .map(|f| (f.entry.name.clone(), f.alias.map(|a| (a.name.clone(), a.low))))
        };
        let mukulu = |alias: Option<(&str, bool)>| Some(("JAMIL MUKULU".into(), alias.map(|(n, low)| (n.into(), low))));
        assert_eq!(hit(&["Jamil Mukulu"], None), mukulu(None));
        assert_eq!(hit(&["Julius Elius Mashauri"], None), mukulu(Some(("Julius Elius Mashauri", false))));
        assert_eq!(hit(&["جميل موكولو"], None), mukulu(Some(("جميل موكولو", false))));
        for low in ["Hassan Mutanda", "Alirabaki Steven", "Kyagulanyi Musisi"] {
            assert_eq!(hit(&[low], None), mukulu(Some((low, true))), "{low}");
        }
        for (dob, fits) in [
            ("1965-03-14", true),
            ("1965-03-15", false),
            ("1973-12-31", false),
            ("1974-01-01", true),
            ("1974-12-31", true),
            ("1975-01-01", false),
            ("1977-01-01", true),
            ("1979-12-31", true),
            ("1980-01-01", false),
        ] {
            assert_eq!(hit(&["Jamil Mukulu"], Some(dob)).is_some(), fits, "{dob}");
        }
        // An entity by its name without the abbreviation, by an alias, and behind another display name.
        for names in [&["Foreign Trade Bank"][..], &["Client 51", "Army of the Pure and Righteous"]] {
            assert_eq!(hit(names, None).map(|(n, _)| n).as_deref(), Some("FOREIGN TRADE BANK (FTB)"));
        }
        assert_eq!(hit(&["Client 51", "FTB"], None), None);
        // No bounds are listed for these two dates.
        assert!(hit(&["Omar Approximate"], Some("1960-05-01")).is_some());
        assert!(hit(&["Saleh Described"], Some("1973-11-20")).is_some());
    }

    #[test]
    fn a_decision_covers_the_names_it_was_made_about() {
        let list = [Listed::new("Al Barq Trading".into(), &[], None, Vec::new(), "entity")];
        let kept = names_line(&["Barq", "Al Barq Trading LLC", "البرق"]);
        assert!(same_names(&kept, &["BARQ", "Al-Barq Trading LLC", "البرق"], None, &list));
        for changed in [&["Barq", "Al Barq Trading LLC"][..], &["Barq", "Al Barq Trading LLC", "الرعد"], &["Barq"]]
        {
            assert!(!same_names(&kept, changed, None, &list), "{changed:?}");
        }
        // Kept when only the display name was screened: a legal name that matches nobody leaves it, a listed one does not.
        assert!(same_names("barq", &["Barq"], None, &list));
        assert!(same_names("barq", &["Barq", "Nobody Special LLC"], None, &list));
        assert!(!same_names("barq", &["Barq", "Al Barq Trading"], None, &list));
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
        let listed = Listed::new("آمنة".into(), &[], None, Vec::new(), "person");
        assert_eq!(best_match(&["امنه"], None, std::slice::from_ref(&listed)).map(|f| f.score), Some(1.0));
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
        // Excel leaves an empty cell out of the file: each one stands in the column its reference names.
        let gaps = br#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="inlineStr"><is><t>ref</t></is></c><c r="B1" t="inlineStr"><is><t>nationality</t></is></c><c r="C1" t="inlineStr"><is><t>name</t></is></c><c r="D1" t="inlineStr"><is><t>dob</t></is></c></row>
            <row r="2"><c r="A2"><v>1</v></c><c r="B2" t="inlineStr"><is><t>XX</t></is></c><c r="C2" t="inlineStr"><is><t>Zorbak Quillimane</t></is></c><c r="D2" t="inlineStr"><is><t>1970-03-01</t></is></c></row>
            <row r="3"><c r="A3"><v>2</v></c><c r="C3" t="inlineStr"><is><t>Hubertus Vandermolen</t></is></c><c r="D3" t="inlineStr"><is><t>1971-03-01</t></is></c></row>
            <row r="4"><c r="C4" t="inlineStr"><is><t>Ferdinand Oxenstierna</t></is></c></row>
        </sheetData></worksheet>"#;
        let got: Vec<(String, Option<String>)> = parse_list(&xlsx(&[("xl/worksheets/sheet1.xml", gaps)]), "x.xlsx")
            .into_iter()
            .map(|l| (l.name, l.dob.map(|d| d.to_string())))
            .collect();
        assert_eq!(
            got,
            [
                ("Zorbak Quillimane".to_string(), Some("1970-03-01".to_string())),
                ("Hubertus Vandermolen".to_string(), Some("1971-03-01".to_string())),
                ("Ferdinand Oxenstierna".to_string(), None),
            ]
        );
        // Text formatted in parts is one text, and the first sheet is the one the workbook puts first, not `sheet1.xml`.
        let one = |name: &str| {
            format!(
                "<worksheet><sheetData><row><c t=\"inlineStr\"><is><t>name</t></is></c></row><row><c t=\"inlineStr\"><is>{name}</is></c></row></sheetData></worksheet>"
            )
        };
        let (archive, today) =
            (one("<t>Archived Name</t>"), one("<r><t>Gulf </t></r><r><rPr><b/></rPr><t>Trading LLC</t></r>"));
        let book = r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Hidden" sheetId="3" state="hidden" r:id="rId3"/><sheet name="Current" sheetId="2" r:id="rId2"/><sheet name="Archive" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let kind = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
        let rels = format!(
            r#"<Relationships><Relationship Id="rId1" Type="{kind}" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{kind}" Target="/xl/worksheets/sheet2.xml"/><Relationship Id="rId3" Type="{kind}" Target="worksheets/sheet1.xml"/></Relationships>"#
        );
        let moved = xlsx(&[
            ("xl/workbook.xml", book.as_bytes()),
            ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
            ("xl/worksheets/sheet1.xml", archive.as_bytes()),
            ("xl/worksheets/sheet2.xml", today.as_bytes()),
        ]);
        let names: Vec<String> = parse_list(&moved, "list.xlsx").into_iter().map(|l| l.name).collect();
        assert_eq!(names, ["Gulf Trading LLC"]);
        assert_eq!((column("A1"), column("C3"), column("AA10"), column("7")), (Some(0), Some(2), Some(26), None));
        // Without a name column, or a sheet, it lists nobody; a part unpacking to more than 64 MB is refused.
        let unnamed =
            br#"<worksheet><sheetData><row><c t="inlineStr"><is><t>Person</t></is></c></row></sheetData></worksheet>"#;
        assert!(parse_list(&xlsx(&[("xl/worksheets/sheet1.xml", unnamed)]), "x.xlsx").is_empty());
        assert!(parse_list(&xlsx(&[("xl/sharedStrings.xml", shared)]), "x.xlsx").is_empty());
        let bomb = vec![b' '; (64 << 20) + 1];
        assert!(parse_xlsx(&xlsx(&[("xl/worksheets/sheet1.xml", &bomb)])).is_err());
    }
}
