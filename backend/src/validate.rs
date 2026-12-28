//! Input validation: identifier checks (TRN, TIN, LEI, DUNS, IBAN …), a field-error collector,
//! and a JSON extractor that normalises input before deserialising it.

use axum::extract::{FromRequest, Request};
use rust_decimal::Decimal;
use serde::de::DeserializeOwned;
use serde_json::Value;
use time::Date;
use time::macros::format_description;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const EMIRATES: [&str; 7] = ["AUH", "DXB", "SHJ", "AJM", "UAQ", "RAK", "FUJ"];
pub const LEGAL_ID_TYPES: [&str; 4] = ["TL", "EID", "PAS", "CD"];

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// UAE VAT TRN as enforced by PINT AE rule ibr-132-ae: 15 digits, starts with 1, ends with 03.
pub fn is_trn(s: &str) -> bool {
    s.len() == 15 && digits(s) && s.starts_with('1') && s.ends_with("03")
}

/// UAE TIN (Peppol endpoint scheme 0235): 10 digits starting with 1 (first 10 digits of the TRN).
pub fn is_tin(s: &str) -> bool {
    s.len() == 10 && digits(s) && s.starts_with('1')
}

/// ISO 7064 MOD 97-10 over an alphanumeric string (letters A–Z count as 10–35).
fn mod97(s: &str) -> Option<u32> {
    let mut rem: u32 = 0;
    for c in s.chars() {
        let v = c.to_digit(36)?;
        rem = if v < 10 { (rem * 10 + v) % 97 } else { (rem * 100 + v) % 97 };
    }
    Some(rem)
}

/// Legal Entity Identifier (ISO 17442): 20 uppercase alphanumerics with MOD 97-10 check digits.
pub fn is_lei(s: &str) -> bool {
    s.len() == 20
        && s.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && s[18..].bytes().all(|b| b.is_ascii_digit())
        && mod97(s) == Some(1)
}

/// D-U-N-S number: 9 digits. D&B dropped the check digit in 2006, so only the format is checked.
pub fn is_duns(s: &str) -> bool {
    s.len() == 9 && digits(s)
}

/// IBAN (ISO 13616) with MOD 97 check; UAE IBANs are exactly 23 characters.
pub fn is_iban(s: &str) -> bool {
    let len_ok = (15..=34).contains(&s.len()) && (!s.starts_with("AE") || s.len() == 23);
    len_ok
        && s.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && s.as_bytes()[..2].iter().all(u8::is_ascii_uppercase)
        && s.as_bytes()[2..4].iter().all(u8::is_ascii_digit)
        && mod97(&format!("{}{}", &s[4..], &s[..4])) == Some(1)
}

pub fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else { return false };
    s.len() <= 254
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !s.chars().any(|c| c.is_whitespace() || c == '<' || c == '>' || c == '"')
        && !domain.contains('@')
}

/// E.164: "+" followed by 7–15 digits, no leading zero.
pub fn is_phone(s: &str) -> bool {
    s.len() >= 8 && s.len() <= 16 && s.starts_with('+') && digits(&s[1..]) && !s[1..].starts_with('0')
}

pub fn is_https_url(s: &str) -> bool {
    s.len() <= 200 && s.starts_with("https://") && s.len() > 8 && !s.chars().any(char::is_whitespace)
}

/// A `YYYY-MM-DD` date in 1900–2199: anything wider has no business meaning here, and month-by-month
/// schedules (`ledger::spread`, depreciation, budgets) step past the last representable date (9999-12-31).
pub fn parse_date(s: &str) -> Option<Date> {
    Date::parse(s, format_description!("[year]-[month]-[day]")).ok().filter(|d| (1900..2200).contains(&d.year()))
}

/// The references in `now` that the stored record (`old`) does not hold yet: only these are checked. One it held already
/// stays through its other changes, also once the member has left or the record it names is in the trash.
pub fn new_refs(now: impl IntoIterator<Item = Uuid>, old: impl IntoIterator<Item = Uuid>) -> Vec<Uuid> {
    let held: Vec<Uuid> = old.into_iter().collect();
    now.into_iter().filter(|id| !held.contains(id)).collect()
}

/// The `updated_at` (as the API returned it) of the version an edit started from: the write succeeds only
/// if the record still has it, so a change made meanwhile is never overwritten (`409 …_changed`).
pub fn version(s: &Option<String>) -> AppResult<Option<time::OffsetDateTime>> {
    s.as_deref()
        .map(|t| {
            time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
                .map_err(|_| AppError::field("updated_at", "invalid"))
        })
        .transpose()
}

/// A whole record as an edit form saves it ([`Input`]), with the version the form read ([`version`] of the body's
/// `updated_at`): the save asks [`check_seen`] or [`hold_seen`]. Left out: the last write wins.
pub struct Edit<T>(pub T, pub Option<time::OffsetDateTime>);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Edit<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let value = json_body(req, state).await?;
        let shown: Shown = typed(serde_json::json!({ "updated_at": value.get("updated_at") }))?;
        Ok(Edit(typed(value)?, version(&shown.updated_at)?))
    }
}

/// Someone else saved the record a form is open on.
pub fn record_changed() -> AppError {
    AppError::conflict("record_changed", "Someone else changed this meanwhile; reload it")
}

/// `409 record_changed` when the record, stored at version `stored`, is no longer the one a form read (`seen`).
pub fn check_seen(seen: Option<time::OffsetDateTime>, stored: time::OffsetDateTime) -> AppResult<()> {
    if seen.is_some_and(|seen| seen != stored) {
        return Err(record_changed());
    }
    Ok(())
}

/// [`check_seen`] of a row of `table` (404 when it is gone), held until the transaction ends: of two saves from one
/// version the second one waits for the first and is refused.
pub async fn hold_seen(
    db: &mut sqlx::PgConnection,
    table: &'static str,
    company: uuid::Uuid,
    id: uuid::Uuid,
    seen: Option<time::OffsetDateTime>,
) -> AppResult<()> {
    let sql = format!("SELECT updated_at FROM {table} WHERE id = $1 AND company_id = $2 FOR UPDATE");
    let stored = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(company)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    check_seen(seen, stored)
}

/// `updated_at` of the company's rows of `table`, by id, for a list whose records are loaded without it. Read before
/// the records: one changed in between is shown with the older version, whose save is refused, never the other way round.
pub async fn versions(
    db: impl sqlx::PgExecutor<'_>,
    table: &'static str,
    company: uuid::Uuid,
) -> AppResult<std::collections::HashMap<uuid::Uuid, String>> {
    let sql = format!("SELECT id, updated_at FROM {table} WHERE company_id = $1");
    let rows: Vec<(uuid::Uuid, time::OffsetDateTime)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(company).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, at)| (id, crate::rfc3339(at))).collect())
}

/// `?updated_at=` of a deletion: the version the person saw, as an edit sends it. Left out: not checked.
#[derive(serde::Deserialize, Default)]
pub struct Shown {
    pub updated_at: Option<String>,
}

/// What a screen showed of a tax document (a return, a disclosure, a Tax Group; docs/API.md "Revisions"):
/// `<stored>.<digest>`, the version stored and a digest of the figures worked out from it, keyed with `key` (the
/// company's) so that it tells nothing of figures the member is not shown.
pub fn revision(key: &[u8], stored: &str, shown: &Value) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes any key");
    mac.update(shown.to_string().as_bytes());
    format!("{stored}.{}", crate::crypto::hex(&mac.finalize().into_bytes()[..16]))
}

/// `409 code` when `sent`, the revision a screen showed (left out: not checked), is not of `stored` or, given `shown`,
/// not of those figures: a save from it would undo a change made since, an approval or a filing would cover figures
/// nobody saw.
pub fn unchanged(
    sent: Option<&str>,
    (key, stored, shown): (&[u8], &str, Option<&Value>),
    code: &'static str,
    message: &str,
) -> AppResult<()> {
    let Some(sent) = sent else { return Ok(()) };
    let same = match shown {
        Some(shown) => crate::crypto::ct_eq(sent.as_bytes(), revision(key, stored, shown).as_bytes()),
        None => sent.split_once('.').map_or(sent, |(s, _)| s) == stored,
    };
    if same { Ok(()) } else { Err(AppError::conflict(code, message.to_string())) }
}

/// A code of one of the PINT AE code lists (`codelists`): the Schematron refuses any other (ibr-cl-*).
pub fn listed(list: &str, code: &str) -> bool {
    !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric()) && list.contains(&format!(" {code} "))
}

/// ISO 3166-1 alpha-2 (ibr-cl-14).
pub fn is_country(s: &str) -> bool {
    s.len() == 2 && listed(crate::codelists::COUNTRIES, s)
}

/// ISO 4217 (ibr-cl-04).
pub fn is_currency(s: &str) -> bool {
    s.len() == 3 && listed(crate::codelists::CURRENCIES, s)
}

/// UN/ECE Recommendation 20 or 21 unit of measure (ibr-cl-23).
pub fn is_unit(s: &str) -> bool {
    listed(crate::codelists::UNITS, s)
}

pub fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// An XML document from outside (e-invoices, bank statements, ledger exports), refused when it has more than 256
/// attributes in one element or 64 namespace declarations: roxmltree compares each attribute with the element's
/// earlier ones and copies the namespaces in scope into each element that declares one, so a hostile document
/// within the body limit would keep a worker busy for minutes. Real documents stay far below both. DTDs (and
/// so entities) are refused by the parser.
pub fn xml(text: &str) -> Result<roxmltree::Document<'_>, String> {
    let (mut in_tag, mut quote, mut attributes, mut i) = (false, 0u8, 0, 0);
    while let Some(&b) = text.as_bytes().get(i) {
        i += 1;
        match b {
            b'"' | b'\'' if in_tag && quote == 0 => quote = b,
            _ if quote != 0 => quote = if b == quote { 0 } else { quote },
            b'<' => {
                // A quote in a comment, a CDATA section or a processing instruction (`<!-- Seller's copy -->`)
                // opens nothing: skipped whole.
                let skip = [("!--", "-->"), ("![CDATA[", "]]>"), ("?", "?>")]
                    .into_iter()
                    .find(|(o, _)| text[i..].starts_with(o));
                if let Some((open, close)) = skip {
                    i = text[i + open.len()..].find(close).map_or(text.len(), |p| i + open.len() + p + close.len());
                    continue;
                }
                (in_tag, attributes) = (true, 0)
            }
            b'>' => in_tag = false,
            b'=' if in_tag => {
                attributes += 1;
                if attributes > 256 {
                    return Err("too many attributes in one element".into());
                }
            }
            _ => {}
        }
    }
    if text.matches("xmlns").count() > 64 {
        return Err("too many namespace declarations".into());
    }
    roxmltree::Document::parse(text).map_err(|e| e.to_string())
}

/// The form two entries of one name or document number share however they were typed: NFKC (composed and
/// decomposed accents, full-width letters and no-break spaces alike), without invisible characters (zero-width,
/// bidirectional controls, BOM, soft hyphen, variation selectors), spaces collapsed, lower-cased. For comparing
/// only: the text is kept as typed.
pub fn fold(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let invisible = |c: &char| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
    };
    let plain: String = s.nfkc().filter(|c| !invisible(c)).collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The zeros of the scripts' decimal digits (Unicode Nd in the basic plane, each followed by its 1 to 9): Arabic, Persian,
/// Devanagari, Bengali, … full-width.
const ZEROS: [u32; 36] = [
    0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6, 0xe50, 0xed0, 0xf20,
    0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0,
    0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
];

/// Digits of any script as 0-9, and the Arabic and full-width decimal and thousands marks as "." and ",": how a file's numbers, dates and
/// tax numbers are read (`normalizeDigits` on the web).
pub fn latin_digits(s: &str) -> String {
    let digit = |c: char| {
        let zero = ZEROS.iter().find(|z| (**z..**z + 10).contains(&(c as u32)))?;
        char::from_digit(c as u32 - zero, 10)
    };
    s.chars()
        .map(|c| match c {
            _ if c.is_ascii() => c,
            '٫' | '．' => '.',
            '٬' | '，' => ',',
            c => digit(c).unwrap_or(c),
        })
        .collect()
}

/// The digits of a tax number in a file, however they are written and grouped; `Err` with the text when it gives no TRN.
pub fn trn_in(s: &str) -> Result<Option<String>, String> {
    let digits: String = latin_digits(s).chars().filter(char::is_ascii_digit).collect();
    match s.trim() {
        "" => Ok(None),
        _ if is_trn(&digits) => Ok(Some(digits)),
        text => Err(text.to_string()),
    }
}

/// Strips spaces and upper-cases identifiers users like to type with separators.
/// An Emirates ID number as written without spaces or dashes: 15 digits from 784.
pub fn is_emirates_id(s: &str) -> bool {
    s.len() == 15 && s.starts_with("784") && digits(s)
}

pub fn compact_upper(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect()
}

/// Collects field errors so a form gets every problem at once.
#[derive(Default)]
pub struct Errors(pub Vec<(String, &'static str)>);

impl Errors {
    pub fn add(&mut self, field: impl Into<String>, code: &'static str) {
        self.0.push((field.into(), code));
    }

    /// Required text with length bounds (in characters).
    pub fn text(&mut self, field: &str, value: &str, min: usize, max: usize) {
        let n = value.chars().count();
        if n == 0 && min > 0 {
            self.add(field, "required");
        } else if n < min {
            self.add(field, "too_short");
        } else if n > max {
            self.add(field, "too_long");
        }
    }

    pub fn opt_text(&mut self, field: &str, value: &Option<String>, max: usize) {
        if let Some(v) = value {
            self.text(field, v, 0, max);
        }
    }

    /// Optional value that must satisfy `check` when present.
    pub fn opt(&mut self, field: &str, value: &Option<String>, check: fn(&str) -> bool, code: &'static str) {
        if let Some(v) = value {
            if !check(v) {
                self.add(field, code);
            }
        }
    }

    pub fn decimal(&mut self, field: &str, v: Decimal, min: Decimal, max: Decimal, max_scale: u32) {
        if v < min || v > max {
            self.add(field, "out_of_range");
        } else if v.normalize().scale() > max_scale {
            self.add(field, "invalid_decimal");
        }
    }

    pub fn finish(self) -> AppResult<()> {
        if self.0.is_empty() { Ok(()) } else { Err(AppError::Validation(self.0)) }
    }
}

/// Trims strings and removes empty ones (and nulls) from objects so `#[serde(default)]` applies.
/// Password fields are left untouched: whitespace can be part of a passphrase.
fn clean(v: Value) -> Value {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Value::Null } else { Value::String(t.to_string()) }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(clean).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| {
                    let v = if k.contains("password") { v } else { clean(v) };
                    (k, v)
                })
                .filter(|(_, v)| !v.is_null())
                .collect(),
        ),
        other => other,
    }
}

/// JSON body extractor that normalises whitespace before deserialising.
pub struct Input<T>(pub T);

async fn json_body<S: Send + Sync>(req: Request, state: &S) -> Result<Value, AppError> {
    let bytes = axum::body::Bytes::from_request(req, state)
        .await
        .map_err(|_| AppError::bad_request("Request body too large or unreadable"))?;
    let value = serde_json::from_slice(&bytes).map_err(|e| AppError::bad_request(format!("Invalid JSON: {e}")))?;
    // PostgreSQL text cannot hold U+0000: a plaintext column (a token's name, a user's email) would fail the query.
    if has_nul(&value) {
        return Err(AppError::bad_request("Text cannot contain NUL characters"));
    }
    Ok(value)
}

fn has_nul(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\0'),
        Value::Array(a) => a.iter().any(has_nul),
        Value::Object(o) => o.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        _ => false,
    }
}

fn typed<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(clean(value)).map_err(|e| AppError::bad_request(format!("Invalid request: {e}")))
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Input<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        typed(json_body(req, state).await?).map(Input)
    }
}

/// Like [`Input`], plus the top-level fields sent as `null` or blank, which `Input` drops: for edits
/// where clearing a field is not the same as leaving it out.
pub struct Patch<T>(pub T, pub Vec<String>);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Patch<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let value = json_body(req, state).await?;
        let cleared = value
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| clean((*v).clone()).is_null())
            .map(|(k, _)| k.clone())
            .collect();
        Ok(Patch(typed(value)?, cleared))
    }
}

/// Like [`Input`] for an endpoint whose body is optional: no body is `T::default()` (issuing an invoice, which may
/// carry a credit-limit override).
#[derive(Default)]
pub struct InputOr<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Default> FromRequest<S> for InputOr<T> {
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|_| AppError::bad_request("Request body too large or unreadable"))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(InputOr(T::default()));
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|e| AppError::bad_request(format!("Invalid JSON: {e}")))?;
        if has_nul(&value) {
            return Err(AppError::bad_request("Text cannot contain NUL characters"));
        }
        typed(value).map(InputOr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_references_are_checked() {
        let id = Uuid::from_u128;
        assert_eq!(new_refs(Some(id(1)), None), [id(1)], "a new record");
        assert!(new_refs(Some(id(1)), Some(id(1))).is_empty(), "kept");
        assert!(new_refs(None, Some(id(1))).is_empty(), "taken away");
        assert_eq!(new_refs([id(1), id(2), id(3)], [id(3), id(1)]), [id(2)]);
    }

    #[test]
    fn xml_attribute_cap_skips_comments_cdata_and_instructions() {
        let attrs: String = (0..300).map(|i| format!(" a{i}=\"1\"")).collect();
        for before in ["", "<!-- Seller's copy -->", "<![CDATA[ it's ]]>", "<?note it's?>", "<!-- \" -->"] {
            let doc = format!("<?xml version=\"1.0\"?><r>{before}<e{attrs}/></r>");
            assert!(xml(&doc).is_err(), "300 attributes after {before:?}");
        }
        let fine = "<?xml version=\"1.0\"?><!-- Seller's copy --><r a=\"it's\"><![CDATA[ \" ]]><?pi ' ?><e b='\"'>x > y</e></r>";
        assert!(xml(fine).is_ok());
    }

    #[test]
    fn fold_compares_unicode_forms_alike() {
        let same = |a: &str, b: &str| fold(a) == fold(b);
        assert!(same("Café Trading", "Cafe\u{301} Trading"), "NFC and NFD");
        assert!(same("INV-7", "ＩＮＶ\u{200b}-7"), "full-width and zero-width");
        assert!(same("Café Trading", " CAFÉ\u{feff}\u{a0} trading "), "BOM, no-break space, case, spaces");
        assert!(!same("INV-7", "INV-8") && !same("Gulf Paper", "Gulf Papers"));
    }

    #[test]
    fn digits_of_every_script_read_alike() {
        for trn in [
            "١٠٠٢٢٢٣٣٣٤٠٠٠٠٣",
            "۱۰۰۲۲۲۳۳۳۴۰۰۰۰۳",
            "१००२२२३३३४००००३",
            "１００２２２３３３４００００３",
            "100-2223-3340-0003",
        ] {
            assert_eq!(trn_in(trn), Ok(Some("100222333400003".into())), "{trn}");
        }
        assert_eq!(latin_digits("١٬٠٥٠٫٧٥ AED"), "1,050.75 AED");
        assert_eq!(latin_digits("１，０５０．７５"), "1,050.75");
        assert_eq!((trn_in("  "), trn_in("N/A")), (Ok(None), Err("N/A".into())));
        assert!(trn_in("100222333").is_err());
    }

    #[test]
    fn identifiers() {
        assert!(is_trn("100123456700003"));
        assert!(!is_trn("100123456700004"), "must end with 03");
        assert!(!is_trn("200123456700003"), "must start with 1");
        assert!(!is_trn("10012345670003"));
        assert!(is_tin("1001234567"));
        assert!(!is_tin("0001234567"));
        // Real LEIs from the GLEIF register.
        assert!(is_lei("5493001KJTIIGC8Y1R12"));
        assert!(is_lei("HWUPKR0MPOU8FGXBT394"));
        assert!(!is_lei("5493001KJTIIGC8Y1R13"));
        assert!(!is_lei("5493001kjtiigc8y1r12"));
        assert!(is_duns("150483782"));
        assert!(!is_duns("15048378"));
        assert!(is_iban("AE070331234567890123456"));
        assert!(!is_iban("AE070331234567890123457"));
        assert!(is_iban("GB82WEST12345698765432"));
        assert!(!is_iban("AE07033123456789012345"), "UAE IBAN must be 23 chars");
    }

    #[test]
    fn code_lists_match_the_schematron() {
        assert!(is_currency("AED") && is_currency("XAU") && !is_currency("ABC") && !is_currency("aed"));
        assert!(is_country("AE") && is_country("1A") && !is_country("XK") && !is_country("ZZ"));
        assert!(is_unit("C62") && is_unit("XBX") && is_unit("TNE") && !is_unit("XX9") && !is_unit("BX"));
        // No partial match across the spaces that separate the codes.
        assert!(!is_unit("C6") && !is_unit("") && !listed(crate::codelists::UNITS, "C62 H87") && !is_unit(" "));
        assert!(listed(crate::codelists::EAS, "0235") && listed(crate::codelists::EAS, "9930"));
        assert!(!listed(crate::codelists::EAS, "0236"));
    }

    #[test]
    fn contact_formats() {
        assert!(is_email("cfo@example.ae"));
        assert!(!is_email("cfo@example"));
        assert!(!is_email("c fo@example.ae"));
        assert!(is_phone("+97143001234"));
        assert!(!is_phone("043001234"));
        assert!(is_https_url("https://example.ae"));
        assert!(!is_https_url("http://example.ae"));
        assert!(parse_date("2026-02-29").is_none());
        assert!(parse_date("2028-02-29").is_some());
        assert!(parse_date("9999-12-31").is_none() && parse_date("0001-01-01").is_none());
        assert!(parse_date("1900-01-01").is_some() && parse_date("2199-12-31").is_some());
    }

    #[test]
    fn a_revision_names_the_version_and_its_figures() {
        let (key, figures, other) =
            ([7u8; 32], serde_json::json!({ "payable": "100.00" }), serde_json::json!({ "payable": "100.01" }));
        let r = revision(&key, "new", &figures);
        let check = |sent: Option<&str>, stored: &str, shown| unchanged(sent, (&key, stored, shown), "x_changed", "m");
        assert!(r.starts_with("new.") && r.len() == 36, "{r}");
        assert!(check(Some(&r), "new", Some(&figures)).is_ok() && check(Some(&r), "new", None).is_ok());
        assert!(check(None, "17", Some(&figures)).is_ok(), "left out: not checked");
        // Another version stored, other figures, another key, or no figures at all: refused.
        assert!(check(Some(&r), "17", None).is_err());
        assert!(check(Some(&r), "new", Some(&other)).is_err());
        assert!(unchanged(Some(&r), (&[8u8; 32], "new", Some(&figures)), "x_changed", "m").is_err());
        assert!(check(Some("new"), "new", Some(&figures)).is_err() && check(Some(""), "new", None).is_err());
    }

    #[test]
    fn clean_trims_and_nulls() {
        let v = clean(serde_json::json!({"a": "  x ", "b": "   ", "c": [" y", ""], "password": " p "}));
        assert_eq!(v, serde_json::json!({"a": "x", "c": ["y", null], "password": " p "}));
    }
}
