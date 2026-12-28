//! Bank statement parsers: CSV (any common bank layout, with a column mapping), SWIFT MT940, ISO 20022
//! CAMT.053, OFX (1.x SGML and 2.x XML: bank and credit card statements) and QIF. Pure functions: text in,
//! signed lines out (incoming money positive; on a credit card a purchase is money out, a payment money in).
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::{Date, Month};

use crate::validate::latin_digits;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub date: Date,
    /// Signed, in the account currency: money in is positive.
    pub amount: Decimal,
    pub description: String,
    pub reference: Option<String>,
    pub counterparty: Option<String>,
    pub balance: Option<Decimal>,
    #[serde(skip)]
    pub(crate) fitid: Option<String>,
    /// An OFX correction: the id of the line it replaces, or (`true`) deletes.
    #[serde(skip)]
    pub(crate) corrects: Option<(String, bool)>,
    /// For an aggregate booking only, the text and reference previously used for duplicate
    /// detection. Re-imports must still recognise the original statement.
    #[serde(skip)]
    pub(crate) batch_identity: Option<(String, Option<String>)>,
}

/// Which CSV column holds what (0-based), and how dates and numbers are written.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CsvMapping {
    /// Row index of the column headers; rows above it are the bank's preamble.
    pub header_row: usize,
    pub date: Option<usize>,
    /// Joined with spaces (banks often split narrative and details).
    pub description: Vec<usize>,
    /// Signed amount; or use `debit` / `credit` columns.
    pub amount: Option<usize>,
    pub debit: Option<usize>,
    pub credit: Option<usize>,
    pub balance: Option<usize>,
    pub reference: Option<usize>,
    pub counterparty: Option<usize>,
    /// "auto", "dmy", "mdy" or "ymd".
    pub date_format: String,
    /// `1.234,56` instead of `1,234.56`.
    pub decimal_comma: bool,
}

#[derive(Serialize, Debug, Default)]
pub struct Parsed {
    pub format: &'static str,
    pub lines: Vec<Line>,
    /// (row or entry number, problem) for rows that could not be read.
    pub errors: Vec<(usize, String)>,
    /// CSV only: the detected or given mapping, the header cells and a few raw rows for the mapping UI.
    pub mapping: Option<CsvMapping>,
    pub headers: Vec<String>,
    pub sample: Vec<Vec<String>>,
    /// IBAN or account number stated in the file, when there is one.
    pub account: Option<String>,
    pub currency: Option<String>,
}

pub fn detect(text: &str) -> &'static str {
    let start = text.trim_start_matches('\u{feff}').trim_start();
    if text.contains("BkToCstmrStmt") {
        "camt053"
    } else if text.contains("<OFX>") || start.starts_with("OFXHEADER") {
        "ofx"
    } else if start.starts_with("!Type:") || start.starts_with("!Account") || start.starts_with("!Option") {
        "qif"
    } else if text.contains(":61:") && (text.contains(":20:") || text.contains(":60F:")) {
        "mt940"
    } else {
        "csv"
    }
}

/// A PDF, an Excel workbook, a picture or another file read as text: a statement has no NUL, those have one in their
/// first bytes (a PDF names itself).
fn binary(text: &str) -> bool {
    text.trim_start().starts_with("%PDF") || text.chars().take(1000).any(|c| c == '\0')
}

pub fn parse(text: &str, format: &str, mapping: Option<CsvMapping>) -> Result<Parsed, String> {
    let text = text.trim_start_matches('\u{feff}');
    if binary(text) {
        return Err("not_a_statement".into());
    }
    match format {
        "camt053" => camt053(text),
        "mt940" => mt940(text),
        "ofx" => ofx(text),
        "qif" => qif(text),
        _ => csv(text, mapping),
    }
}

/// `mixed_statement`, then what the file mixes: the accounts, or the currencies of one.
fn mixed(names: &[String]) -> String {
    format!("mixed_statement: {}", names.join(", "))
}

/// The one account a file is of (`None` when it names none). A file of several is refused with their names: its lines
/// would all be booked into one.
fn one_account(names: impl Iterator<Item = String>) -> Result<Option<String>, String> {
    let mut found: Vec<String> = Vec::new();
    for name in names.filter(|n| !n.is_empty()) {
        let name: String = name.chars().take(60).collect();
        if !found.iter().any(|f| f.to_lowercase() == name.to_lowercase()) {
            found.push(name);
        }
        if found.len() == 10 {
            break; // enough to tell which file it is
        }
    }
    if found.len() > 1 { Err(mixed(&found)) } else { Ok(found.pop()) }
}

// ---------------------------------------------------------------------------
// Numbers and dates
// ---------------------------------------------------------------------------

/// Beyond 10^13 (no real statement) an amount is unreadable, so running balances cannot overflow.
fn bounded(d: Decimal) -> Option<Decimal> {
    (d.abs() <= Decimal::from(10_000_000_000_000_i64)).then_some(d)
}

/// Digits as a plain decimal: at most one `point`, and `group` only between thousands (or as India groups them,
/// `1,00,000.00`). `None` when the notation is another one: a separator is never just dropped, or `15,00` is 1500.
fn plain(digits: &str, point: char, group: char) -> Option<String> {
    let (whole, part) = digits.split_once(point).map_or((digits, None), |(w, p)| (w, Some(p)));
    let groups: Vec<&str> = whole.split(group).collect();
    let last = groups.len() - 1;
    let grouped = groups.iter().enumerate().all(|(i, g)| match i {
        _ if last == 0 => true,
        0 => (1..=3).contains(&g.len()),
        i if i == last => g.len() == 3,
        _ => (2..=3).contains(&g.len()),
    });
    let whole = groups.concat();
    match part {
        _ if !grouped => None,
        Some(p) if p.contains([point, group]) => None,
        Some(p) => Some(format!("{whole}.{p}")),
        None => Some(whole),
    }
}

/// Whether amounts are written `1.234,56` (`true`) or `1,234.56` (`false`), when the cells prove it: some can only be
/// read one way, and none only the other way.
fn decimal_comma<'a>(cells: impl Iterator<Item = &'a str>) -> Option<bool> {
    let (mut comma, mut point) = (false, false);
    for raw in cells {
        let digits: String =
            latin_digits(raw).chars().filter(|c| c.is_ascii_digit() || matches!(c, '.' | ',')).collect();
        let (c, p) = (plain(&digits, ',', '.').is_some(), plain(&digits, '.', ',').is_some());
        comma |= c && !p;
        point |= p && !c;
    }
    (comma != point).then_some(comma)
}

/// Reads `1,234.56`, `-1,234.56`, `(1,234.56)`, `1234.56-`, `1,234.56 CR`/`DR`, `DR 1,234.56`, `AED 1,234.56`.
pub fn amount(raw: &str, decimal_comma: bool) -> Option<Decimal> {
    signed_amount(raw, decimal_comma, None)
}

/// Words and letters beside an amount for money out and money in: English, Arabic, German (Soll and Haben), French,
/// Spanish, Russian and Chinese statements.
const DEBIT_MARKS: [&str; 17] = [
    "DR",
    "DB",
    "D",
    "DEBIT",
    "S",
    "SOLL",
    "DÉBIT",
    "DEBE",
    "CARGO",
    "مدين",
    "عليه",
    "منه",
    "ДТ",
    "ДЕБЕТ",
    "借",
    "借方",
    "支出",
];
const CREDIT_MARKS: [&str; 16] = [
    "CR",
    "C",
    "CREDIT",
    "H",
    "HABEN",
    "CRÉDIT",
    "HABER",
    "ABONO",
    "دائن",
    "له",
    "КТ",
    "КРЕДИТ",
    "贷",
    "贷方",
    "貸",
    "收入",
];
/// How a currency is written beside an amount, besides its code or sign.
const CURRENCY_WORDS: [&str; 6] = ["DH", "DHS", "RS", "د.إ", "درهم", "دراهم"];

/// What a word beside an amount says: `Some(true)` money out, `Some(false)` money in, `None` a currency. Any other word
/// is an error: a direction the app does not know is never read as money in.
fn mark(word: &str) -> Result<Option<bool>, ()> {
    let word = word.trim_end_matches(['.', ':']);
    let currency_sign = |c: char| matches!(c, '$' | '£' | '¥' | '¢' | '﷼' | '\u{20a0}'..='\u{20cf}');
    let signed = word.contains(currency_sign);
    let word = word.replace(currency_sign, "");
    let is = |known: &[&str]| known.contains(&word.as_str());
    if signed && is(&["", "US", "A", "C", "S", "HK", "NZ"]) {
        Ok(None) // S$ is a currency, S alone a debit
    } else if is(&DEBIT_MARKS) {
        Ok(Some(true))
    } else if is(&CREDIT_MARKS) {
        Ok(Some(false))
    } else if crate::validate::is_currency(&word) || is(&CURRENCY_WORDS) {
        Ok(None)
    } else {
        Err(())
    }
}

/// A sign, the accounting marks before and after the number and a directional column are evidence of the same direction.
/// Compatible indicators reinforce one another. Contradictions and unknown marks require a human check.
fn signed_amount(raw: &str, decimal_comma: bool, debit: Option<bool>) -> Option<Decimal> {
    let s: String = latin_digits(raw)
        .chars()
        // The marks that order right-to-left text.
        .filter(|c| {
            !matches!(c, '\u{feff}' | '\u{61c}')
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .map(|c| match c {
            '−' | '﹣' | '－' | '–' => '-',
            '＋' => '+',
            '\'' | '’' | '＇' => ' ', // thousands, as a space does
            c if c.is_whitespace() => ' ',
            c => c,
        })
        .flat_map(char::to_uppercase)
        .collect();
    let s = s.trim_matches(['=', '"', ' ']); // a spreadsheet's `="1.00"`
    let (point, group) = if decimal_comma { (',', '.') } else { ('.', ',') };
    let (mut start, mut end) = (s.find(|c: char| c.is_ascii_digit())?, s.rfind(|c: char| c.is_ascii_digit())? + 1);
    if s[..start].ends_with([point, group]) {
        // The full stop of an abbreviation (`Dr.500.00`), or the number's own (`.50`).
        if !s[..start - 1].ends_with(char::is_alphabetic) {
            start -= 1;
        } else if !s[start..end].contains(point) {
            return None; // `Rs.500` is 500 or 0.500
        }
    }
    if s[end..].starts_with([point, group]) {
        end += 1;
    }
    let sign = |c: char| matches!(c, '-' | '+' | '(' | ')');
    let mut direction = debit;
    for word in s[..start].split(sign).chain(s[end..].split(sign)).flat_map(str::split_whitespace) {
        if let Some(d) = mark(word).ok()? {
            if direction.is_some_and(|known| known != d) {
                return None;
            }
            direction = Some(d);
        }
    }
    let signs = |part: &str| part.chars().filter(|c| sign(*c)).collect::<String>();
    let s = format!("{}{}{}", signs(&s[..start]), s[start..end].replace(' ', &group.to_string()), signs(&s[end..]));
    let (digits, sign) = if let Some(n) = s.strip_prefix('(').and_then(|n| n.strip_suffix(')')) {
        (n, Some(true))
    } else if let Some(n) = s.strip_prefix('-').or_else(|| s.strip_suffix('-')) {
        (n, Some(true))
    } else if let Some(n) = s.strip_prefix('+').or_else(|| s.strip_suffix('+')) {
        (n, Some(false))
    } else {
        (s.as_str(), None)
    };
    if !digits.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
        || sign.zip(direction).is_some_and(|(a, b)| a != b)
    {
        return None;
    }
    let d = bounded(plain(digits, point, group)?.parse().ok()?)?;
    Some(if sign.or(direction) == Some(true) { -d } else { d })
}

const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];

fn month_name(token: &str) -> Option<u8> {
    let t = token.to_ascii_uppercase();
    MONTHS.iter().position(|m| t.starts_with(m)).map(|i| i as u8 + 1)
}

fn ymd(y: i32, m: u8, d: u8) -> Option<Date> {
    let y = if y < 100 { 2000 + y } else { y };
    Date::from_calendar_date(y, Month::try_from(m).ok()?, d).ok()
}

/// Splits a date cell into its three parts, dropping a time of day.
fn date_parts(raw: &str) -> Option<Vec<String>> {
    let latin = latin_digits(raw);
    let s = latin.trim();
    let s = match s.split_once('T') {
        Some((day, time))
            if crate::validate::parse_date(day).is_some()
                && time.as_bytes().first().is_some_and(u8::is_ascii_digit) =>
        {
            day
        }
        _ => s, // OCT and OCTOBER are month names.
    };
    let parts: Vec<String> = s
        .split(['-', '/', '.', ' ', ','])
        .filter(|p| !p.is_empty())
        .take_while(|p| !p.contains(':'))
        .map(str::to_string)
        .collect();
    (parts.len() >= 3).then(|| parts[..3].to_vec())
}

/// `format`: "dmy", "mdy" or "ymd" for numeric dates; month names (`05-Dec-2026`) are always understood.
pub fn date(raw: &str, format: &str) -> Option<Date> {
    let p = date_parts(raw)?;
    let num = |s: &str| s.parse::<i32>().ok();
    if let Some(m) = month_name(&p[1]) {
        return ymd(num(&p[2])?, m, u8::try_from(num(&p[0])?).ok()?); // 05 Dec 2026
    }
    if let Some(m) = month_name(&p[0]) {
        return ymd(num(&p[2])?, m, u8::try_from(num(&p[1])?).ok()?); // Dec 05 2026
    }
    let (a, b, c) = (num(&p[0])?, num(&p[1])?, num(&p[2])?);
    let small = |x: i32| u8::try_from(x).ok();
    if p[0].len() == 4 || format == "ymd" {
        return ymd(a, small(b)?, small(c)?);
    }
    match format {
        "mdy" => ymd(c, small(a)?, small(b)?),
        _ => ymd(c, small(b)?, small(a)?),
    }
}

/// Day-first unless some date only makes sense month-first (UAE banks write day first).
fn guess_date_format<'a>(cells: impl Iterator<Item = &'a str>) -> &'static str {
    proven_date_format(cells).unwrap_or("dmy")
}

/// The order of the date parts, when some date can only be read that way: a real day, not a mistyped 31 February.
fn proven_date_format<'a>(cells: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    let mut first_big = false;
    let mut second_big = false;
    for raw in cells {
        let Some(p) = date_parts(raw) else { continue };
        if p[0].len() == 4 {
            if date(raw, "ymd").is_some() {
                return Some("ymd");
            }
            continue;
        }
        let big = |part: &str| part.parse::<u32>().is_ok_and(|v| v > 12);
        first_big |= big(&p[0]) && date(raw, "dmy").is_some();
        second_big |= big(&p[1]) && date(raw, "mdy").is_some();
    }
    (first_big != second_big).then_some(if second_big { "mdy" } else { "dmy" })
}

// ---------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------

/// RFC 4180 rows; the delimiter (comma, semicolon, tab or pipe) is the one most rows agree on.
pub fn rows(text: &str) -> Vec<Vec<String>> {
    let head: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).take(30).collect();
    // The delimiter whose per-row count is the same on the most rows (commas inside amounts vary).
    let delim = [',', ';', '\t', '|']
        .into_iter()
        .max_by_key(|d| {
            let mut freq: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
            for n in head.iter().map(|l| l.matches(*d).count()).filter(|c| *c > 0) {
                *freq.entry(n).or_default() += 1;
            }
            freq.into_iter().map(|(n, f)| (f, n)).max().unwrap_or((0, 0))
        })
        .unwrap_or(',');
    let mut out = Vec::new();
    let (mut row, mut cell, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == delim && !quoted => row.push(std::mem::take(&mut cell).trim().to_string()),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell).trim().to_string());
                if row.iter().any(|c| !c.is_empty()) {
                    out.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            c => cell.push(c),
        }
    }
    row.push(cell.trim().to_string());
    if row.iter().any(|c| !c.is_empty()) {
        out.push(row);
    }
    out
}

/// Whole-word match, so "cr" finds "Cr" but not "Description".
fn has(header: &str, words: &[&str]) -> bool {
    let words_in = header
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let h = format!(" {words_in} ");
    words.iter().any(|w| h.contains(&format!(" {w} ")))
}

fn cell(row: &[String], i: Option<usize>) -> Option<&str> {
    i.and_then(|i| row.get(i)).map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// Finds the header row and maps the columns by their names.
pub fn suggest_mapping(rows: &[Vec<String>]) -> Option<CsvMapping> {
    const DATE: &[&str] = &["transaction date", "posting date", "booking date", "txn date", "trans date", "date"];
    const DESC: &[&str] =
        &["description", "narrative", "narration", "details", "particulars", "remarks", "transaction details", "memo"];
    const AMOUNT: &[&str] = &["amount", "transaction amount"];
    const DEBIT: &[&str] = &["debit", "withdrawal", "paid out", "money out", "dr"];
    const CREDIT: &[&str] = &["credit", "deposit", "paid in", "money in", "cr"];
    const BALANCE: &[&str] = &["balance"];
    const REFERENCE: &[&str] = &["reference", "ref", "cheque", "chq", "transaction id"];
    const PARTY: &[&str] = &["beneficiary", "payee", "counterparty", "remitter", "name"];
    for (i, row) in rows.iter().enumerate().take(40) {
        let find = |words: &[&str], skip: &[Option<usize>]| {
            row.iter()
                .enumerate()
                .find_map(|(p, h)| (!skip.contains(&Some(p)) && !h.is_empty() && has(h, words)).then_some(p))
        };
        let date = row.iter().position(|h| has(h, DATE) && !has(h, &["value date"])).or_else(|| find(DATE, &[]));
        let Some(date) = date else { continue };
        let balance = find(BALANCE, &[Some(date)]);
        let debit = find(DEBIT, &[Some(date), balance]);
        let credit = find(CREDIT, &[Some(date), balance, debit]);
        // Even a single "Debit Amount" is directional. Never use it as an unsigned deposit.
        let amount = if debit.is_none() && credit.is_none() { find(AMOUNT, &[Some(date), balance]) } else { None };
        if amount.is_none() && debit.is_none() && credit.is_none() {
            continue;
        }
        let taken = [Some(date), amount, debit, credit, balance];
        let description: Vec<usize> =
            (0..row.len()).filter(|p| !taken.contains(&Some(*p)) && has(&row[*p], DESC)).collect();
        let reference = find(REFERENCE, &taken).filter(|p| !description.contains(p));
        let counterparty = find(PARTY, &taken).filter(|p| !description.contains(p) && Some(*p) != reference);
        return Some(CsvMapping {
            header_row: i,
            date: Some(date),
            description,
            amount,
            debit,
            credit,
            balance,
            reference,
            counterparty,
            date_format: "auto".into(),
            decimal_comma: false,
        });
    }
    None
}

/// What the file itself proves about its dates and numbers replaces the notation in `m`.
fn learn_notation(rows: &[Vec<String>], m: &mut CsvMapping) {
    let body = || rows.iter().skip(m.header_row.saturating_add(1));
    let format = proven_date_format(body().filter_map(|r| cell(r, m.date)));
    let columns = [m.amount, m.debit, m.credit, m.balance];
    let comma = decimal_comma(body().flat_map(|r| columns.into_iter().filter_map(move |c| cell(r, c))));
    if let Some(f) = format {
        m.date_format = f.into();
    }
    if let Some(c) = comma {
        m.decimal_comma = c;
    }
}

/// The mapping an account remembers from an earlier file, for this one: the columns, and the date order and decimal
/// sign only where this file does not prove its own.
pub fn remembered(text: &str, mut m: CsvMapping) -> CsvMapping {
    learn_notation(&rows(text.trim_start_matches('\u{feff}')), &mut m);
    m
}

/// Headers of a column naming the account a row belongs to, in a file of several.
const OWN_ACCOUNT: [&str; 7] =
    ["account", "account number", "account no", "own account", "my account", "رقم الحساب", "الحساب"];

fn csv(text: &str, mapping: Option<CsvMapping>) -> Result<Parsed, String> {
    let rows = rows(text);
    let mut out = Parsed { format: "csv", ..Default::default() };
    out.sample = rows.iter().take(12).cloned().collect();
    let detected = || {
        let mut m = suggest_mapping(&rows)?;
        learn_notation(&rows, &mut m);
        Some(m)
    };
    let Some(mut m) = mapping.or_else(detected) else {
        out.errors.push((0, "mapping_required".into()));
        return Ok(out);
    };
    out.headers = rows.get(m.header_row).cloned().unwrap_or_default();
    let mut columns = std::collections::HashSet::new();
    let unique = [m.date, m.amount, m.debit, m.credit, m.balance, m.reference, m.counterparty]
        .into_iter()
        .flatten()
        .chain(m.description.iter().copied())
        .all(|i| columns.insert(i));
    if !unique || m.date.is_none() || m.amount.is_some() == (m.debit.is_some() || m.credit.is_some()) {
        out.errors.push((0, "mapping_required".into()));
        return Ok(out);
    }
    let body = || rows.iter().enumerate().skip(m.header_row.saturating_add(1));
    let format = match m.date_format.as_str() {
        "dmy" => "dmy",
        "mdy" => "mdy",
        "ymd" => "ymd",
        _ => guess_date_format(body().filter_map(|(_, r)| cell(r, m.date))),
    };
    let mut kept: Vec<&[String]> = Vec::new();
    for (i, row) in body() {
        let Some(raw_date) = cell(row, m.date) else { continue }; // blank or footer rows
        let Some(d) = date(raw_date, format) else {
            out.errors.push((i, format!("date: {raw_date}")));
            continue;
        };
        let num = |col| cell(row, col).map(|s| amount(s, m.decimal_comma));
        let value = if m.amount.is_some() {
            num(m.amount).flatten()
        } else {
            let directional = |col, debit| {
                cell(row, col).map_or(Some(Decimal::ZERO), |s| signed_amount(s, m.decimal_comma, Some(debit)))
            };
            directional(m.debit, true).zip(directional(m.credit, false)).map(|(dr, cr)| dr + cr)
        };
        let Some(value) = value.filter(|v| !v.is_zero()) else {
            out.errors.push((i, "amount".into()));
            continue;
        };
        let description = m.description.iter().filter_map(|c| cell(row, Some(*c))).collect::<Vec<_>>().join(" ");
        kept.push(row);
        out.lines.push(Line {
            date: d,
            amount: value,
            description,
            reference: cell(row, m.reference).map(str::to_string),
            counterparty: cell(row, m.counterparty).map(str::to_string),
            balance: num(m.balance).flatten(),
            batch_identity: None,
            fitid: None,
            corrects: None,
        });
    }
    // Filled on every line imported: the file's own accounts, not those of the other parties (empty for a bank fee).
    let own = (0..out.headers.len()).filter(|i| !columns.contains(i)).find(|i| {
        let words = out.headers[*i].to_lowercase();
        let words: Vec<&str> = words.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        OWN_ACCOUNT.contains(&words.join(" ").as_str())
    });
    if let Some(own) = own {
        let accounts: Vec<String> = kept.iter().filter_map(|r| cell(r, Some(own))).map(str::to_string).collect();
        if accounts.len() == kept.len() {
            one_account(accounts.into_iter())?;
        }
    }
    m.date_format = format.into();
    out.mapping = Some(m);
    Ok(out)
}

// ---------------------------------------------------------------------------
// MT940
// ---------------------------------------------------------------------------

fn header(slot: &mut Option<String>, value: Option<String>) -> Result<(), String> {
    if let Some(value) = value {
        if let Some(other) = slot.as_ref().filter(|s| !s.eq_ignore_ascii_case(&value)) {
            return Err(mixed(&[other.clone(), value]));
        }
        *slot = Some(value);
    }
    Ok(())
}

fn mt940(text: &str) -> Result<Parsed, String> {
    let mut out = Parsed { format: "mt940", ..Default::default() };
    // Tag blocks: ":61:" starts a field, continuation lines belong to it until the next tag.
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let l = line.trim_end();
        let tag = l
            .strip_prefix(':')
            .and_then(|rest| rest.split_once(':'))
            .filter(|(t, _)| (2..=3).contains(&t.len()) && t.chars().all(|c| c.is_ascii_alphanumeric()));
        match tag {
            Some((t, v)) => fields.push((t.to_string(), v.to_string())),
            None if l == "-" || l.starts_with('{') || l.starts_with('}') => {}
            None => {
                if let Some(last) = fields.last_mut() {
                    last.1.push('\n');
                    last.1.push_str(l);
                }
            }
        }
    }
    out.account = one_account(fields.iter().filter(|(tag, _)| tag == "25").map(|(_, v)| v.trim().to_string()))?;
    let mut balance: Option<Decimal> = None;
    // Whether an `:86:` is about the last line read: not after a line that could not be read, nor after the closing
    // balance, where it is about the statement.
    let mut open = false;
    for (n, (tag, value)) in fields.iter().enumerate() {
        match tag.as_str() {
            "62F" | "62M" => {
                open = false;
                header(&mut out.currency, value.trim().get(7..10).map(str::to_string))?;
            }
            "60F" | "60M" => {
                // C/D mark, YYMMDD, currency, amount
                let v = value.trim();
                let sign = if v.starts_with('D') { -Decimal::ONE } else { Decimal::ONE };
                header(&mut out.currency, v.get(7..10).map(str::to_string))?;
                balance = v.get(10..).and_then(|a| amount(a, true)).map(|a| a * sign);
            }
            "61" => match mt940_line(value) {
                Some(mut l) => {
                    if let Some(b) = balance.as_mut() {
                        *b += l.amount;
                        l.balance = Some(*b);
                    }
                    out.lines.push(l);
                    open = true;
                }
                None => {
                    out.errors.push((n, format!(":61: {}", value.lines().next().unwrap_or(""))));
                    (open, balance) = (false, None); // its amount is not in the running balance either
                }
            },
            "86" => {
                // Each :86: goes in front of the line's description: past what an import keeps (1000 characters)
                // more only costs time, quadratic in a file of many :86: fields.
                if let Some(last) = out.lines.last_mut().filter(|l| open && l.description.len() < 4000) {
                    // Structured :86: uses ?NN subfield markers; keep the words.
                    let mut text = String::new();
                    let mut chars = value.chars().peekable();
                    while let Some(c) = chars.next() {
                        if c == '?' && chars.peek().is_some_and(char::is_ascii_digit) {
                            chars.next();
                            chars.next();
                            text.push(' ');
                        } else if c == '\n' {
                            text.push(' ');
                        } else {
                            text.push(c);
                        }
                    }
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    last.description =
                        if last.description.is_empty() { text } else { format!("{text} {}", last.description) };
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `:61:` = value date YYMMDD, [entry date MMDD], C/D/RC/RD, [funds code], amount, type, ref[//bank ref], details.
fn mt940_line(value: &str) -> Option<Line> {
    let mut lines = value.lines();
    let first = lines.next()?.trim();
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    let value_date =
        ymd(first.get(0..2)?.parse().ok()?, first.get(2..4)?.parse().ok()?, first.get(4..6)?.parse().ok()?)?;
    let mut rest = &first[6..];
    let mut date = value_date;
    if rest.get(..4).is_some_and(digits) {
        let (m, d): (u8, u8) = (rest[..2].parse().ok()?, rest[2..4].parse().ok()?);
        // The booking date may fall in the next or previous year around New Year.
        let year = value_date.year()
            + match (u8::from(value_date.month()), m) {
                (12, 1) => 1,
                (1, 12) => -1,
                _ => 0,
            };
        date = ymd(year, m, d)?;
        rest = &rest[4..];
    }
    let (credit, rest) = if let Some(r) = rest.strip_prefix("RC") {
        (false, r) // reversal of a credit takes money out
    } else if let Some(r) = rest.strip_prefix("RD") {
        (true, r)
    } else if let Some(r) = rest.strip_prefix('C') {
        (true, r)
    } else {
        (false, rest.strip_prefix('D')?)
    };
    let rest = if rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) { &rest[1..] } else { rest };
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ',')).unwrap_or(rest.len());
    let value = amount(&rest[..end], true)?;
    let rest = &rest[end..];
    let rest = rest.get(4..).unwrap_or(""); // transaction type, e.g. NTRF
    let (own, bank) = rest.split_once("//").unwrap_or((rest, ""));
    let reference = [own, bank]
        .into_iter()
        .map(str::trim)
        .find(|r| !r.is_empty() && !r.eq_ignore_ascii_case("NONREF"))
        .map(str::to_string);
    let details = lines.map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    Some(Line {
        date,
        amount: if credit { value } else { -value },
        description: details,
        reference,
        counterparty: None,
        balance: None,
        batch_identity: None,
        fitid: None,
        corrects: None,
    })
}

// ---------------------------------------------------------------------------
// CAMT.053
// ---------------------------------------------------------------------------

type Node<'a, 'i> = roxmltree::Node<'a, 'i>;

/// Descends by local element names (namespaces differ between CAMT versions).
fn path<'a, 'i>(n: Node<'a, 'i>, names: &[&str]) -> Option<Node<'a, 'i>> {
    names.iter().try_fold(n, |n, name| n.children().find(|c| c.tag_name().name() == *name))
}

fn text_at(n: Node<'_, '_>, names: &[&str]) -> Option<String> {
    path(n, names).and_then(|n| n.text()).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

fn remittance(tx: Node<'_, '_>) -> String {
    let notes = path(tx, &["RmtInf"])
        .into_iter()
        .flat_map(|r| r.children())
        .filter(|c| c.tag_name().name() == "Ustrd")
        .filter_map(|c| c.text())
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    [notes, text_at(tx, &["AddtlTxInf"]).unwrap_or_default()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn camt053(text: &str) -> Result<Parsed, String> {
    let doc = crate::validate::xml(text).map_err(|e| format!("XML: {e}"))?;
    let mut out = Parsed { format: "camt053", ..Default::default() };
    let statements: Vec<_> = doc.descendants().filter(|n| n.tag_name().name() == "Stmt").collect();
    let account = |stmt: &Node<'_, '_>| {
        let id = text_at(*stmt, &["Acct", "Id", "IBAN"]).or_else(|| text_at(*stmt, &["Acct", "Id", "Othr", "Id"]));
        id.as_deref().map(crate::validate::compact_upper)
    };
    // Every entry is booked into one destination account. A later statement must not
    // change the identity or denomination of earlier entries.
    out.account = one_account(statements.iter().filter_map(account))?;
    if statements.len() > 1 && statements.iter().any(|s| account(s).is_none()) {
        return Err(mixed(&out.account.into_iter().chain(["?".to_string()]).collect::<Vec<_>>()));
    }
    for stmt in statements {
        let currency = text_at(stmt, &["Acct", "Ccy"]);
        let amounts = stmt
            .children()
            .filter(|n| matches!(n.tag_name().name(), "Bal" | "Ntry"))
            .filter_map(|n| path(n, &["Amt"])?.attribute("Ccy"));
        for code in currency.as_deref().into_iter().chain(amounts) {
            header(&mut out.currency, Some(code.to_ascii_uppercase()))?;
        }
        let mut balance: Option<Decimal> = None;
        for bal in stmt.children().filter(|n| n.tag_name().name() == "Bal") {
            if text_at(bal, &["Tp", "CdOrPrtry", "Cd"]).as_deref() == Some("OPBD") {
                let sign =
                    if text_at(bal, &["CdtDbtInd"]).as_deref() == Some("DBIT") { -Decimal::ONE } else { Decimal::ONE };
                balance = text_at(bal, &["Amt"]).and_then(|a| a.parse().ok()).and_then(bounded).map(|a| a * sign);
            }
        }
        for (n, entry) in stmt.children().filter(|n| n.tag_name().name() == "Ntry").enumerate() {
            let value = text_at(entry, &["Amt"]).and_then(|a| a.parse().ok()).and_then(bounded);
            // The booking's own direction, reversals included (ISO 20022: a returned payment is CRDT with
            // `RvslInd`), unlike MT940's RC/RD above.
            let credit = text_at(entry, &["CdtDbtInd"]).as_deref() == Some("CRDT");
            let day = text_at(entry, &["BookgDt", "Dt"])
                .or_else(|| text_at(entry, &["BookgDt", "DtTm"]))
                .or_else(|| text_at(entry, &["ValDt", "Dt"]))
                .and_then(|d| date(&d, "ymd"));
            let (Some(value), Some(day)) = (value, day) else {
                out.errors.push((n + 1, "entry".into()));
                balance = None; // its amount is not in the running balance either
                continue;
            };
            let value = if credit { value } else { -value };
            let mut details = entry.children().filter(|n| n.tag_name().name() == "NtryDtls");
            let transactions: Vec<_> =
                details.clone().flat_map(|d| d.children()).filter(|n| n.tag_name().name() == "TxDtls").collect();
            let batch = transactions.len() > 1
                || details.any(|d| {
                    text_at(d, &["Btch", "NbOfTxs"]).and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n > 1)
                });
            let tx = transactions.first().copied();
            let party_role = if value > Decimal::ZERO { "Dbtr" } else { "Cdtr" };
            let counterparty = tx.filter(|_| !batch).and_then(|t| {
                text_at(t, &["RltdPties", party_role, "Nm"])
                    .or_else(|| text_at(t, &["RltdPties", party_role, "Pty", "Nm"]))
            });
            let note = text_at(entry, &["AddtlNtryInf"]).unwrap_or_default();
            let mut description = [tx.map(remittance).unwrap_or_default(), note.clone()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let entry_ref = text_at(entry, &["AcctSvcrRef"]).or_else(|| text_at(entry, &["NtryRef"]));
            let tx_ref = |t| text_at(t, &["Refs", "EndToEndId"]).filter(|r| r != "NOTPROVIDED");
            let mut reference = tx.and_then(tx_ref).or_else(|| entry_ref.clone());
            let batch_identity = if batch {
                // A batch is one statement movement. Allocation of its individual transactions
                // requires the member's confirmation, even when one reference matches exactly.
                let old = (description, reference);
                description = transactions
                    .into_iter()
                    .flat_map(|t| [tx_ref(t).unwrap_or_default(), remittance(t)])
                    .chain([note])
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                reference = entry_ref;
                Some(old)
            } else {
                None
            };
            if let Some(b) = balance.as_mut() {
                *b += value;
            }
            out.lines.push(Line {
                date: day,
                amount: value,
                description,
                reference,
                counterparty,
                balance,
                batch_identity,
                fitid: None,
                corrects: None,
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// OFX and QIF
// ---------------------------------------------------------------------------

/// The value of `<TAG>` in an OFX block: SGML (OFX 1.x, elements without closing tags) or XML (2.x).
fn ofx_field(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let rest = &block[block.find(&open)? + open.len()..];
    let raw = rest[..rest.find(['<', '\n', '\r']).unwrap_or(rest.len())].trim();
    let value = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    (!value.is_empty()).then_some(value)
}

fn ofx(text: &str) -> Result<Parsed, String> {
    let mut out = Parsed { format: "ofx", ..Default::default() };
    // Only the account in a statement header identifies its owner. Transfers may also name a destination.
    let heads = || {
        let blocks = text.split("<STMTRS>").flat_map(|s| s.split("<CCSTMTRS>"));
        blocks.map(|b| b.split("<STMTTRN>").next().unwrap_or_default())
    };
    out.account = one_account(heads().filter_map(|h| ofx_field(h, "ACCTID")))?;
    for head in heads() {
        header(&mut out.currency, ofx_field(head, "CURDEF"))?;
    }
    for (n, block) in text.split("<STMTTRN>").skip(1).enumerate() {
        let block = block.split("</STMTTRN>").next().unwrap_or(block);
        let value = ofx_field(block, "TRNAMT").and_then(|a| amount(&a, false));
        // YYYYMMDD, then an optional time and zone.
        let day = ofx_field(block, "DTPOSTED")
            .and_then(|d| ymd(d.get(..4)?.parse().ok()?, d.get(4..6)?.parse().ok()?, d.get(6..8)?.parse().ok()?));
        // The bank corrects a line it sent before (OFX "Correcting transactions").
        let corrects = match (ofx_field(block, "CORRECTFITID"), ofx_field(block, "CORRECTACTION").as_deref()) {
            (None, None) => Some(None),
            (Some(id), Some("REPLACE")) => Some(Some((id, false))),
            (Some(id), Some("DELETE")) => Some(Some((id, true))),
            _ => None,
        };
        let fitid = ofx_field(block, "FITID");
        let corrects = corrects.filter(|c| c.is_none() || fitid.is_some()); // known by its own id when repeated
        let (Some(value), Some(day), Some(corrects)) = (value, day, corrects) else {
            out.errors.push((n + 1, "transaction".into()));
            continue;
        };
        let (name, memo) = (ofx_field(block, "NAME"), ofx_field(block, "MEMO"));
        let description = [name.clone(), memo].into_iter().flatten().collect::<Vec<_>>().join(" ");
        let reference = ofx_field(block, "REFNUM").or_else(|| ofx_field(block, "CHECKNUM")).or_else(|| fitid.clone());
        out.lines.push(Line {
            date: day,
            amount: value,
            description,
            reference,
            counterparty: name,
            balance: None,
            batch_identity: None,
            fitid,
            corrects,
        });
    }
    Ok(out)
}

/// Quicken Interchange Format: records of `D` date, `T` amount, `P` payee, `M` memo, `N` number, ended by `^`.
/// Dates are numeric (`12/01/2026`, `12/1'26`): day first unless the file proves otherwise, as for CSV. An `!Account`
/// block names the account of the records after it (between `!Option:AutoSwitch` and the next `!Type`, a list of them).
fn qif(text: &str) -> Result<Parsed, String> {
    let mut out = Parsed { format: "qif", ..Default::default() };
    let mut records: Vec<Vec<(char, String)>> = Vec::new();
    let (mut current, mut skipping, mut listing) = (Vec::new(), false, false);
    // The accounts holding transactions: by name, else by their type.
    let (mut name, mut kind, mut accounts) = (None, String::new(), Vec::new());
    for raw in text.lines() {
        let line = raw.trim_end();
        if let Some(header) = line.strip_prefix('!') {
            skipping = header.starts_with("Account") || header.starts_with("Option"); // not transactions
            if header.starts_with("Option:AutoSwitch") || header.starts_with("Clear:AutoSwitch") {
                (listing, name) = (header.starts_with("Option"), None);
            }
            if let Some(t) = header.strip_prefix("Type:") {
                kind = t.trim().to_string();
            }
            continue;
        }
        let mut chars = line.chars();
        match chars.next() {
            Some('^') if skipping => skipping = listing,
            Some('^') => {
                if matches!(kind.as_str(), "" | "Bank" | "CCard" | "Cash" | "Oth A" | "Oth L" | "Invst") {
                    accounts.push(name.clone().unwrap_or_else(|| kind.clone()));
                }
                records.push(std::mem::take(&mut current));
            }
            Some('N') if skipping => name = Some(chars.as_str().trim().to_string()),
            Some(code) if !skipping => current.push((code, chars.as_str().trim().to_string())),
            _ => {}
        }
    }
    one_account(accounts.into_iter())?;
    let field = |r: &[(char, String)], c: char| {
        r.iter().find(|(k, _)| *k == c).map(|(_, v)| v.clone()).filter(|v| !v.is_empty())
    };
    let dates: Vec<String> =
        records.iter().filter_map(|r| field(r, 'D')).map(|d| d.replace('\'', "/").replace(' ', "")).collect();
    let format = guess_date_format(dates.iter().map(String::as_str));
    for (n, r) in records.iter().enumerate() {
        let day = field(r, 'D').and_then(|d| date(&d.replace('\'', "/").replace(' ', ""), format));
        let value = field(r, 'T').or_else(|| field(r, 'U')).and_then(|a| amount(&a, false));
        let (Some(day), Some(value)) = (day, value) else {
            out.errors.push((n + 1, "record".into()));
            continue;
        };
        let payee = field(r, 'P');
        let description = [payee.clone(), field(r, 'M')].into_iter().flatten().collect::<Vec<_>>().join(" ");
        out.lines.push(Line {
            date: day,
            amount: value,
            description,
            reference: field(r, 'N'),
            counterparty: payee,
            balance: None,
            batch_identity: None,
            fitid: None,
            corrects: None,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn ofx_card_and_bank_statements() {
        // OFX 1.x (SGML) credit card statement: purchases negative, the card payment positive.
        let sgml = "OFXHEADER:100\r\nDATA:OFXSGML\r\nVERSION:102\r\n\r\n<OFX><CREDITCARDMSGSRSV1><CCSTMTTRNRS><CCSTMTRS>\r\n\
            <CURDEF>AED<CCACCTFROM><ACCTID>4111XXXXXXXX1111</CCACCTFROM><BANKTRANLIST>\r\n\
            <STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20261203120000[+4:GST]<TRNAMT>-105.00<FITID>C1<NAME>ADNOC &amp; CO<MEMO>FUEL\r\n\
            </STMTTRN><STMTTRN><TRNTYPE>CREDIT<DTPOSTED>20261210<TRNAMT>2,500.00<FITID>C2<NAME>PAYMENT THANK YOU</STMTTRN>\r\n\
            <STMTTRN><TRNTYPE>DEBIT<DTPOSTED>bad<TRNAMT>-1</STMTTRN></BANKTRANLIST></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>";
        assert_eq!(detect(sgml), "ofx");
        let p = parse(sgml, "ofx", None).unwrap();
        assert_eq!((p.account.as_deref(), p.currency.as_deref()), (Some("4111XXXXXXXX1111"), Some("AED")));
        assert_eq!(p.lines.len(), 2);
        assert_eq!(p.errors, vec![(3, "transaction".to_string())]);
        let l = &p.lines[0];
        assert_eq!(
            (l.date, l.amount, l.description.as_str()),
            (ymd(2026, 12, 3).unwrap(), d("-105.00"), "ADNOC & CO FUEL")
        );
        assert_eq!((l.reference.as_deref(), l.counterparty.as_deref()), (Some("C1"), Some("ADNOC & CO")));
        assert_eq!(p.lines[1].amount, d("2500.00"));
        // OFX 2.x (XML) bank statement.
        let xml = "<?xml version=\"1.0\"?><?OFX OFXHEADER=\"200\" VERSION=\"220\"?><OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS>\
            <CURDEF>USD</CURDEF><BANKACCTFROM><ACCTID>AE070331234567890123456</ACCTID></BANKACCTFROM><BANKTRANLIST>\
            <STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20261205</DTPOSTED><TRNAMT>-40.5</TRNAMT><FITID>X9</FITID>\
            <CHECKNUM>1001</CHECKNUM><NAME>Gulf Paper</NAME></STMTTRN></BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";
        assert_eq!(detect(xml), "ofx");
        let p = parse(xml, "ofx", None).unwrap();
        assert_eq!(p.lines.len(), 1);
        assert_eq!((p.lines[0].amount, p.lines[0].reference.as_deref()), (d("-40.5"), Some("1001")));
    }

    #[test]
    fn qif_records() {
        let text = "!Account\nNVisa Business\nTCCard\n^\n!Type:CCard\nD03/12/2026\nT-1,050.00\nPDEWA\nMBill 99\nN77\n^\n\
            D25/12'26\nU2500\nPPayment\n^\nDnot a date\nT1\n^\n";
        assert_eq!(detect(text), "qif");
        let p = parse(text, "qif", None).unwrap();
        assert_eq!(p.lines.len(), 2, "the account block is not a transaction");
        assert_eq!(p.errors, vec![(3, "record".to_string())]);
        let l = &p.lines[0];
        assert_eq!(
            (l.date, l.amount, l.description.as_str()),
            (ymd(2026, 12, 3).unwrap(), d("-1050.00"), "DEWA Bill 99")
        );
        assert_eq!((l.reference.as_deref(), l.counterparty.as_deref()), (Some("77"), Some("DEWA")));
        assert_eq!(
            (p.lines[1].date, p.lines[1].amount),
            (ymd(2026, 12, 25).unwrap(), d("2500")),
            "day first, 2-digit year"
        );
        let us = "!Type:Bank\nD12/25/2026\nT-5\n^\nD01/02/2026\nT-6\n^\n";
        assert_eq!(
            parse(us, "qif", None).unwrap().lines[1].date,
            ymd(2026, 1, 2).unwrap(),
            "month first when a date proves it"
        );
    }

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn day(y: i32, m: u8, dd: u8) -> Date {
        ymd(y, m, dd).unwrap()
    }

    #[test]
    fn amounts_in_bank_notations() {
        assert_eq!(amount("1,234.56", false), Some(d("1234.56")));
        assert_eq!(amount("-1,234.56", false), Some(d("-1234.56")));
        assert_eq!(amount("(1,234.56)", false), Some(d("-1234.56")));
        assert_eq!(amount("1234.56-", false), Some(d("-1234.56")));
        assert_eq!(amount("1,234.56 DR", false), Some(d("-1234.56")));
        assert_eq!(amount("1,234.56 CR", false), Some(d("1234.56")));
        assert_eq!(amount("AED 1,050.00", false), Some(d("1050.00")));
        assert_eq!(amount("1.234,56", true), Some(d("1234.56")));
        for raw in [
            "١٬٢٣٤٫٥٦",
            "۱٬۲۳۴٫۵۶",
            "१,२३४.५६",
            "１,２３４.５６",
            "１，２３４．５６",
            "＋1 234.56",
            "1'234.56",
            "=\"1234.56\"",
        ] {
            assert_eq!(amount(raw, false), Some(d("1234.56")), "{raw}");
        }
        assert_eq!(amount("－１２３．４５", false), Some(d("-123.45")));
        assert_eq!(amount("１．２３４，５６", true), Some(d("1234.56")));
        // A mark between digits that is neither the decimal nor the thousands mark is never dropped.
        for raw in ["123·45", "١٢٣،٤٥", "123/45", "123\"45", "123=45", "123 45", "123'45", "１２３。４５"]
        {
            assert_eq!((amount(raw, false), amount(raw, true)), (None, None), "{raw}");
        }
        assert_eq!(date("٠٥/١٢/٢٠٢٦", "dmy"), date("05/12/2026", "dmy"));
        assert_eq!(amount("", false), None);
        assert_eq!(amount("1.2.3", false), None);
    }

    /// Full-width digits with their own marks: 123.45 out, 1,234.50 in; the row with an unknown mark is an error.
    #[test]
    fn a_full_width_statement_keeps_its_decimals() {
        let text = "Date,Description,Amount\n2026-11-02,Fee,－１２３．４５\n2026-11-03,Sale,１，２３４．５０\n2026-11-04,Fee,１２３。４５\n";
        let p = parse(text, "csv", None).unwrap();
        assert_eq!(p.lines.iter().map(|l| l.amount).collect::<Vec<_>>(), [d("-123.45"), d("1234.50")]);
        assert_eq!(p.errors.len(), 1);
    }

    /// A separator that cannot be a thousands separator is never dropped: `15,00` is 15 or unreadable, never 1500.
    #[test]
    fn a_decimal_comma_is_not_a_thousands_separator() {
        for raw in ["15,00", "1.234,50", "1234,5", "1234,567", "1,2345", ",500", "1.234.567,00"] {
            assert_eq!(amount(raw, false), None, "{raw}");
        }
        for raw in ["15.00", "1,234.50", "1234.5", "1,234,567", "1,00,000.00"] {
            assert_eq!(amount(raw, true), None, "{raw}");
        }
        assert_eq!(amount("-15,00", true), Some(d("-15")));
        assert_eq!(amount("1.234.567,8", true), Some(d("1234567.8")));
        assert_eq!(amount("1000,", true), Some(d("1000")), "MT940 writes a whole amount so");
        assert_eq!(amount("1,00,000.50", false), Some(d("100000.50")), "Indian grouping");
        assert_eq!(amount("1,234", false), Some(d("1234")));
        assert_eq!(amount("1,234", true), Some(d("1.234")));
    }

    #[test]
    fn the_decimal_sign_is_detected_from_the_file() {
        let read = |text: &str| {
            let p = parse(text, "csv", None).unwrap();
            let amounts: Vec<Decimal> = p.lines.iter().map(|l| l.amount).collect();
            (p.mapping.unwrap().decimal_comma, amounts, p.errors.len())
        };
        let comma =
            "Date;Description;Amount\n01/12/2026;Sale;1.234,50\n02/12/2026;Fee;-15,00\n03/12/2026;Rent;-2.000\n";
        assert_eq!(read(comma), (true, vec![d("1234.50"), d("-15"), d("-2000")], 0));
        let point =
            "Date;Description;Amount\n01/12/2026;Sale;1,234.50\n02/12/2026;Fee;-15.00\n03/12/2026;Rent;-2,000\n";
        assert_eq!(read(point), (false, vec![d("1234.50"), d("-15"), d("-2000")], 0));
        let mixed = "Date;Description;Amount\n01/12/2026;Sale;1.234,50\n02/12/2026;Fee;-15.00\n";
        assert_eq!(read(mixed), (false, vec![d("-15")], 1), "the contradicting row is an error, not a guess");
        // The balance proves it too.
        let balance = "Date;Description;Amount;Balance\n01/12/2026;Sale;1.234;1.234,00\n";
        assert_eq!(read(balance), (true, vec![d("1234")], 0));
    }

    /// A remembered mapping keeps the columns; the date order and the decimal sign follow the file that proves its own.
    #[test]
    fn a_remembered_notation_gives_way_to_the_file() {
        let first = parse("Date,Details,Amount\n02/12/2026,Fee,-25.00\n", "csv", None).unwrap();
        assert_eq!(first.lines[0].date, day(2026, 12, 2), "day first when nothing proves otherwise");
        let kept = first.mapping.unwrap();
        let next = "Date,Details,Amount\n12/02/2026,Fee,-25.00\n12/23/2026,Refund,10\n";
        let p = parse(next, "csv", Some(remembered(next, kept.clone()))).unwrap();
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.lines.iter().map(|l| l.date).collect::<Vec<_>>(), [day(2026, 12, 2), day(2026, 12, 23)]);
        // And stays month first for a later file that proves nothing.
        let quiet = "Date,Details,Amount\n12/05/2026,Fee,-1\n";
        let p = parse(quiet, "csv", Some(remembered(quiet, p.mapping.unwrap()))).unwrap();
        assert_eq!(p.lines[0].date, day(2026, 12, 5));
        let comma = "Date;Details;Amount\n02/12/2026;Fee;-25,00\n";
        assert!(remembered(comma, kept).decimal_comma);
    }

    #[test]
    fn files_that_are_no_statement_are_refused() {
        for (name, bytes) in [
            ("PDF", &b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj"[..]),
            ("Excel workbook", b"PK\x03\x04\x14\x00\x06\x00\x08\x00[Content_Types].xml"),
            ("old Excel workbook", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00\x00\x00\x00"),
            ("PNG", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"),
            ("JPEG", b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01"),
        ] {
            let text = String::from_utf8_lossy(bytes);
            assert_eq!(parse(&text, detect(&text), None).unwrap_err(), "not_a_statement", "{name}");
        }
    }

    #[test]
    fn statement_signs_are_consistent() {
        for raw in ["−100.00", "−100.00 DR", "-100.00 DR", "100.00- DR", "(100.00) DR", "AED −100.00", "－100.00"]
        {
            assert_eq!(amount(raw, false), Some(d("-100")), "{raw}");
        }
        for raw in ["-100.00 CR", "(100)CR", "+100 DR", "100- CR", "--100", "-100-", "(-100)"] {
            assert_eq!(amount(raw, false), None, "{raw}");
        }
        assert_eq!(amount("+100 CR", false), Some(d("100")));
        let p = parse(
            "Date,Description,Amount\n2026-12-01,Fee,−100.00\n2026-12-02,Dues,-100.00 DR\n2026-12-03,Check,-100 CR\n",
            "csv",
            None,
        )
        .unwrap();
        assert_eq!(p.lines.iter().map(|l| l.amount).collect::<Vec<_>>(), [d("-100"), d("-100")]);
        assert_eq!(p.errors.len(), 1);
    }

    #[test]
    fn directional_amount_columns_are_not_unsigned() {
        for (header, expected) in
            [("Debit Amount", "-500"), ("Debit", "-500"), ("Credit Amount", "500"), ("Credit", "500")]
        {
            let text = format!("Date,Description,{header}\n2026-12-01,Transfer,500.00\n");
            let p = parse(&text, "csv", None).unwrap();
            assert_eq!(p.lines.len(), 1, "{header}");
            assert_eq!(p.lines[0].amount, d(expected), "{header}");
            assert!(p.mapping.unwrap().amount.is_none());
        }
        let text = "Date,Description,Debit Amount\n2026-12-01,Transfer,500.00\n";
        let mapping = CsvMapping { date: Some(0), amount: Some(2), debit: Some(2), ..Default::default() };
        let p = parse(text, "csv", Some(mapping)).unwrap();
        assert!(p.lines.is_empty());
        assert_eq!(p.errors[0].1, "mapping_required");
    }

    #[test]
    fn october_is_not_a_timestamp_separator() {
        for raw in ["01-OCT-2026", "OCTOBER 01, 2026", "01 Oct 26", "2026-10-01T22:30:45+04:00"] {
            assert_eq!(date(raw, "dmy"), Some(day(2026, 10, 1)), "{raw}");
        }
        assert_eq!(date("2026-10-01TEXT", "dmy"), None);
        let csv = "Date,Description,Amount\n30-SEP-2026,Fee,-2.00\n01-OCT-2026,Transfer,50\n";
        let p = parse(csv, "csv", None).unwrap();
        assert!(p.errors.is_empty());
        assert_eq!(p.lines[1].date, day(2026, 10, 1));
    }

    #[test]
    fn dates_in_bank_notations() {
        assert_eq!(date("05/12/2026", "dmy"), Some(day(2026, 12, 5)));
        assert_eq!(date("12/05/2026", "mdy"), Some(day(2026, 12, 5)));
        assert_eq!(date("2026-12-05", "dmy"), Some(day(2026, 12, 5)), "ISO wins over the format");
        assert_eq!(date("05-Dec-2026", "mdy"), Some(day(2026, 12, 5)));
        assert_eq!(date("Dec 05, 2026", "dmy"), Some(day(2026, 12, 5)));
        assert_eq!(date("05.12.26 14:30", "dmy"), Some(day(2026, 12, 5)));
        assert_eq!(date("31/02/2026", "dmy"), None);
        assert_eq!(guess_date_format(["01/02/2026", "13/02/2026"].into_iter()), "dmy");
        assert_eq!(guess_date_format(["02/13/2026"].into_iter()), "mdy");
        // 31 February is no day, read either way: it proves nothing.
        assert_eq!(proven_date_format(["04/03/2026", "02/31/2026", "31/02/2026", "2026-02-31"].into_iter()), None);
        assert_eq!(proven_date_format(["04/03/2026", "02/31/2026", "28/02/2026"].into_iter()), Some("dmy"));
    }

    #[test]
    fn csv_with_preamble_quotes_and_debit_credit_columns() {
        let text = "Gulf Trust Bank Account Statement\nAccount;AE070331234567890123456\n\n\
                    Transaction Date;Description;Ref No.;Debit;Credit;Running Balance\n\
                    01/12/2026;\"Salary; December\";R1;;10,000.00;10,000.00\n\
                    02/12/2026;\"DEWA \"\"Bill\"\"\";R2;1,050.00;;8,950.00\n\
                    ;Closing balance;;;;8,950.00\n";
        let p = parse(text, detect(text), None).unwrap();
        let m = p.mapping.unwrap();
        assert_eq!(
            (m.header_row, m.date, m.debit, m.credit, m.balance, m.reference),
            (2, Some(0), Some(3), Some(4), Some(5), Some(2))
        );
        assert_eq!(p.lines.len(), 2, "{:?}", p.errors);
        assert_eq!(p.lines[0].amount, d("10000.00"));
        assert_eq!(p.lines[0].description, "Salary; December");
        assert_eq!(p.lines[1].amount, d("-1050.00"));
        assert_eq!(p.lines[1].description, "DEWA \"Bill\"");
        assert_eq!(p.lines[1].balance, Some(d("8950.00")));
        assert_eq!(p.lines[1].reference.as_deref(), Some("R2"));
    }

    #[test]
    fn csv_signed_amount_and_explicit_mapping() {
        let text = "Date,Details,Amount\n12/31/2026,Card fee,-25.00\n12/30/2026,Refund,10\n";
        let p = parse(text, "csv", None).unwrap();
        assert_eq!(p.mapping.as_ref().unwrap().date_format, "mdy");
        assert_eq!(p.lines.iter().map(|l| l.amount).collect::<Vec<_>>(), [d("-25.00"), d("10")]);
        let mapping = CsvMapping {
            header_row: 0,
            date: Some(0),
            description: vec![1],
            amount: Some(2),
            date_format: "dmy".into(),
            ..Default::default()
        };
        let p = parse(text, "csv", Some(mapping)).unwrap();
        assert_eq!(p.lines.len(), 0, "31st month does not exist");
        assert_eq!(p.errors.len(), 2);
    }

    #[test]
    fn mt940_lines_balances_and_details() {
        let text = ":20:STARTUMSE\n:25:AE070331234567890123456\n:28C:00001/001\n:60F:C261130AED1000,00\n\
                    :61:2612011201C1050,00NTRFINV-00001//BANKREF1\n:86:PAYMENT FROM OASIS RETAIL\nINV-00001\n\
                    :61:261202D25,50NMSCNONREF\n:86:?20MONTHLY FEE?21ACCOUNT\n:62F:C261202AED2024,50\n-";
        let p = parse(text, detect(text), None).unwrap();
        assert_eq!(p.format, "mt940");
        assert_eq!(p.account.as_deref(), Some("AE070331234567890123456"));
        assert_eq!(p.currency.as_deref(), Some("AED"));
        assert_eq!(p.lines.len(), 2, "{:?}", p.errors);
        assert_eq!((p.lines[0].date, p.lines[0].amount), (day(2026, 12, 1), d("1050.00")));
        assert_eq!(p.lines[0].reference.as_deref(), Some("INV-00001"));
        assert_eq!(p.lines[0].description, "PAYMENT FROM OASIS RETAIL INV-00001");
        assert_eq!(p.lines[0].balance, Some(d("2050.00")));
        assert_eq!((p.lines[1].amount, p.lines[1].reference.as_deref()), (d("-25.50"), None));
        assert_eq!(p.lines[1].description, "MONTHLY FEE ACCOUNT");
        assert_eq!(p.lines[1].balance, Some(d("2024.50")));
        assert!(mt940_line("261201123éC10,00NTRF").is_none(), "a multi-byte character is no entry date (no panic)");
    }

    #[test]
    fn camt053_entries() {
        let text = r#"<?xml version="1.0"?><Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt><Stmt>
            <Acct><Id><IBAN>AE070331234567890123456</IBAN></Id><Ccy>AED</Ccy></Acct>
            <Bal><Tp><CdOrPrtry><Cd>OPBD</Cd></CdOrPrtry></Tp><Amt Ccy="AED">100.00</Amt><CdtDbtInd>CRDT</CdtDbtInd></Bal>
            <Ntry><Amt Ccy="AED">1050.00</Amt><CdtDbtInd>CRDT</CdtDbtInd><BookgDt><Dt>2026-12-01</Dt></BookgDt><AcctSvcrRef>B1</AcctSvcrRef>
              <NtryDtls><TxDtls><Refs><EndToEndId>E2E-1</EndToEndId></Refs><RltdPties><Dbtr><Nm>Oasis Retail LLC</Nm></Dbtr></RltdPties>
              <RmtInf><Ustrd>INV-00001</Ustrd></RmtInf></TxDtls></NtryDtls></Ntry>
            <Ntry><Amt Ccy="AED">20.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><BookgDt><DtTm>2026-12-02T10:00:00</DtTm></BookgDt>
              <NtryDtls><TxDtls><Refs><EndToEndId>NOTPROVIDED</EndToEndId></Refs><RltdPties><Cdtr><Nm>Bank</Nm></Cdtr></RltdPties></TxDtls></NtryDtls>
              <AddtlNtryInf>Service charge</AddtlNtryInf><AcctSvcrRef>B2</AcctSvcrRef></Ntry>
        </Stmt></BkToCstmrStmt></Document>"#;
        let p = parse(text, detect(text), None).unwrap();
        assert_eq!(p.format, "camt053");
        assert_eq!(p.account.as_deref(), Some("AE070331234567890123456"));
        assert_eq!(p.lines.len(), 2);
        let (a, b) = (&p.lines[0], &p.lines[1]);
        assert_eq!(
            (a.date, a.amount, a.counterparty.as_deref(), a.reference.as_deref()),
            (day(2026, 12, 1), d("1050.00"), Some("Oasis Retail LLC"), Some("E2E-1"))
        );
        assert_eq!(a.description, "INV-00001");
        assert_eq!(a.balance, Some(d("1150.00")));
        assert_eq!(
            (b.date, b.amount, b.counterparty.as_deref(), b.reference.as_deref()),
            (day(2026, 12, 2), d("-20.00"), Some("Bank"), Some("B2"))
        );
        assert_eq!(b.description, "Service charge");
        assert!(parse("<Document><BkToCstmrStmt>", "camt053", None).is_err());
    }

    #[test]
    fn camt053_reversal_keeps_its_booking_direction() {
        let text = r#"<?xml version="1.0"?><Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.053.001.02"><BkToCstmrStmt><Stmt>
            <Acct><Id><IBAN>AE070331234567890123456</IBAN></Id><Ccy>AED</Ccy></Acct>
            <Ntry><Amt Ccy="AED">5000.00</Amt><CdtDbtInd>CRDT</CdtDbtInd><RvslInd>true</RvslInd><BookgDt><Dt>2026-12-03</Dt></BookgDt>
              <AddtlNtryInf>Returned payment</AddtlNtryInf></Ntry>
            <Ntry><Amt Ccy="AED">70.00</Amt><CdtDbtInd>DBIT</CdtDbtInd><RvslInd>true</RvslInd><BookgDt><Dt>2026-12-04</Dt></BookgDt>
              <AddtlNtryInf>Reversed refund</AddtlNtryInf></Ntry>
        </Stmt></BkToCstmrStmt></Document>"#;
        let p = parse(text, detect(text), None).unwrap();
        let amounts: Vec<Decimal> = p.lines.iter().map(|l| l.amount).collect();
        assert_eq!(amounts, vec![d("5000.00"), d("-70.00")], "a returned payment comes back in");
    }
    /// Letters that say debit or credit count before the number as after it, in the languages of the banks' files; one
    /// nobody knows is no amount.
    #[test]
    fn direction_marks_stand_on_either_side() {
        for raw in [
            "DR 500.00",
            "Dr. 500.00",
            "Dr.500.00",
            "500.00 Dr.",
            "D 500.00",
            "DEBIT 500.00",
            "AED DR 500.00",
            "DR AED 500.00",
            "DR -500.00",
            "(500.00) DR",
            "مدين 500.00",
            "٥٠٠٫٠٠ مدين",
            "500.00 S",
            "Soll 500.00",
            "débit 500.00",
            "借 500.00",
        ] {
            assert_eq!(amount(raw, false), Some(d("-500")), "{raw}");
        }
        for raw in [
            "CR 500.00",
            "500.00 CR",
            "500.00 H",
            "دائن 500.00",
            "500.00 د.إ",
            "$500.00",
            "S$500.00",
            "Dhs. 500.00",
            "500.00",
        ] {
            assert_eq!(amount(raw, false), Some(d("500")), "{raw}");
        }
        for raw in [
            "CR -500.00",
            "DR 500.00 CR",
            "+500 DR",
            "XX 500.00",
            "500.00 XX",
            "500/-",
            "12AB34",
            "Rs.500",
            "REV 500.00",
        ] {
            assert_eq!(amount(raw, false), None, "{raw}");
        }
        assert_eq!((amount("AED .50", false), amount("1 234,50 DR", true)), (Some(d("0.50")), Some(d("-1234.50"))));
        let p =
            parse("Date,Description,Amount\n2026-12-01,Rent,DR 500.00\n2026-12-02,Sale,?? 10\n", "csv", None).unwrap();
        assert_eq!((p.lines[0].amount, p.lines.len(), p.errors.len()), (d("-500"), 1, 1));
    }

    #[test]
    fn a_file_of_several_accounts_is_refused_with_their_names() {
        let qif = "!Account\nNMain\nTBank\n^\n!Type:Bank\nD20/12/2026\nT100\n^\n\
                   !Account\nNReserve\nTBank\n^\n!Type:Bank\nD20/12/2026\nT-40\n^\n";
        assert_eq!(parse(qif, "qif", None).unwrap_err(), "mixed_statement: Main, Reserve");
        // A list of the accounts of the program, and the transactions of one of them.
        let listed = "!Option:AutoSwitch\n!Account\nNMain\nTBank\n^\nNReserve\nTBank\n^\n!Clear:AutoSwitch\n\
                      !Account\nNMain\nTBank\n^\n!Type:Bank\nD20/12/2026\nT100\n^\n";
        let p = parse(listed, "qif", None).unwrap();
        assert_eq!((p.lines.len(), p.lines[0].amount, p.errors.len()), (1, d("100"), 0));
        let csv = |second: &str| {
            format!("Account Number,Date,Description,Amount\n1001,20/12/2026,Sale,100\n{second},20/12/2026,Fee,-40\n")
        };
        assert_eq!(parse(&csv("1002"), "csv", None).unwrap_err(), "mixed_statement: 1001, 1002");
        assert_eq!(parse(&csv("1001"), "csv", None).unwrap().lines.len(), 2);
        assert_eq!(parse(&csv(""), "csv", None).unwrap().lines.len(), 2, "the other parties' accounts, a fee has none");
        let ofx = "<OFX><STMTRS><ACCTID>A1<STMTRS><ACCTID>B2<CCSTMTRS><ACCTID>C3";
        assert_eq!(parse(ofx, "ofx", None).unwrap_err(), "mixed_statement: A1, B2, C3");
    }

    #[test]
    fn a_failed_mt940_line_takes_its_details_with_it() {
        let text = ":20:X\n:60F:C261219AED0,\n:61:261220C500,00NTRFNONREF\n:61:261332C700,00NTRFNONREF\n:86:INV-204\n\
                    :61:261221C10,00NTRFNONREF\n:86:INV-9\n:62F:C261221AED1210,00\n:86:INV-7\n";
        let p = parse(text, "mt940", None).unwrap();
        let lines: Vec<(&str, Option<Decimal>)> = p.lines.iter().map(|l| (l.description.as_str(), l.balance)).collect();
        assert_eq!(lines, [("", Some(d("500"))), ("INV-9", None)], "no balance is known past the line left out");
        assert_eq!(p.errors.len(), 1);
    }

    #[test]
    fn ofx_corrections_name_their_line() {
        let line =
            |tags: &str| format!("<OFX><STMTRS><STMTTRN><DTPOSTED>20261205<TRNAMT>-90{tags}<NAME>Shop</STMTTRN>");
        let read = |tags: &str| parse(&line(tags), "ofx", None).unwrap();
        let p = read("<FITID>B<CORRECTFITID>A<CORRECTACTION>REPLACE");
        assert_eq!(p.lines[0].corrects, Some(("A".to_string(), false)));
        assert_eq!(
            read("<FITID>B<CORRECTFITID>A<CORRECTACTION>DELETE").lines[0].corrects,
            Some(("A".to_string(), true))
        );
        assert_eq!(read("<FITID>B").lines[0].corrects, None);
        for tags in
            ["<FITID>B<CORRECTFITID>A", "<CORRECTFITID>A<CORRECTACTION>REPLACE", "<FITID>B<CORRECTACTION>DELETE"]
        {
            assert_eq!((read(tags).lines.len(), read(tags).errors.len()), (0, 1), "{tags}");
        }
    }
}
