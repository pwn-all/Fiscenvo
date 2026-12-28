//! Exchange rates (docs/FX-RATES.md): daily fiat rates from public providers, to pre-fill the rate wherever
//! an amount in another currency is converted to AED.
//!
//! - VAT: an amount in another currency on a tax invoice is converted at the rate approved by the Central Bank
//!   of the UAE on the date of supply (Federal Decree-Law 8/2017 Art. 69), and the invoice shows the rate
//!   applied (Executive Regulation, Cabinet Decision 52/2017, Art. 59(1)(k)). FTA public clarification VATP004:
//!   the rate exactly as published, with its decimals; the Central Bank publishes the day's rates around
//!   18:00, and an invoice issued before that may use the rate on its website at the time (the previous
//!   day's). Tax documents therefore always default to the Central Bank's rate (`VAT`), whatever the company
//!   chose for the rest.
//! - Everything else (bank accounts, projects, reports) uses the company's provider, chosen by an owner or
//!   admin in Settings → Services; its API key is sealed with the company key (`companies.fx_enc`). The
//!   server's `FX_PROVIDER` / `FX_API_KEY` are the default for companies that chose none.
//! - Rates are public: one cache (`fx_rates`) holds what keyless providers published, for every company, with
//!   no company data and no secrets. A keyed service licenses its data to the key's holder, so what one
//!   company's key fetched is cached for that company only (its id in the cache's provider column). Keyless
//!   providers are refreshed by the hourly housekeeping and fetched on demand; keyed ones only on demand, in a
//!   member's request (the server holds no company key on its own).
//! - A day without a publication (weekend, holiday, today before publication) takes the latest rate on or
//!   before it, up to a week back, and says which day that is.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::{Json, Router, routing::get, routing::post};
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use time::macros::format_description;
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{Errors, Input, parse_date};
use crate::{AppState, invoices};
use axum::response::{IntoResponse, Response};

const AAD: &str = "companies-fx";
/// The Central Bank of the UAE: the rate VAT law requires (Decree-Law Art. 69).
pub const VAT: &str = "cbuae";
/// AED per US dollar: the dirham's peg, fixed by the Central Bank since 1997. It bridges providers that
/// publish no AED rate (the ECB).
const PEG: Decimal = Decimal::from_parts(36725, 0, 0, false, 4);
/// How far back a day without a publication looks for the latest one.
const WINDOW_DAYS: i64 = 7;
const TIMEOUT: Duration = Duration::from_secs(10);
/// A day's rates are a few kilobytes (CBUAE's page about 30 KB); anything far larger is not a rate list.
const MAX_BODY: usize = 1024 * 1024;
const MAX_ROWS: usize = 2000;
/// A day a provider answered without rates (weekend, holiday, not published yet) is asked again after this.
const EMPTY_TTL: Duration = Duration::from_secs(3600);
/// A keyless provider that failed is left alone this long, so pages that need a rate do not wait on it.
const FAILED_TTL: Duration = Duration::from_secs(300);
/// Provider calls one company's members may cause per hour (cache hits are free).
const FETCHES_PER_HOUR: u32 = 120;

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "companies.fx_enc",
        aad: AAD,
        select: "SELECT id, fx_enc AS data FROM companies WHERE id = $1 AND fx_enc IS NOT NULL",
        update: "UPDATE companies SET fx_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "fx_revaluations.data",
        aad: "fx_revaluations",
        select: "SELECT id, data FROM fx_revaluations WHERE company_id = $1",
        update: "UPDATE fx_revaluations SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    /// The source as the forms show it: "CBUAE, 11 Dec 2026".
    pub short: &'static str,
    /// Needs an API key (the company's own, or the server's default).
    pub keyed: bool,
    /// Base URL; `FX_API_URL` replaces every provider's (tests, a gateway).
    url: &'static str,
    /// Days before the asked one that its answer covers (the ECB answers a range).
    span: i64,
}

/// Chosen for popularity and terms that allow this use (docs/FX-RATES.md "Providers"). XE and OANDA are out:
/// paid licences whose terms keep their data out of accounting systems or are not public.
pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: VAT,
        name: "Central Bank of the UAE",
        short: "CBUAE",
        keyed: false,
        url: "https://centralbank.ae",
        span: 0,
    },
    Provider {
        id: "ecb",
        name: "European Central Bank",
        short: "ECB",
        keyed: false,
        url: "https://data-api.ecb.europa.eu",
        span: 9,
    },
    Provider {
        id: "openexchangerates",
        name: "Open Exchange Rates",
        short: "Open Exchange Rates",
        keyed: true,
        url: "https://openexchangerates.org",
        span: 0,
    },
    Provider {
        id: "exchangerate_api",
        name: "ExchangeRate-API",
        short: "ExchangeRate-API",
        keyed: true,
        url: "https://v6.exchangerate-api.com",
        span: 0,
    },
    Provider { id: "fixer", name: "Fixer", short: "Fixer", keyed: true, url: "https://data.fixer.io", span: 0 },
    Provider {
        id: "currencylayer",
        name: "currencylayer",
        short: "currencylayer",
        keyed: true,
        url: "https://api.currencylayer.com",
        span: 0,
    },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// The server's default for companies that chose no provider: `FX_PROVIDER` (the Central Bank when unset),
/// with `FX_API_KEY` for a keyed one; `FX_API_URL` replaces every provider's address (tests, a gateway).
#[derive(Clone, Default)]
pub struct FxConfig {
    pub provider: Option<String>,
    pub api_key: Option<String>,
    pub url: Option<String>,
}

impl std::fmt::Debug for FxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FxConfig")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("url", &self.url)
            .finish()
    }
}

impl FxConfig {
    pub fn from_env() -> Self {
        let get = |n: &str| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let c = Self { provider: get("FX_PROVIDER"), api_key: get("FX_API_KEY"), url: get("FX_API_URL") };
        if let Some(p) = &c.provider
            && provider(p).is_none()
        {
            let ids: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
            panic!("FX_PROVIDER must be one of {} (got {p})", ids.join(", "));
        }
        c
    }

    fn default_provider(&self) -> &'static Provider {
        self.provider.as_deref().and_then(provider).unwrap_or(&PROVIDERS[0])
    }

    /// The server's key, for its own default provider only.
    fn key_for(&self, p: &Provider) -> Option<String> {
        self.api_key.clone().filter(|_| p.keyed && self.default_provider().id == p.id)
    }
}

fn base_url(st: &AppState, p: &Provider) -> String {
    st.cfg.fx.url.clone().unwrap_or_else(|| p.url.to_string()).trim_end_matches('/').to_string()
}

// ---------------------------------------------------------------------------
// Parsing what providers answer (pure, tested against recorded responses)
// ---------------------------------------------------------------------------

/// One day's rates: one unit of `base` is worth `rate` units of `currency`.
pub type Rates = Vec<(String, String, Decimal)>;

fn is_code(c: &str) -> bool {
    c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase())
}

/// A positive rate as published, in plain or scientific notation (CBUAE writes `4.1E-05`).
fn number(s: &str) -> Option<Decimal> {
    let s = s.trim();
    let d = if s.contains(['e', 'E']) { Decimal::from_scientific(s).ok() } else { Decimal::from_str(s).ok() };
    d.filter(|d| *d > Decimal::ZERO && *d < Decimal::from(1_000_000_000_000u64))
}

fn json_number(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => number(&n.to_string()),
        Value::String(s) => number(s),
        _ => None,
    }
}

/// CBUAE's names on its rates table → ISO 4217. A name it adds later is skipped until listed here.
const CBUAE_NAMES: &[(&str, &str)] = &[
    ("us dollar", "USD"),
    ("argentine peso", "ARS"),
    ("australian dollar", "AUD"),
    ("bangladesh taka", "BDT"),
    ("bahrani dinar", "BHD"),
    ("bahraini dinar", "BHD"),
    ("brunei dollar", "BND"),
    ("brazilian real", "BRL"),
    ("botswana pula", "BWP"),
    ("belarus rouble", "BYN"),
    ("canadian dollar", "CAD"),
    ("swiss franc", "CHF"),
    ("chilean peso", "CLP"),
    ("chinese yuan", "CNY"),
    ("colombian peso", "COP"),
    ("czech koruna", "CZK"),
    ("danish krone", "DKK"),
    ("algerian dinar", "DZD"),
    ("egypt pound", "EGP"),
    ("euro", "EUR"),
    ("gb pound", "GBP"),
    ("hongkong dollar", "HKD"),
    ("hungarian forint", "HUF"),
    ("indonesia rupiah", "IDR"),
    ("indian rupee", "INR"),
    ("iceland krona", "ISK"),
    ("jordan dinar", "JOD"),
    ("japanese yen", "JPY"),
    ("kenya shilling", "KES"),
    ("korean won", "KRW"),
    ("kuwaiti dinar", "KWD"),
    ("kazakhstan tenge", "KZT"),
    ("lebanon pound", "LBP"),
    ("sri lanka rupee", "LKR"),
    ("moroccan dirham", "MAD"),
    ("macedonia denar", "MKD"),
    ("mexican peso", "MXN"),
    ("malaysia ringgit", "MYR"),
    ("nigerian naira", "NGN"),
    ("norwegian krone", "NOK"),
    ("newzealand dollar", "NZD"),
    ("omani rial", "OMR"),
    ("peru sol", "PEN"),
    ("philippine piso", "PHP"),
    ("pakistan rupee", "PKR"),
    ("polish zloty", "PLN"),
    ("qatari riyal", "QAR"),
    ("serbian dinar", "RSD"),
    ("russia rouble", "RUB"),
    ("saudi riyal", "SAR"),
    ("sudanese pound", "SDG"),
    ("swedish krona", "SEK"),
    ("singapore dollar", "SGD"),
    ("thai baht", "THB"),
    ("tunisian dinar", "TND"),
    ("turkish lira", "TRY"),
    ("trin tob dollar", "TTD"),
    ("taiwan dollar", "TWD"),
    ("tanzania shilling", "TZS"),
    ("uganda shilling", "UGX"),
    ("vietnam dong", "VND"),
    ("yemen rial", "YER"),
    ("south africa rand", "ZAR"),
    ("zambian kwacha", "ZMW"),
    ("azerbaijan manat", "AZN"),
    ("bulgarian lev", "BGN"),
    ("ethiopian birr", "ETB"),
    ("iraqi dinar", "IQD"),
    ("israeli new shekel", "ILS"),
    ("libyan dinar", "LYD"),
    ("mauritian rupee", "MUR"),
    ("nepalese rupee", "NPR"),
    ("romanian leu", "RON"),
    ("syrian pound", "SYP"),
    ("turkmen manat", "TMT"),
    ("uzbekistani som", "UZS"),
    ("iranian rial", "IRR"),
];

/// The text of one table cell (what follows `<td`), whitespace collapsed.
fn cell_text(cell: &str) -> String {
    let inner = cell.split_once('>').map_or("", |(_, r)| r);
    let inner = &inner[..inner.find("</td").unwrap_or(inner.len())];
    inner.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// CBUAE's "Exchange rates against UAE Dirham for VAT related obligations" for one date: the publication day
/// ("Last updated: Thursday 10 December 2026 06:05:20 PM") and AED per unit of each currency, as published.
/// `Ok(None)`: nothing published that day (the page comes back without a date and rows). `Err`: the page is
/// not the one this reads (its layout changed).
pub(crate) fn parse_cbuae(html: &str) -> Result<Option<(Date, Rates)>, ()> {
    let at = html.find("Last updated:").ok_or(())?;
    let rest = &html[at + "Last updated:".len()..];
    let words: Vec<&str> = rest[..rest.find('<').unwrap_or(rest.len())].split_whitespace().collect();
    if words.is_empty() {
        return Ok(None);
    }
    let day = words.iter().position(|w| w.bytes().all(|b| b.is_ascii_digit())).ok_or(())?;
    let stamp = words.get(day..day + 3).ok_or(())?.join(" ");
    let date =
        Date::parse(&stamp, format_description!("[day padding:none] [month repr:long] [year]")).map_err(|_| ())?;
    let mut rates = Rates::new();
    for row in html.split("<tr").skip(1) {
        let cells: Vec<String> = row.split("<td").skip(1).map(cell_text).collect();
        let [.., name, value] = cells.as_slice() else { continue };
        let name = name.to_lowercase();
        let code = CBUAE_NAMES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c);
        if let (Some(code), Some(rate)) = (code, number(value)) {
            rates.push((code.into(), "AED".into(), rate));
        }
    }
    if rates.is_empty() { Err(()) } else { Ok(Some((date, rates))) }
}

/// The ECB Data Portal's `csvdata` (`detail=dataonly`) for the euro reference rates: one row per currency and
/// day, foreign currency per euro. An empty body is a range without publications.
// shortcut: splits on commas, which `detail=dataonly` never quotes; use a CSV reader if more columns are asked.
pub(crate) fn parse_ecb(csv: &str) -> Result<Vec<(Date, Rates)>, ()> {
    let mut lines = csv.lines().filter(|l| !l.trim().is_empty());
    let Some(head) = lines.next() else { return Ok(Vec::new()) };
    let head: Vec<&str> = head.split(',').map(str::trim).collect();
    let col = |n: &str| head.iter().position(|h| *h == n).ok_or(());
    let (cur, denom, day, value) = (col("CURRENCY")?, col("CURRENCY_DENOM")?, col("TIME_PERIOD")?, col("OBS_VALUE")?);
    let mut days: BTreeMap<Date, Rates> = BTreeMap::new();
    for line in lines {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        let field = |i: usize| f.get(i).copied().unwrap_or_default();
        if let (Some(d), Some(rate)) = (parse_date(field(day)), number(field(value))) {
            days.entry(d).or_default().push((field(denom).into(), field(cur).into(), rate));
        }
    }
    Ok(days.into_iter().collect())
}

/// `{ "AED": 3.6725, … }` per one `base`; `prefix`: currencylayer's keys (`USDAED`) start with the base.
fn json_rates(base: &str, rates: &Value, prefix: bool) -> Rates {
    let Some(map) = rates.as_object() else { return Rates::new() };
    map.iter()
        .filter_map(|(k, v)| {
            let code = if prefix { k.strip_prefix(base)? } else { k.as_str() };
            Some((base.to_string(), code.to_string(), json_number(v)?))
        })
        .collect()
}

/// What a provider said, as rates by day or an error for the user.
enum Parsed {
    Days(Vec<(Date, Rates)>),
    KeyRejected,
    /// The provider refused (plan, quota, request), with its own short reason.
    Refused(String),
    /// Nothing it could read.
    Unreadable,
}

/// A provider's own reason, kept short and printable (it is shown to the user).
fn reason(v: &Value, keys: &[&str]) -> String {
    let text = keys.iter().find_map(|k| {
        v.pointer(k).and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_u64().map(|n| n.to_string())))
    });
    text.unwrap_or_else(|| "unknown error".into()).chars().filter(|c| !c.is_control()).take(120).collect()
}

/// A provider's answer to a request for `asked` (`latest`: its current rates were asked for).
fn parse(p: &Provider, asked: Date, status: StatusCode, body: &[u8]) -> Parsed {
    let text = String::from_utf8_lossy(body);
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    match p.id {
        VAT if status.is_success() => match parse_cbuae(&text) {
            Ok(day) => Parsed::Days(day.into_iter().collect()),
            Err(()) => Parsed::Unreadable,
        },
        // A range without data answers 404 (no series) or an empty 200.
        "ecb" if status == StatusCode::NOT_FOUND => Parsed::Days(Vec::new()),
        "ecb" if status.is_success() => parse_ecb(&text).map_or(Parsed::Unreadable, Parsed::Days),
        "openexchangerates" => match v["message"].as_str() {
            _ if status.is_success() && v["rates"].is_object() => {
                let base = v["base"].as_str().unwrap_or("USD");
                Parsed::Days(vec![(asked, json_rates(base, &v["rates"], false))])
            }
            Some("invalid_app_id" | "missing_app_id") => Parsed::KeyRejected,
            Some("not_available") => Parsed::Days(Vec::new()),
            Some(_) => Parsed::Refused(reason(&v, &["/description", "/message"])),
            None => Parsed::Unreadable,
        },
        "exchangerate_api" => match v["result"].as_str() {
            Some("success") => {
                let base = v["base_code"].as_str().unwrap_or("USD");
                // `history` names its day; `latest` (the free plan) its last update, in UTC.
                let day = match (v["year"].as_i64(), v["month"].as_u64(), v["day"].as_u64()) {
                    (Some(y), Some(m), Some(d)) => time::Month::try_from(m as u8)
                        .ok()
                        .and_then(|m| Date::from_calendar_date(y as i32, m, d as u8).ok()),
                    _ => v["time_last_update_unix"]
                        .as_i64()
                        .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok())
                        .map(|t| t.date()),
                };
                let rates = if v["conversion_rates"].is_object() { &v["conversion_rates"] } else { &v["rates"] };
                day.map_or(Parsed::Unreadable, |d| Parsed::Days(vec![(d, json_rates(base, rates, false))]))
            }
            Some(_) => match v["error-type"].as_str() {
                Some("invalid-key" | "inactive-account") => Parsed::KeyRejected,
                Some("no-data-available") => Parsed::Days(Vec::new()),
                _ => Parsed::Refused(reason(&v, &["/error-type"])),
            },
            None => Parsed::Unreadable,
        },
        // apilayer's two: Fixer (base EUR on the free plan) and currencylayer (`source` and `quotes`).
        "fixer" | "currencylayer" => match v["success"].as_bool() {
            Some(true) => {
                let day = v["date"].as_str().and_then(parse_date).unwrap_or(asked);
                let rates = if p.id == "fixer" {
                    json_rates(v["base"].as_str().unwrap_or("EUR"), &v["rates"], false)
                } else {
                    json_rates(v["source"].as_str().unwrap_or("USD"), &v["quotes"], true)
                };
                Parsed::Days(vec![(day, rates)])
            }
            // 101 no or invalid key, 102 inactive account; 106 no rates for the date.
            Some(false) => match v["error"]["code"].as_u64() {
                Some(101 | 102) => Parsed::KeyRejected,
                Some(106) => Parsed::Days(Vec::new()),
                _ => Parsed::Refused(reason(&v, &["/error/info", "/error/type", "/error/code"])),
            },
            None => Parsed::Unreadable,
        },
        _ if p.keyed && (status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN) => Parsed::KeyRejected,
        _ => Parsed::Unreadable,
    }
}

/// AED for one unit of `currency` from one day's rates: published directly (CBUAE), inverted, or crossed
/// through a base (one unit of the base in AED divided by its units of `currency`). The ECB publishes no AED:
/// its euro rates cross through the dollar at the dirham's peg. Rates that are not published as such are
/// rounded to the 6 decimals a document's rate takes.
pub fn aed_per(rates: &[(String, String, Decimal)], currency: &str) -> Option<Decimal> {
    if currency == "AED" {
        return Some(Decimal::ONE);
    }
    let get = |base: &str, cur: &str| -> Option<Decimal> {
        if base == cur { Some(Decimal::ONE) } else { rates.iter().find(|r| r.0 == base && r.1 == cur).map(|r| r.2) }
    };
    if let Some(r) = rates.iter().find(|r| r.0 == currency && r.1 == "AED").map(|r| r.2) {
        return Some(r.normalize());
    }
    let round = |r: Decimal| Some(r.round_dp(6).normalize()).filter(|r| !r.is_zero());
    if let Some(r) = rates.iter().find(|r| r.0 == "AED" && r.1 == currency).map(|r| r.2) {
        return Decimal::ONE.checked_div(r).and_then(round);
    }
    let bases: BTreeSet<&str> = rates.iter().map(|r| r.0.as_str()).collect();
    bases.into_iter().find_map(|b| {
        let aed = get(b, "AED").or_else(|| get(b, "USD").map(|usd| usd * PEG))?;
        aed.checked_div(get(b, currency)?).and_then(round)
    })
}

// ---------------------------------------------------------------------------
// Fetching and the cache
// ---------------------------------------------------------------------------

/// What a provider said about a day it gave no rates for.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    /// It answered: nothing published.
    Empty,
    /// It did not answer, or not readably.
    Failed,
}

/// Days a provider answered without rates (or a keyless one failed on), by endpoint: not asked again for a
/// while. Per instance.
static CHECKED: Mutex<BTreeMap<(String, Date), (Asked, Instant)>> = Mutex::new(BTreeMap::new());

fn checked(slot: &str, day: Date) -> Option<Asked> {
    let m = CHECKED.lock().unwrap();
    m.get(&(slot.to_string(), day)).filter(|(_, until)| *until > Instant::now()).map(|(said, _)| *said)
}

fn mark(slot: &str, day: Date, said: Asked, ttl: Duration) {
    let mut m = CHECKED.lock().unwrap();
    let now = Instant::now();
    m.retain(|_, (_, until)| *until > now);
    m.insert((slot.to_string(), day), (said, now + ttl));
}

fn unavailable(p: &Provider) -> AppError {
    AppError::new(
        StatusCode::BAD_GATEWAY,
        "fx_unavailable",
        format!("{} did not answer with its rates: try again in a few minutes, or type the rate it published", p.name),
    )
}

fn key_missing(p: &Provider) -> AppError {
    AppError::conflict("fx_key_missing", format!("{} needs an API key: Settings → Services → Exchange rates", p.name))
}

fn key_rejected(p: &Provider) -> AppError {
    AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "fx_key_rejected", format!("{} did not accept the API key", p.name))
}

fn with_query(url: &str, pairs: &[(&str, &str)]) -> AppResult<url::Url> {
    url::Url::parse_with_params(url, pairs).map_err(|_| AppError::internal("bad exchange-rate URL"))
}

/// One request to a provider for the rates of `day` (and the days before it its answer covers).
async fn fetch(st: &AppState, p: &Provider, key: Option<&str>, day: Date) -> AppResult<Vec<(Date, Rates)>> {
    let base = base_url(st, p);
    let key = || key.ok_or_else(|| key_missing(p));
    let latest = day >= invoices::today();
    let req = match p.id {
        VAT => st.outbound(
            Method::GET,
            &format!("{base}/umbraco/Surface/Exchange/GetExchangeRateAllCurrencyDate?dateTime={day}"),
        )?,
        "ecb" => st.outbound(
            Method::GET,
            &format!(
                "{base}/service/data/EXR/D..EUR.SP00.A?startPeriod={}&endPeriod={day}&format=csvdata&detail=dataonly",
                day - time::Duration::days(p.span)
            ),
        )?,
        "openexchangerates" => st
            .outbound(Method::GET, &format!("{base}/api/historical/{day}.json"))?
            .header(header::AUTHORIZATION, format!("Token {}", key()?)),
        // The free plan has `latest` only; `history` needs a paid one (its answer says so).
        "exchangerate_api" if latest => st.outbound(Method::GET, &format!("{base}/v6/{}/latest/USD", key()?))?,
        "exchangerate_api" => st.outbound(
            Method::GET,
            &format!("{base}/v6/{}/history/USD/{}/{}/{}", key()?, day.year(), u8::from(day.month()), day.day()),
        )?,
        "fixer" => {
            st.outbound(Method::GET, with_query(&format!("{base}/api/{day}"), &[("access_key", key()?)])?.as_str())?
        }
        "currencylayer" => st.outbound(
            Method::GET,
            with_query(&format!("{base}/historical"), &[("access_key", key()?), ("date", &day.to_string())])?.as_str(),
        )?,
        _ => return Err(AppError::internal("unknown exchange-rate provider")),
    };
    // Never log the error itself: its URL can hold the key.
    let res = req.timeout(TIMEOUT).send().await.map_err(|_| unavailable(p))?;
    let status = res.status();
    let body = crate::body_capped(res, MAX_BODY).await.ok_or_else(|| unavailable(p))?;
    match parse(p, day, status, &body) {
        Parsed::Days(days) => Ok(days),
        Parsed::KeyRejected => Err(key_rejected(p)),
        Parsed::Refused(why) => Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "fx_provider_refused",
            format!("{} refused the request: {why}", p.name),
        )),
        Parsed::Unreadable => {
            tracing::warn!(provider = p.id, %status, "exchange-rate answer not readable");
            Err(unavailable(p))
        }
    }
}

/// Stores what a provider published (only well-formed rows, at most `MAX_ROWS`).
async fn store(st: &AppState, slot: &str, days: &[(Date, Rates)]) -> AppResult<()> {
    let (mut dates, mut bases, mut currencies, mut rates) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (day, list) in days {
        for (b, c, r) in list.iter().filter(|(b, c, _)| is_code(b) && is_code(c) && b != c).take(MAX_ROWS) {
            dates.push(*day);
            bases.push(b.clone());
            currencies.push(c.clone());
            rates.push(r.to_string());
        }
    }
    sqlx::query(
        "INSERT INTO fx_rates (provider, date, base, currency, rate) \
         SELECT $1, * FROM UNNEST($2::date[], $3::text[], $4::text[], $5::text[]::numeric[]) \
         ON CONFLICT (provider, date, base, currency) DO UPDATE SET rate = EXCLUDED.rate, fetched_at = now()",
    )
    .bind(slot)
    .bind(&dates)
    .bind(&bases)
    .bind(&currencies)
    .bind(&rates)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// The cache row's provider: a keyed one's rates are the company's own.
fn slot(p: &Provider, ctx: &CompanyCtx) -> String {
    if p.keyed { format!("{}:{}", p.id, ctx.id) } else { p.id.to_string() }
}

async fn day_rates(st: &AppState, slot: &str, day: Date) -> AppResult<Option<Rates>> {
    let rows = sqlx::query("SELECT base, currency, rate::text AS rate FROM fx_rates WHERE provider = $1 AND date = $2")
        .bind(slot)
        .bind(day)
        .fetch_all(&st.db)
        .await?;
    let rates: Rates = rows
        .iter()
        .filter_map(|r| Some((r.get("base"), r.get("currency"), Decimal::from_str(r.get("rate")).ok()?)))
        .collect();
    Ok(Some(rates).filter(|r| !r.is_empty()))
}

/// A rate for a day: what the forms pre-fill and documents record.
#[derive(Serialize, Clone, Debug)]
pub struct Quote {
    pub provider: &'static str,
    pub name: &'static str,
    pub short: &'static str,
    pub currency: String,
    /// AED for one unit of `currency`.
    pub rate: Decimal,
    /// The publication the rate comes from: the asked day, or the latest one before it.
    pub rate_date: String,
    /// The day asked for.
    pub date: String,
    /// The Central Bank of the UAE's rate, the one VAT law requires.
    pub vat: bool,
}

/// Where a document's rate came from, recorded on it for the audit trail.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Source {
    pub provider: String,
    /// The provider's publication day.
    pub date: String,
}

impl Quote {
    pub fn source(&self) -> Source {
        Source { provider: self.provider.into(), date: self.rate_date.clone() }
    }
}

/// How one lookup reaches a provider.
struct Ask<'a> {
    p: &'static Provider,
    key: Option<&'a str>,
    /// The cache row's provider: the provider's id, plus the company for a keyed one.
    slot: String,
    /// Counts provider calls against this company's hourly allowance.
    company: Option<Uuid>,
    /// Asks the provider about the asked day even if it is cached (the settings test).
    fresh: bool,
    /// An earlier day's rate only when every later day was answered with "nothing published": the rate of a tax
    /// document (Decree-Law Art. 69) or a payment is never an older one because the provider was down.
    strict: bool,
}

/// The rate of `currency` on `date`: from the cache, else from the provider; a day without a publication
/// takes the latest one before it, up to a week back. After a provider error only the cache is read (`strict`: the
/// error is the answer).
async fn find(st: &AppState, ask: &Ask<'_>, currency: &str, date: Date) -> AppResult<Quote> {
    let p = ask.p;
    let endpoint = format!("{}@{}", ask.slot, base_url(st, p));
    let oldest = date - time::Duration::days(WINDOW_DAYS);
    let (mut day, mut fresh, mut failed) = (date, ask.fresh, None);
    loop {
        if !fresh && let Some(rates) = day_rates(st, &ask.slot, day).await? {
            let rate = aed_per(&rates, currency).ok_or_else(|| {
                AppError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "fx_currency_unsupported",
                    format!("{} publishes no rate for {currency}", p.name),
                )
            })?;
            return Ok(Quote {
                provider: p.id,
                name: p.name,
                short: p.short,
                currency: currency.into(),
                rate,
                rate_date: day.to_string(),
                date: date.to_string(),
                vat: p.id == VAT,
            });
        }
        let said = checked(&endpoint, day).filter(|_| !fresh);
        if said == Some(Asked::Failed) {
            failed.get_or_insert_with(|| unavailable(p));
        }
        if failed.is_none() && said.is_none() {
            let probe = std::mem::take(&mut fresh);
            if let Some(c) = ask.company {
                st.guard.hit(&format!("fx:{c}"), FETCHES_PER_HOUR, 3600).await?;
            }
            match fetch(st, p, ask.key, day).await {
                Ok(days) => {
                    store(st, &ask.slot, &days).await?;
                    // Days of the answered range without rates (stored ones) are not asked again for a while; this also
                    // ends the loop when an answer held nothing storable.
                    let mut d = day;
                    while d >= day - time::Duration::days(p.span) {
                        if !days
                            .iter()
                            .any(|(x, r)| *x == d && r.iter().any(|(b, c, _)| is_code(b) && is_code(c) && b != c))
                        {
                            mark(&endpoint, d, Asked::Empty, EMPTY_TTL);
                        }
                        d = d.previous_day().unwrap_or(d);
                    }
                    continue; // read what was stored
                }
                Err(e) if probe => return Err(e), // the settings test: an older cached day proves nothing
                Err(e) => {
                    if !p.keyed {
                        mark(&endpoint, day, Asked::Failed, FAILED_TTL);
                    }
                    failed = Some(e);
                }
            }
        }
        if day <= oldest || (ask.strict && failed.is_some()) {
            break;
        }
        day = day.previous_day().unwrap_or(oldest);
    }
    Err(failed.unwrap_or_else(|| {
        AppError::new(
            StatusCode::NOT_FOUND,
            "fx_not_published",
            format!("{} published no rate in the week up to {date}", p.name),
        )
    }))
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// `companies.fx_enc`: the provider for conversions outside VAT and its API key.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Settings {
    provider: String,
    api_key: Option<String>,
}

async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Settings>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT fx_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, AAD, ctx.id, &d)).transpose()
}

/// The provider a conversion uses, its key and whether the company chose it (else the server's default).
async fn effective(st: &AppState, ctx: &CompanyCtx) -> AppResult<(&'static Provider, Option<String>, bool)> {
    let own = load(st, ctx).await?.and_then(|s| provider(&s.provider).map(|p| (p, s.api_key)));
    Ok(match own {
        Some((p, key)) => (p, key.or_else(|| st.cfg.fx.key_for(p)), true),
        None => {
            let p = st.cfg.fx.default_provider();
            (p, st.cfg.fx.key_for(p), false)
        }
    })
}

/// What money held in `currency` is worth on `date`, for a figure shown: the latest rate at hand, `None` without any.
pub(crate) async fn settlement_rate(st: &AppState, ctx: &CompanyCtx, currency: &str, date: Date) -> Option<Decimal> {
    if currency == "AED" {
        return None;
    }
    lookup(st, ctx, false, currency, date).await.ok().map(|q| q.rate)
}

/// The rate a payment in `currency` on `date` is recorded with, and the day it still lacks one for.
/// IAS 21.21–22, 28: use the settlement day's quote for cash and keep the original VAT conversion. With no quote the
/// ledger falls back to the rate on the document: for good when none is published, until [`fill_missing`] finds it
/// when the provider did not answer.
pub(crate) async fn payment_rate(
    st: &AppState,
    ctx: &CompanyCtx,
    currency: &str,
    date: Date,
) -> (Option<Decimal>, Option<String>) {
    if currency == "AED" {
        return (None, None);
    }
    match quote(st, ctx, false, true, currency, date).await {
        Ok(q) => (Some(q.rate), None),
        Err(AppError::Api { code: "fx_not_published" | "fx_currency_unsupported" | "residency_blocked", .. }) => {
            (None, None)
        }
        Err(_) => (None, Some(date.to_string())),
    }
}

/// Days a run of [`fill_missing`] asks the provider about in vain before it goes on with the rates at hand.
const UNANSWERED_DAYS: u32 = 3;

/// Gives the payments recorded while the rates did not answer (`rate_missing`) the rate of their day once they do
/// (docs/FX-RATES.md "Exchange differences"). A payment in a closed period stays as it was closed, and a rate given
/// meanwhile stays. A day the provider says nothing about keeps no other waiting. Returns how many it settled.
pub(crate) async fn fill_missing(st: &AppState, ctx: &CompanyCtx) -> AppResult<usize> {
    // Reads every document: at most every ten minutes, however often the app is opened.
    if ctx.role < Role::Accountant || st.guard.hit(&format!("fx-fill:{}", ctx.id), 1, 600).await.is_err() {
        return Ok(0);
    }
    let sales = invoices::load_all(st, ctx).await?;
    let bills = crate::expenses::load_range(st, ctx, None, None).await?;
    // What waits: the payment's id and date, its currency and the day whose rate is missing.
    let mut waits: Vec<(Uuid, Date, String, Date)> = Vec::new();
    let mut note = |id, currency: &str, rate: Option<Decimal>, date: Option<&str>, missing: Option<&str>| {
        if let (None, Some(on), Some(day)) = (rate, date.and_then(parse_date), missing.and_then(parse_date)) {
            waits.push((id, on, currency.to_string(), day));
        }
    };
    for s in &sales {
        let currency = &s.doc.input.currency;
        for p in &s.doc.payments {
            note(p.id, currency, p.rate, Some(&p.date), p.rate_missing.as_deref());
        }
        for r in &s.doc.online_refunds {
            note(r.id, currency, r.rate, r.date.as_deref(), r.rate_missing.as_deref());
        }
    }
    for e in &bills {
        for p in e.data.paid() {
            note(p.id, &e.data.currency, p.rate, Some(&p.date), p.rate_missing.as_deref());
        }
    }
    let mut waiting: BTreeMap<Uuid, (String, Date)> = BTreeMap::new();
    for (id, on, currency, day) in waits {
        if crate::filings::ensure_unlocked(&st.db, ctx.id, on).await.is_ok() {
            waiting.insert(id, (currency, day));
        }
    }
    // Each day once, from another one at every run: days refused for good do not keep the others from being asked about.
    let mut days: Vec<(String, Date)> = waiting.values().cloned().collect();
    days.sort();
    days.dedup();
    if days.is_empty() {
        return Ok(0);
    }
    let from = u32::from_be_bytes(crate::crypto::random_bytes::<4>()) as usize % days.len();
    days.rotate_left(from);
    let slot = effective(st, ctx).await.map(|(p, ..)| slot(p, ctx))?;
    let (mut rates, mut unanswered) = (BTreeMap::new(), 0);
    for (currency, day) in days {
        let rate = if unanswered < UNANSWERED_DAYS {
            let (rate, missing) = payment_rate(st, ctx, &currency, day).await;
            unanswered += u32::from(missing.is_some());
            missing.is_none().then_some(rate)
        } else {
            day_rates(st, &slot, day).await?.and_then(|r| aed_per(&r, &currency)).map(Some)
        };
        if let Some(rate) = rate {
            rates.insert((currency, day), rate);
        }
    }
    // The rate to record for payment `id` of a document at `fx` (`None`: the document's own), once its day has one.
    let found = |id: Uuid, fx: Decimal| Some(rates.get(waiting.get(&id)?)?.filter(|r| *r != fx));

    let mut filled = 0;
    for mut s in sales {
        let (fx, mut n) = (s.doc.fx(), 0);
        let mut received = Vec::new();
        for p in &mut s.doc.payments {
            if let Some(rate) = found(p.id, fx) {
                (p.rate, p.rate_missing, n) = (rate, None, n + 1);
                // Money through an online provider is no movement of the AML records, nor is a credit applied.
                received.extend((!p.online && p.applied_with.is_none()).then_some(p.id));
            }
        }
        for r in &mut s.doc.online_refunds {
            if let Some(rate) = found(r.id, fx) {
                (r.rate, r.rate_missing, n) = (rate, None, n + 1);
            }
        }
        if n == 0 {
            continue;
        }
        // Only over the version read, as any payment is recorded: a change meanwhile leaves it to the next run.
        let details = json!({ "invoice_id": s.id, "count": n });
        let change = async {
            let mut tx = ctx.begin(&st.db).await?;
            invoices::save_in(&mut tx, ctx, &mut [&mut s]).await?;
            ctx.audit_tx(&mut tx, "invoice.payment_rate_filled", details).await?;
            // What it brought in AED, for the thresholds too.
            for p in s.doc.payments.iter().filter(|p| received.contains(&p.id)) {
                crate::aml::after_save(&mut tx, ctx, &invoices::payment_movement(&s.doc, p)).await?;
            }
            tx.commit().await?;
            invoices::touch_portals(st, ctx, &[&mut s]).await;
            Ok::<_, AppError>(())
        };
        match change.await {
            Ok(()) => filled += n,
            Err(e) => tracing::warn!("exchange rate of invoice {} not filled: {e:?}", s.id),
        }
    }
    for e in bills {
        let fx = e.data.fx();
        let rates: BTreeMap<Uuid, Option<Decimal>> =
            e.data.paid().iter().filter_map(|p| Some((p.id, found(p.id, fx)?))).collect();
        if rates.is_empty() {
            continue;
        }
        let change = async {
            let mut tx = ctx.begin(&st.db).await?;
            crate::expenses::change_payments(st, &mut tx, ctx, e.id, false, |now, list| {
                let same = now.data.fx() == fx; // the bill's own rate changed meanwhile: the next run compares anew
                for p in list.iter_mut().filter(|p| same && p.rate.is_none() && p.rate_missing.is_some()) {
                    if let Some(rate) = rates.get(&p.id) {
                        (p.rate, p.rate_missing) = (*rate, None);
                    }
                }
                Ok(())
            })
            .await?;
            let details = json!({ "expense_id": e.id, "count": rates.len() });
            ctx.audit_tx(&mut tx, "expense.payment_rate_filled", details).await?;
            tx.commit().await?;
            Ok::<_, AppError>(())
        };
        match change.await {
            Ok(()) => filled += rates.len(),
            Err(err) => tracing::warn!("exchange rate of purchase {} not filled: {err:?}", e.id),
        }
    }
    Ok(filled)
}

/// Has the Central Bank's rates of `days` in the cache before a transaction that converts at them opens: nothing is
/// fetched while its locks are held (a day that fails now is not asked again for a while either).
pub(crate) async fn warm(st: &AppState, ctx: &CompanyCtx, currency: &str, days: impl IntoIterator<Item = Date>) {
    if currency != "AED" && is_code(currency) {
        for day in days {
            let _ = lookup(st, ctx, true, currency, day).await;
        }
    }
}

/// The rate for a conversion: VAT ones (`vat`) at the Central Bank's, the rest at the company's provider.
pub async fn lookup(st: &AppState, ctx: &CompanyCtx, vat: bool, currency: &str, date: Date) -> AppResult<Quote> {
    quote(st, ctx, vat, vat, currency, date).await
}

pub(crate) async fn quote(
    st: &AppState,
    ctx: &CompanyCtx,
    vat: bool,
    strict: bool,
    currency: &str,
    date: Date,
) -> AppResult<Quote> {
    let (p, key) = if vat { (&PROVIDERS[0], None) } else { effective(st, ctx).await.map(|(p, k, _)| (p, k))? };
    if p.keyed && key.is_none() {
        return Err(key_missing(p));
    }
    let slot = slot(p, ctx);
    // Nothing is published ahead: a future day takes today's (or the latest) rate.
    let date = date.min(invoices::today());
    find(st, &Ask { p, key: key.as_deref(), slot, company: Some(ctx.id), fresh: false, strict }, currency, date).await
}

/// A tax document in another currency without a rate takes the Central Bank's for its date of supply
/// (Decree-Law Art. 69); a rate given is kept. Returns where the rate came from: `None` when it was typed (or
/// could not be fetched, and validation then asks for it).
pub async fn vat_rate(
    st: &AppState,
    ctx: &CompanyCtx,
    currency: &str,
    date: &str,
    rate: &mut Option<Decimal>,
) -> AppResult<Option<Source>> {
    let Some(day) = parse_date(date).filter(|_| currency != "AED" && is_code(currency)) else { return Ok(None) };
    if rate.is_none() {
        return Ok(match lookup(st, ctx, true, currency, day).await {
            Ok(q) => {
                *rate = Some(q.rate);
                Some(q.source())
            }
            Err(e) => {
                tracing::debug!("no Central Bank rate for a {currency} document: {e:?}");
                None
            }
        });
    }
    source(st, VAT, currency, day, *rate).await
}

/// Where a rate came from: the latest publication of `provider` in the week up to `day` with exactly this
/// rate. Reads the cache only (nothing is fetched while saving); `None` for a rate typed by hand.
pub async fn source(
    st: &AppState,
    provider_id: &str,
    currency: &str,
    day: Date,
    rate: Option<Decimal>,
) -> AppResult<Option<Source>> {
    let Some(rate) = rate else { return Ok(None) };
    let day = day.min(invoices::today()); // as `lookup`: a future day's rate is today's (or the latest)
    let rows = sqlx::query(
        "SELECT date, base, currency, rate::text AS rate FROM fx_rates \
         WHERE provider = $1 AND date BETWEEN $2 AND $3 AND (base = $4 OR currency IN ($4, 'AED', 'USD'))",
    )
    .bind(provider_id)
    .bind(day - time::Duration::days(WINDOW_DAYS))
    .bind(day)
    .bind(currency)
    .fetch_all(&st.db)
    .await?;
    let mut days: BTreeMap<Date, Rates> = BTreeMap::new();
    for r in &rows {
        if let Ok(v) = Decimal::from_str(r.get("rate")) {
            days.entry(r.get("date")).or_default().push((r.get("base"), r.get("currency"), v));
        }
    }
    Ok(days
        .iter()
        .rev()
        .find(|(_, rates)| aed_per(rates, currency) == Some(rate.normalize()))
        .map(|(d, _)| Source { provider: provider_id.into(), date: d.to_string() }))
}

/// Hourly (housekeeping): today's rates of the keyless providers, once published. Failures wait for the
/// next round; forms fetch on demand anyway.
pub async fn refresh(st: &AppState) {
    for p in PROVIDERS.iter().filter(|p| !p.keyed) {
        let ask = Ask { p, key: None, slot: p.id.into(), company: None, fresh: false, strict: false };
        if let Err(e) = find(st, &ask, "USD", invoices::today()).await {
            tracing::debug!(provider = p.id, "exchange-rate refresh failed: {e:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/ledger/fx-revaluations", get(list_runs).post(create_run))
        .route("/api/companies/{cid}/ledger/fx-revaluations/{id}", axum::routing::delete(delete_run))
        .route("/api/companies/{cid}/ledger/reports/fx", get(fx_report))
        .route("/api/companies/{cid}/fx", get(get_rate))
        .route("/api/companies/{cid}/fx-settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/fx-settings/test", post(test_settings))
}

#[derive(Deserialize)]
struct RateQuery {
    currency: String,
    date: Option<String>,
    /// `vat` (the default: the Central Bank's) or `books` (the company's provider).
    purpose: Option<String>,
}

fn rate_input(currency: &str, date: Option<&str>, purpose: Option<&str>) -> AppResult<(String, Date, bool)> {
    let mut e = Errors::default();
    let currency = currency.trim().to_ascii_uppercase();
    if !is_code(&currency) {
        e.add("currency", "invalid");
    }
    let date = match date.map(str::trim).filter(|d| !d.is_empty()) {
        None => Some(invoices::today()),
        Some(d) => parse_date(d).or_else(|| {
            e.add("date", "invalid_date");
            None
        }),
    };
    let vat = match purpose.unwrap_or("vat") {
        "vat" => true,
        "books" => false,
        _ => {
            e.add("purpose", "invalid");
            true
        }
    };
    e.finish()?;
    Ok((currency, date.unwrap_or_else(invoices::today), vat))
}

async fn get_rate(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<RateQuery>) -> AppResult<Json<Quote>> {
    ctx.require(Role::Viewer)?;
    let (currency, date, vat) = rate_input(&q.currency, q.date.as_deref(), q.purpose.as_deref())?;
    Ok(Json(lookup(&st, &ctx, vat, &currency, date).await?))
}

async fn settings_out(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let (p, key, own) = effective(st, ctx).await?;
    let has_own_key = load(st, ctx).await?.is_some_and(|s| s.api_key.is_some());
    let providers: Vec<Value> = PROVIDERS
        .iter()
        .map(|x| {
            json!({ "id": x.id, "name": x.name, "short": x.short, "keyed": x.keyed, "vat": x.id == VAT,
                    "server_key": st.cfg.fx.key_for(x).is_some(),
                    "allowed": st.cfg.fx.url.is_some() || st.cfg.url_allowed(x.url) })
        })
        .collect();
    Ok(json!({ "provider": p.id, "own": own, "has_api_key": has_own_key, "ready": !p.keyed || key.is_some(),
               "default": st.cfg.fx.default_provider().id, "vat_provider": VAT, "providers": providers }))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(settings_out(&st, &ctx).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    provider: String,
    /// Write-only: kept when left out (same provider), replaced when given.
    api_key: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let current = load(&st, &ctx).await?.unwrap_or_default();
    let mut e = Errors::default();
    let p = provider(&req.provider);
    match p {
        None => e.add("provider", "invalid"),
        Some(p) if st.cfg.fx.url.is_none() && !st.cfg.url_allowed(p.url) => e.add("provider", "residency_blocked"),
        _ => {}
    }
    let key = req.api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    if let Some(k) = &key
        && !(8..=200).contains(&k.len()) | !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        e.add("api_key", "invalid");
    }
    // A key belongs to its provider: another provider needs its own (or the server's).
    let kept = current.api_key.filter(|_| current.provider == req.provider);
    if let Some(p) = p
        && p.keyed
        && key.is_none()
        && kept.is_none()
        && st.cfg.fx.key_for(p).is_none()
    {
        e.add("api_key", "required");
    }
    e.finish()?;
    let p = p.expect("validated");
    let api_key = if p.keyed { key.clone().or(kept) } else { None };
    // A new key is tried before it is kept: today's rates, straight from the provider.
    if let Some(k) = &key
        && p.keyed
    {
        let ask = Ask { p, key: Some(k), slot: slot(p, &ctx), company: Some(ctx.id), fresh: true, strict: false };
        find(&st, &ask, "USD", invoices::today()).await?;
    }
    let settings = Settings { provider: p.id.into(), api_key };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET fx_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, AAD, ctx.id, &settings))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "fx.settings_updated", json!({ "provider": p.id, "new_key": key.is_some() })).await;
    Ok(Json(settings_out(&st, &ctx).await?))
}

/// Asks the company's provider for today's dollar rate, past the cache: the key and the connection work.
async fn test_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Quote>> {
    ctx.require(Role::Admin)?;
    let (p, key, _) = effective(&st, &ctx).await?;
    if p.keyed && key.is_none() {
        return Err(key_missing(p));
    }
    let ask = Ask { p, key: key.as_deref(), slot: slot(p, &ctx), company: Some(ctx.id), fresh: true, strict: false };
    Ok(Json(find(&st, &ask, "USD", invoices::today()).await?))
}

// ---------------------------------------------------------------------------
// Revaluation runs (docs/FX-RATES.md "Revaluation")
// ---------------------------------------------------------------------------

/// A revaluation run's sealed part: the closing rate of each currency revalued (AED per unit), where each came from
/// (`None`: typed), and who made it.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct RunData {
    /// Older runs keep their original carrying basis, including in filed periods.
    pub posted_bank: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub complete_bank: bool,
    /// Include direct supplier payments only in runs saved with this rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bill_bank: bool,
    /// Include goods received and not billed only in runs saved with this rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receipts: bool,
    /// Include cheques marked cleared by hand only in runs saved with this rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cheques: bool,
    /// Include money moved to a bank account before its own line is entered, and payments on it of documents in another
    /// currency, only in runs saved with this rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
    pub rates: BTreeMap<String, Decimal>,
    pub sources: BTreeMap<String, Option<Source>>,
    pub by: Option<Uuid>,
}

/// A revaluation run (IAS 21.23): on `date` the foreign-currency balances the books hold are restated at its rates,
/// reversed the next day (`ledger::revaluation_postings`).
#[derive(Clone, Debug)]
pub struct Run {
    pub id: Uuid,
    pub date: Date,
    pub data: RunData,
}

pub async fn runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Run>> {
    let rows = sqlx::query("SELECT id, date, data FROM fx_revaluations WHERE company_id = $1 ORDER BY date")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(Run {
                id,
                date: r.get("date"),
                data: open_doc(&ctx.dek, "fx_revaluations", id, r.get::<Vec<u8>, _>("data").as_slice())?,
            })
        })
        .collect()
}

fn run_json(r: &Run, books: &crate::ledger::Books) -> Value {
    json!({ "id": r.id, "date": r.date.to_string(), "rates": r.data.rates, "sources": r.data.sources,
            "effect": books.revaluation_effect(r.id, r.date) })
}

async fn list_runs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let books = Box::pin(crate::ledger::Books::load(&st, &ctx)).await?;
    Ok(Json(json!(runs(&st, &ctx).await?.iter().rev().map(|r| run_json(r, &books)).collect::<Vec<_>>())))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RunIn {
    date: String,
    /// Closing rates typed by the member (AED per unit); the Central Bank's for the others.
    rates: BTreeMap<String, Decimal>,
}

/// Revalues the foreign-currency balances the books hold at the end of `date` (accountant). Each currency's rate is the
/// one given, else the Central Bank of the UAE's for that day (`422 rates.<CUR>: required` when it cannot be had).
/// `409 period_locked` when the date or the next (its reversal) is closed; one run a day (`409 conflict`).
async fn create_run(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<RunIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let date = parse_date(&req.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    if date > invoices::today() {
        return Err(AppError::field("date", "out_of_range"));
    }
    let mut e = Errors::default();
    for (c, r) in &req.rates {
        if !is_code(c) {
            e.add(format!("rates.{c}"), "invalid");
        } else {
            e.decimal(&format!("rates.{c}"), *r, Decimal::new(1, 6), Decimal::from(100_000), 6);
        }
    }
    e.finish()?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, [date, date.next_day().unwrap_or(date)]).await?;
    let custom = crate::ledger::settings(&st, &ctx).await?.accounts;
    crate::ledger::role_code_for(&custom, crate::ledger::acct::FX_UNREALISED)?;
    let books = Box::pin(crate::ledger::Books::load_for_revaluation(&st, &ctx)).await?;
    let mut data = RunData {
        posted_bank: true,
        complete_bank: true,
        bill_bank: true,
        receipts: true,
        cheques: true,
        moved: true,
        by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    let mut e = Errors::default();
    for currency in books.foreign_currencies(date) {
        let given = req.rates.get(&currency).copied();
        let (rate, source) = match given {
            Some(r) => (Some(r), None),
            None => match lookup(&st, &ctx, true, &currency, date).await {
                Ok(q) => (Some(q.rate), Some(q.source())),
                Err(_) => (None, None),
            },
        };
        match rate {
            Some(r) => {
                data.rates.insert(currency.clone(), r);
                data.sources.insert(currency, source);
            }
            None => e.add(format!("rates.{currency}"), "required"),
        }
    }
    e.finish()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let inserted = sqlx::query(
        "INSERT INTO fx_revaluations (id, company_id, date, data) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(date)
    .bind(seal_doc(&ctx.dek, "fx_revaluations", id, &data))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(AppError::conflict("conflict", "This day is revalued already: undo that run first"));
    }
    ctx.audit_tx(&mut tx, "ledger.fx_revalued", json!({ "run_id": id, "date": date.to_string() })).await?;
    tx.commit().await?;
    let books = Box::pin(crate::ledger::Books::load(&st, &ctx)).await?;
    let run = Run { id, date, data };
    Ok((StatusCode::CREATED, Json(run_json(&run, &books))).into_response())
}

/// Undoes a run: its entry and reversal leave the books (`409 period_locked` when either is in a closed period).
async fn delete_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    axum::extract::Path((_, id)): axum::extract::Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let date: Date = sqlx::query_scalar("SELECT date FROM fx_revaluations WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, [date, date.next_day().unwrap_or(date)]).await?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("DELETE FROM fx_revaluations WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "ledger.fx_revaluation_undone", json!({ "run_id": id, "date": date.to_string() })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FxReportQuery {
    basis: Option<crate::ledger::Basis>,
    from: Option<String>,
    to: Option<String>,
}

/// Exchange differences per currency in `[from, to]` (default: this year to today): realised and unrealised, each
/// with the documents and runs behind it.
async fn fx_report(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<FxReportQuery>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Viewer)?;
    let date = |f: &'static str, v: &Option<String>| match v.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => parse_date(v).map(Some).ok_or_else(|| AppError::field(f, "invalid_date")),
        None => Ok(None),
    };
    let to = date("to", &q.to)?.unwrap_or_else(invoices::today);
    let from = date("from", &q.from)?.unwrap_or_else(|| Date::from_ordinal_date(to.year(), 1).unwrap_or(to));
    let books = Box::pin(crate::ledger::Books::load(&st, &ctx)).await?;
    let basis = match q.basis {
        Some(b) => b,
        None => crate::ledger::settings(&st, &ctx).await?.basis,
    };
    let claims = crate::claims::fx_parts(&st, &ctx, &books).await?;
    Ok(Json(books.fx_report(from, to, basis, &claims)))
}

// ---------------------------------------------------------------------------
// Agent / MCP
// ---------------------------------------------------------------------------

pub const TOOLS: &[Tool] = &[Tool {
    name: "get_exchange_rate",
    description: "AED per unit of a currency on a date. purpose \"vat\" (default) is the Central Bank of the UAE's rate, the one VAT law requires on tax documents (Decree-Law 8/2017 Art. 69); \"books\" is the company's chosen provider (bank accounts, projects, reports). A weekend or holiday takes the latest earlier publication; rate_date says which.",
    access: Access::Read,
    min_role: Role::Viewer,
    schema: || {
        json!({ "type": "object", "required": ["currency"], "properties": {
            "currency": { "type": "string", "description": "ISO 4217, e.g. USD" },
            "date": { "type": "string", "description": "YYYY-MM-DD (default: today)" },
            "purpose": { "type": "string", "enum": ["vat", "books"] }
        } })
    },
}];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    if !TOOLS.iter().any(|t| t.name == name) {
        return None;
    }
    let result: AppResult<ToolOutput> = async {
        let (currency, date, vat) = rate_input(
            input["currency"].as_str().unwrap_or_default(),
            input["date"].as_str(),
            input["purpose"].as_str(),
        )?;
        Ok((json!(lookup(st, ctx, vat, &currency, date).await?), None))
    }
    .await;
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn day(s: &str) -> Date {
        parse_date(s).unwrap()
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fx").join(name))
            .unwrap()
    }

    fn days(p: &str, asked: &str, status: u16, body: &str) -> Vec<(Date, Rates)> {
        match parse(provider(p).unwrap(), day(asked), StatusCode::from_u16(status).unwrap(), body.as_bytes()) {
            Parsed::Days(d) => d,
            _ => panic!("{p}: not rates"),
        }
    }

    #[test]
    fn cbuae_page_gives_the_published_rates_as_published() {
        let (date, rates) = parse_cbuae(&fixture("cbuae-2026-12-10.html")).unwrap().unwrap();
        assert_eq!(date, day("2026-12-10"));
        assert_eq!(rates.len(), 76, "every listed currency but the offshore yuan");
        assert_eq!(aed_per(&rates, "USD"), Some(d("3.6725")));
        assert_eq!((aed_per(&rates, "EUR"), aed_per(&rates, "GBP")), (Some(d("3.976719")), Some(d("4.770757"))));
        assert_eq!(
            (aed_per(&rates, "LBP"), aed_per(&rates, "IRR")),
            (Some(d("0.000041")), Some(d("0.000002"))),
            "4.1E-05, 2E-06"
        );
        assert_eq!(aed_per(&rates, "AED"), Some(Decimal::ONE));
        assert_eq!(aed_per(&rates, "XAU"), None);
        // A day without a publication: no date, no rows.
        assert_eq!(parse_cbuae(&fixture("cbuae-no-data.html")), Ok(None));
        // Another page entirely.
        assert_eq!(parse_cbuae("<html>Just a moment...</html>"), Err(()));
        assert!(matches!(
            parse(provider(VAT).unwrap(), day("2026-12-10"), StatusCode::FORBIDDEN, b""),
            Parsed::Unreadable
        ));
    }

    #[test]
    fn ecb_rates_cross_to_aed_through_the_dollar_peg() {
        let all = days("ecb", "2026-12-11", 200, &fixture("ecb.csv"));
        assert_eq!(all.len(), 8, "working days only");
        let (date, rates) = all.last().unwrap();
        assert_eq!(*date, day("2026-12-11"));
        let usd = rates.iter().find(|r| r.1 == "USD").unwrap().2;
        let gbp = rates.iter().find(|r| r.1 == "GBP").unwrap().2;
        assert_eq!(aed_per(rates, "USD"), Some(PEG), "the peg itself");
        assert_eq!(aed_per(rates, "EUR"), Some((usd * PEG).round_dp(6).normalize()));
        assert_eq!(aed_per(rates, "GBP"), Some((usd * PEG / gbp).round_dp(6).normalize()));
        assert!(days("ecb", "2026-12-06", 200, "").is_empty(), "a weekend-only range");
        assert!(days("ecb", "2026-12-06", 404, "{}").is_empty());
    }

    #[test]
    fn keyed_services_parse_their_documented_answers_and_errors() {
        let oxr = days("openexchangerates", "2026-12-04", 200, &fixture("openexchangerates.json"));
        assert_eq!(oxr[0].0, day("2026-12-04"));
        assert_eq!(aed_per(&oxr[0].1, "USD"), Some(d("3.6725")));
        assert_eq!(aed_per(&oxr[0].1, "GBP"), Some(d("4.755455")), "3.6725 / 0.772271");
        assert!(
            days("openexchangerates", "1990-01-01", 400, &fixture("openexchangerates-not-available-400.json"))
                .is_empty()
        );
        let p = |id: &str, status: u16, body: &str| {
            parse(provider(id).unwrap(), day("2026-12-04"), StatusCode::from_u16(status).unwrap(), body.as_bytes())
        };
        assert!(matches!(
            p("openexchangerates", 401, &fixture("openexchangerates-invalid-key-401.json")),
            Parsed::KeyRejected
        ));
        assert!(
            matches!(p("openexchangerates", 403, r#"{"error":true,"status":403,"message":"not_allowed","description":"Changing base is not allowed"}"#), Parsed::Refused(r) if r.contains("base"))
        );

        let era = days("exchangerate_api", "2026-12-04", 200, &fixture("exchangerate-api.json"));
        assert_eq!((era[0].0, aed_per(&era[0].1, "EUR")), (day("2026-12-04"), Some(d("3.966668"))));
        let latest = r#"{"result":"success","time_last_update_unix":1797033752,"base_code":"USD","conversion_rates":{"AED":3.6725,"INR":92.573938}}"#;
        assert_eq!(days("exchangerate_api", "2026-12-12", 200, latest)[0].0, day("2026-12-12"));
        assert!(matches!(
            p("exchangerate_api", 403, &fixture("exchangerate-api-invalid-key-403.json")),
            Parsed::KeyRejected
        ));
        assert!(days("exchangerate_api", "2026-12-04", 404, &fixture("exchangerate-api-no-data.json")).is_empty());
        assert!(
            matches!(p("exchangerate_api", 403, r#"{"result":"error","error-type":"plan-upgrade-required"}"#), Parsed::Refused(r) if r == "plan-upgrade-required")
        );

        let fixer = days("fixer", "2026-12-04", 200, &fixture("fixer.json"));
        assert_eq!(aed_per(&fixer[0].1, "EUR"), Some(d("3.966667")), "AED per euro as published");
        assert_eq!(aed_per(&fixer[0].1, "USD"), Some(d("3.6725")), "3.966667 / 1.0801 = 3.6724998");
        assert!(matches!(p("fixer", 401, &fixture("fixer-invalid-key-401.json")), Parsed::KeyRejected));
        assert!(
            matches!(p("fixer", 200, r#"{"success":false,"error":{"code":105,"type":"base_currency_access_restricted"}}"#), Parsed::Refused(r) if r == "base_currency_access_restricted")
        );

        let cl = days("currencylayer", "2026-12-04", 200, &fixture("currencylayer.json"));
        assert!(cl[0].1.iter().all(|r| r.0 == "USD" && r.1.len() == 3), "the USD prefix is stripped");
        assert_eq!(aed_per(&cl[0].1, "INR"), Some(d("0.039498")));
        assert!(matches!(p("currencylayer", 200, "<html>maintenance</html>"), Parsed::Unreadable));
    }

    #[test]
    fn numbers_and_codes_are_checked() {
        assert_eq!(number("4.1E-05"), Some(d("0.000041")));
        assert_eq!(number("2E-06"), Some(d("0.000002")));
        assert_eq!((number("0"), number("-1"), number("abc"), number("1e40")), (None, None, None, None));
        assert!(is_code("USD") && !is_code("usd") && !is_code("USDT") && !is_code("U$D"));
        // An inverse quote (AED as the base) and a rate too small for 6 decimals.
        let inv: Rates = vec![("AED".into(), "USD".into(), d("0.272294"))];
        assert_eq!(aed_per(&inv, "USD"), Some(d("3.672501")));
        let tiny: Rates = vec![("USD".into(), "AED".into(), d("3.6725")), ("USD".into(), "VND".into(), d("26000000"))];
        assert_eq!(aed_per(&tiny, "VND"), None, "rounds to nothing at 6 decimals");
    }

    #[test]
    fn rate_queries_are_validated() {
        assert_eq!(rate_input(" usd ", Some("2026-12-06"), None).unwrap(), ("USD".into(), day("2026-12-06"), true));
        assert!(!rate_input("EUR", None, Some("books")).unwrap().2);
        assert!(rate_input("US", None, None).is_err());
        assert!(rate_input("USD", Some("06/12/2026"), None).is_err());
        assert!(rate_input("USD", None, Some("tax")).is_err());
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let c = FxConfig { provider: Some("fixer".into()), api_key: Some("supersecretkey123".into()), url: None };
        assert!(!format!("{c:?}").contains("supersecret"));
        assert_eq!(c.key_for(provider("fixer").unwrap()).as_deref(), Some("supersecretkey123"));
        assert_eq!(c.key_for(provider("openexchangerates").unwrap()), None, "only for its own provider");
    }
}
