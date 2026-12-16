//! Shared booking logic of Fiscenvo's sales-channel plugins (`plugins/shopify`, `plugins/amazon`,
//! `plugins/woocommerce`).
//!
//! A paid marketplace order becomes one **draft invoice** through the host's `write` operations
//! (`create_invoice_draft`, then `issue_invoice` only when the company opted in), exactly once: the
//! host remembers each creation independently of the plugin's order map. Each refund or cancellation of an invoiced
//! order becomes one **draft credit note** (`create_credit_note_draft`); one that cannot (the invoice
//! is still a draft, the refund cannot be placed on a VAT category) becomes a task (`create_task`).
//! The accounting is described in docs/plugins/shopify.md and docs/plugins/amazon.md.
//!
//! Everything that decides (amounts, VAT, dates, idempotency) is pure and tested natively; the host is
//! reached only through [`Host`], which tests replace with a fake.

use std::collections::BTreeMap;

use fiscenvo_plugin_sdk as fiscenvo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Storage key of the [`Book`].
const KEY: &str = "book";
/// Orders remembered; older ones are forgotten and never booked again (see [`Book::prune`]).
// shortcut: ~100 bytes an order in the plugin's 256 KiB storage; upgrade to a host lookup by the
// platform's order id if shops outgrow the retention window.
pub const MAX_ORDERS: usize = 1000;
/// Host writes per run, to stay well inside the 20-second limit of a call; the next run continues.
pub const MAX_WRITES: u32 = 60;

// ---------------------------------------------------------------------------
// Money, VAT and dates
// ---------------------------------------------------------------------------

/// Fils (1/100 AED) of a decimal amount as the platforms send it ("154.99", "10.0", "-3", 12.5).
/// More than two decimals that are not zero is refused: AED has two.
pub fn fils(v: &Value) -> Option<i64> {
    let text = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let (neg, digits) = text.strip_prefix('-').map_or((false, text.as_str()), |r| (true, r));
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !all_digits(int) || !all_digits(frac) || frac.bytes().skip(2).any(|b| b != b'0') {
        return None;
    }
    let cents: i64 = format!("{:0<2}", &frac[..frac.len().min(2)]).parse().ok()?;
    let v = int.parse::<i64>().ok()?.checked_mul(100)?.checked_add(cents)?;
    Some(if neg { -v } else { v })
}

/// "1234.50" from fils.
pub fn aed(f: i64) -> String {
    format!("{}{}.{:02}", if f < 0 { "-" } else { "" }, f.abs() / 100, f.abs() % 100)
}

/// a / b rounded half away from zero (the host's rounding), b > 0.
fn div_round(a: i128, b: i128) -> i128 {
    let q = (a.abs() + b / 2) / b;
    if a < 0 { -q } else { q }
}

/// Net amounts of standard-rated lines whose prices include 5% VAT. The host charges
/// round(5% × Σ net) on the whole document (docs: backend/src/calc.rs), so the VAT is taken once from
/// the total, round(Σ paid × 5 / 105), and the net shared out over the lines in proportion to what was
/// paid (largest remainder). The host then arrives back at Σ paid, or one fil above it when Σ paid
/// cannot be reached at all (one total in 21: no net N has N + round(N / 20) equal to it).
pub fn net_of_vat(paid: &[i64]) -> Vec<i64> {
    let total: i128 = paid.iter().map(|&p| i128::from(p)).sum();
    if total <= 0 {
        return paid.to_vec();
    }
    let net = total - div_round(total * 5, 105);
    let share = |p: i64| i128::from(p) * net;
    let mut nets: Vec<i128> = paid.iter().map(|&p| share(p) / total).collect();
    let mut by_remainder: Vec<usize> = (0..paid.len()).collect();
    by_remainder.sort_by_key(|&i| std::cmp::Reverse(share(paid[i]) % total));
    let left = net - nets.iter().sum::<i128>();
    for &i in by_remainder.iter().take(left as usize) {
        nets[i] += 1;
    }
    nets.into_iter().map(|n| n as i64).collect()
}

/// The unit price (4 decimals, as the host allows) that the host turns back into exactly `net` fils
/// for `qty` units (it rounds quantity × price to 2 decimals); `None` when no such price exists.
pub fn unit_price(net: i64, qty: u32) -> Option<String> {
    let q = i128::from(qty.max(1));
    let p = div_round(i128::from(net) * 100, q); // ten-thousandths of a dirham
    (div_round(q * p, 100) == i128::from(net)).then(|| format!("{}.{:04}", p / 10_000, p % 10_000))
}

/// Days since 1970-01-01 of a civil date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// Days of a `YYYY-MM-DD` date, or `None` when it is not a real date.
fn day_number(date: &str) -> Option<i64> {
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (date[..4].parse().ok()?, date[5..7].parse().ok()?, date[8..10].parse().ok()?);
    let n = days_from_civil(y, m, d);
    (civil_from_days(n) == (y, m, d)).then_some(n)
}

fn date_of(n: i64) -> String {
    let (y, m, d) = civil_from_days(n);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The date in Dubai (UTC+4, no daylight saving) of a platform timestamp in UTC
/// (`2026-12-31T21:00:00Z` → `2027-01-01`): the VAT period an order falls in.
pub fn dubai_date(ts: &str) -> Option<String> {
    let day = day_number(ts.get(..10)?)?;
    if !ts.ends_with('Z') {
        return Some(date_of(day)); // already local (an offset is given): its own date
    }
    let hour: i64 = ts.get(11..13)?.parse().ok()?;
    Some(date_of(if hour >= 20 { day + 1 } else { day }))
}

/// Midnight in Dubai of `YYYY-MM-DD`, in UTC (`2026-12-01` → `2026-11-30T20:00:00Z`).
pub fn dubai_midnight(date: &str) -> Option<String> {
    Some(format!("{}T20:00:00Z", date_of(day_number(date)? - 1)))
}

/// An HS code as the host keeps it (dots and spaces dropped, 4 to 12 digits).
pub fn hs_code(s: &str) -> Option<String> {
    let d: String = s.chars().filter(|c| !matches!(c, '.' | ' ')).collect();
    ((4..=12).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())).then_some(d)
}

// ---------------------------------------------------------------------------
// Orders and settings
// ---------------------------------------------------------------------------

/// One line of an order, as the buyer paid it.
#[derive(Clone, Debug, Default)]
pub struct Sale {
    pub description: String,
    pub quantity: u32,
    /// Fils paid for the whole line: after discounts, VAT included when it was charged.
    pub paid: i64,
    /// Physical goods (PINT AE needs an HS code), otherwise a service (delivery, digital).
    pub goods: bool,
    pub hs_code: Option<String>,
    /// The platform charged VAT on it.
    pub taxed: bool,
    /// A gift card: a voucher is not a supply until it is redeemed (out of scope).
    pub voucher: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Paid (or shipped): book it.
    Book,
    /// Remember it without booking (cancelled or refunded before it was booked, a test order).
    Skip,
    /// Not yet: look again when it changes.
    Wait,
    /// Cannot be booked automatically: one task for the user.
    Review(String),
}

/// A refund or cancellation of a booked order: one credit note each (`key` is unique within the order).
#[derive(Clone, Debug)]
pub struct FollowUp {
    pub key: String,
    /// "Shopify order #1001, refund of AED 52.50 on 2026-12-07": the credit note's reason and line.
    pub what: String,
    /// Fils refunded, VAT included; `None` for the whole order (a cancellation).
    pub amount: Option<i64>,
}

/// UAE delivery regions as returned by the storefronts (name, ISO subdivision or emirate code).
pub fn emirate(region: &str) -> Option<&'static str> {
    let code = region.trim().to_ascii_uppercase();
    let code = code.strip_prefix("AE-").unwrap_or(&code);
    match code {
        "AZ" | "AUH" | "ABU DHABI" | "أبوظبي" | "أبو ظبي" => Some("AUH"),
        "DU" | "DXB" | "DUBAI" | "دبي" => Some("DXB"),
        "SH" | "SHJ" | "SHARJAH" | "الشارقة" => Some("SHJ"),
        "AJ" | "AJM" | "AJMAN" | "عجمان" => Some("AJM"),
        "UQ" | "UAQ" | "UMM AL QUWAIN" | "UMM AL QAIWAIN" | "أم القيوين" => Some("UAQ"),
        "RK" | "RAK" | "RAS AL KHAIMAH" | "رأس الخيمة" => Some("RAK"),
        "FU" | "FUJ" | "FUJAIRAH" | "الفجيرة" => Some("FUJ"),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct Order {
    /// The platform's id (the key of the processed-order map).
    pub id: String,
    /// "Shopify order #1001", for notes and tasks.
    pub label: String,
    /// UTC timestamp the order was placed (`…Z`).
    pub created: String,
    /// Invoice date, `YYYY-MM-DD` in Dubai.
    pub date: String,
    pub action: Action,
    /// Delivered outside the UAE: untaxed lines are zero-rated exports.
    pub export: bool,
    pub delivery_emirate: Option<&'static str>,
    pub lines: Vec<Sale>,
    /// Fils the buyer paid in all (what the draft must total).
    pub paid: i64,
    pub follow_ups: Vec<FollowUp>,
}

/// The plugin's settings shared by every channel.
#[derive(Clone, Debug)]
pub struct Config {
    /// Name of the customer the sales are billed to.
    pub customer: String,
    /// `YYYY-MM-DD`: orders placed earlier (in Dubai) are left alone.
    pub start: String,
    pub hs_code: Option<String>,
    pub vat_registered: bool,
    /// Issue the drafts (numbered, final).
    pub issue: bool,
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let text = |k: &str| {
            fiscenvo::setting(k).ok().and_then(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty())
        };
        let flag = |k: &str| fiscenvo::setting(k).ok().and_then(|v| v.as_bool()).unwrap_or(false);
        let hs_code = match text("hs_code") {
            Some(h) => Some(hs_code(&h).ok_or("The default HS code must have 4 to 12 digits")?),
            None => None,
        };
        Ok(Config {
            customer: text("customer").ok_or("Set the customer to bill in this plugin's settings")?,
            start: text("start_date")
                .filter(|d| day_number(d).is_some())
                .ok_or("Set the date to import orders from (YYYY-MM-DD) in this plugin's settings")?,
            hs_code,
            vat_registered: !flag("not_vat_registered"),
            issue: flag("issue"),
        })
    }
}

/// The VAT category of a line.
fn category(o: &Order, cfg: &Config, s: &Sale) -> &'static str {
    if !cfg.vat_registered || s.voucher {
        "O"
    } else if !s.taxed && o.export {
        "Z"
    } else {
        // Charged VAT, or a domestic sale without it: its price is deemed to include VAT.
        "S"
    }
}

/// The `lines` of `create_invoice_draft` (amounts excl. VAT, as the assistant tool takes them).
pub fn draft_lines(o: &Order, cfg: &Config) -> Result<Vec<Value>, String> {
    let category = |s: &Sale| category(o, cfg, s);
    let standard: Vec<i64> = o.lines.iter().filter(|s| category(s) == "S").map(|s| s.paid).collect();
    let mut nets = net_of_vat(&standard).into_iter();
    o.lines
        .iter()
        .map(|s| {
            let cat = category(s);
            let net = if cat == "S" { nets.next().unwrap_or_default() } else { s.paid };
            let mut line = json!({ "tax_category": cat, "item_type": if s.goods { "G" } else { "S" } });
            if s.goods {
                let hs = s.hs_code.clone().or_else(|| cfg.hs_code.clone());
                line["hs_code"] = json!(
                    hs.ok_or("Goods need an HS code (PINT AE): set a default HS code in this plugin's settings")?
                );
            }
            let description: String = s.description.chars().take(980).collect();
            let qty = s.quantity.max(1);
            match unit_price(net, qty) {
                Some(price) => {
                    line["description"] = json!(description);
                    line["quantity"] = json!(qty.to_string());
                    line["unit_price"] = json!(price);
                }
                // No 4-decimal price gives this net for so many units: one line for all of them.
                None => {
                    line["description"] = json!(format!("{qty} × {description}"));
                    line["quantity"] = json!("1");
                    line["unit_price"] = json!(aed(net));
                }
            }
            Ok(line)
        })
        .collect()
}

/// The one line of a credit note for part of an order: `paid` fils (VAT included) in the VAT category
/// all its lines share, as goods (their one HS code), services or both. `None` when its lines differ in
/// category or HS code, or the amount is not part of what was paid: the user places that refund.
pub fn refund_lines(o: &Order, cfg: &Config, what: &str, paid: i64) -> Option<Vec<Value>> {
    let first = o.lines.first()?;
    let cat = category(o, cfg, first);
    let hs = |s: &Sale| s.hs_code.clone().or_else(|| cfg.hs_code.clone());
    let goods: Vec<&Sale> = o.lines.iter().filter(|s| s.goods).collect();
    let one_hs = goods.first().map(|g| hs(g));
    if paid <= 0 || paid > o.paid || o.lines.iter().any(|s| category(o, cfg, s) != cat) {
        return None;
    }
    if goods.iter().any(|g| Some(hs(g)) != one_hs) || one_hs.as_ref().is_some_and(Option::is_none) {
        return None;
    }
    let net = if cat == "S" { net_of_vat(&[paid])[0] } else { paid };
    let item_type = match goods.len() {
        0 => "S",
        n if n == o.lines.len() => "G",
        _ => "B",
    };
    let mut line = json!({ "description": what.chars().take(980).collect::<String>(), "quantity": "1",
                           "unit_price": aed(net), "tax_category": cat, "item_type": item_type });
    if let Some(Some(code)) = one_hs {
        line["hs_code"] = json!(code);
    }
    Some(vec![line])
}

// ---------------------------------------------------------------------------
// The book: what was done with each order
// ---------------------------------------------------------------------------

/// One order the plugin has seen.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// Placed at (UTC timestamp), for [`Book::prune`].
    pub c: String,
    /// The draft invoice made from it (empty when it was skipped).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub d: String,
    /// Finished: nothing left to issue.
    #[serde(default)]
    pub ok: bool,
    /// Follow-ups already turned into tasks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub r: Vec<String>,
    /// A review that has yet to reach CRM: follow-up key, title and explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<(String, String, String)>,
}

/// The plugin's storage: the processed-order map, the channel's resume point and the last run.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Book {
    /// The channel's own resume point (a timestamp, a page token…).
    #[serde(default)]
    pub cursor: Value,
    /// Orders placed before this (UTC) are forgotten: [`Book::prune`] dropped them.
    #[serde(default)]
    pub floor: String,
    #[serde(default)]
    pub orders: BTreeMap<String, Entry>,
    /// Drafts made so far, for the widget.
    #[serde(default)]
    pub booked: u64,
    /// How the last run went.
    #[serde(default)]
    pub status: String,
}

/// The host as the booking sees it; [`Live`] is the real one.
pub trait Host {
    fn read(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value>;
    fn write(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value>;
    /// The stored book (`Value::Null` when there is none yet).
    fn load(&mut self) -> fiscenvo::Result<Value>;
    fn save(&mut self, book: &Book) -> fiscenvo::Result<()>;
}

pub struct Live;

impl Host for Live {
    fn read(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value> {
        fiscenvo::read(op, input)
    }
    fn write(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value> {
        fiscenvo::write(op, input)
    }
    fn load(&mut self) -> fiscenvo::Result<Value> {
        fiscenvo::storage_get(KEY)
    }
    fn save(&mut self, book: &Book) -> fiscenvo::Result<()> {
        fiscenvo::storage_set(KEY, json!(book))
    }
}

/// What one run did.
#[derive(Debug, Default)]
pub struct Tally {
    pub booked: u32,
    pub issued: u32,
    pub credits: u32,
    pub tasks: u32,
    pub writes: u32,
    /// Why the last draft could not be issued (it stays a draft).
    pub not_issued: Option<String>,
}

/// A host error as one line for the status and the server log.
pub fn describe(op: &str, e: &fiscenvo::Error) -> String {
    let fields = e.fields.as_object().map(|f| {
        f.iter().map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or("invalid"))).collect::<Vec<_>>().join(", ")
    });
    match fields.filter(|f| !f.is_empty()) {
        Some(f) => format!("{op}: {} ({f})", e.code),
        None => format!("{op}: {} {}", e.code, e.message),
    }
}

/// The id of the customer named `name` (exact name, any case), who the sales are billed to.
pub fn customer_id(host: &mut impl Host, name: &str) -> Result<String, String> {
    let found =
        host.read("search_customers", json!({ "query": name })).map_err(|e| describe("search_customers", &e))?;
    let wanted = name.trim().to_lowercase();
    found["customers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["name"].as_str().is_some_and(|n| n.trim().to_lowercase() == wanted))
        .and_then(|c| c["id"].as_str().map(str::to_string))
        .ok_or_else(|| {
            format!("No customer named \"{name}\": create it in Customers, or correct the name in the settings")
        })
}

impl Book {
    /// The stored book. A storage error stops the run: an empty book would book everything again.
    pub fn load(host: &mut impl Host) -> Result<Self, String> {
        match host.load().map_err(|e| describe("storage_get", &e))? {
            Value::Null => Ok(Book::default()),
            v => serde_json::from_value(v).map_err(|e| format!("The plugin's storage is unreadable: {e}")),
        }
    }

    /// Takes in what another run stored meanwhile (the Sync button during a background run), so that
    /// neither run's work is lost and booked again later. Orders below the floor stay forgotten.
    fn absorb(&mut self, other: Book) {
        self.floor = self.floor.clone().max(other.floor);
        for (id, theirs) in other.orders.into_iter().filter(|(_, e)| e.c >= self.floor || e.review.is_some()) {
            let e = self.orders.entry(id).or_insert_with(|| theirs.clone());
            if e.d.is_empty() {
                e.d = theirs.d;
            }
            e.ok |= theirs.ok;
            for k in theirs.r {
                if !e.r.contains(&k) {
                    e.r.push(k);
                }
            }
            // A successful task write wins over the older pending copy still in storage.
            e.review = e.review.take().or(theirs.review).filter(|(key, _, _)| !e.r.contains(key));
        }
        self.booked = self.booked.max(other.booked);
    }

    /// Retry unfinished reviews even if the store no longer returns the order on this page.
    pub fn resume_reviews(&mut self, host: &mut impl Host, customer: &str, t: &mut Tally) -> Result<(), String> {
        let pending: Vec<_> =
            self.orders.iter().filter(|(_, e)| e.review.is_some()).map(|(id, _)| id.clone()).collect();
        for id in pending {
            self.review(host, customer, &id, t)?;
        }
        Ok(())
    }

    fn review(&mut self, host: &mut impl Host, customer: &str, id: &str, t: &mut Tally) -> Result<(), String> {
        if let Some((key, title, notes)) = self.orders.get(id).and_then(|e| e.review.clone()) {
            self.task(host, customer, id, &key, &title, notes, t)?;
        }
        Ok(())
    }

    /// Orders before the start date or forgotten by [`Book::prune`] are left alone.
    pub fn ignores(&self, o: &Order, cfg: &Config) -> bool {
        o.created < self.floor || o.date < cfg.start
    }

    /// Books `o` once and follows up its refunds once. Every step is saved before the next, so a run
    /// stopped anywhere (an error, the time limit, a member's confirmation) continues where it was.
    pub fn post(
        &mut self,
        host: &mut impl Host,
        cfg: &Config,
        customer: &str,
        o: &Order,
        t: &mut Tally,
    ) -> Result<(), String> {
        if self.ignores(o, cfg) {
            return self.review(host, customer, &o.id, t);
        }
        // Before any write, what another run stored meanwhile (should the host's per-install lock lapse).
        let writes = match self.orders.get(&o.id) {
            None => !matches!(o.action, Action::Wait | Action::Skip),
            Some(e) => {
                e.review.is_some() || !e.ok || (!e.d.is_empty() && o.follow_ups.iter().any(|f| !e.r.contains(&f.key)))
            }
        };
        if writes {
            self.absorb(Book::load(host)?);
        }
        // 1. First sight: a draft, a skip or a task asking the user to book it by hand.
        if !self.orders.contains_key(&o.id) {
            let mut e = Entry { c: o.created.clone(), ok: true, ..Default::default() };
            let mut task = None;
            let action = match &o.action {
                Action::Book if o.lines.is_empty() => Action::Review("it has no lines".into()),
                a => a.clone(),
            };
            match action {
                Action::Wait => return Ok(()),
                Action::Skip => {}
                Action::Review(why) => {
                    let notes = format!(
                        "{} (id {}) was not booked because {why}. Enter it by hand if it is a sale.",
                        o.label, o.id
                    );
                    task = Some(("review".to_string(), format!("Book {} by hand", o.label), notes));
                }
                Action::Book => {
                    let input = json!({
                        "external_id": o.id, "customer_id": customer, "issue_date": o.date, "currency": "AED",
                        "ecommerce": true, "delivery_emirate": o.delivery_emirate,
                        "notes": format!("{} (id {}).", o.label, o.id), "lines": draft_lines(o, cfg)?,
                    });
                    t.writes += 1;
                    let made =
                        host.write("create_invoice_draft", input).map_err(|e| describe("create_invoice_draft", &e))?;
                    e.d = made["created"]["id"].as_str().unwrap_or_default().to_string();
                    t.booked += 1;
                    self.booked += 1;
                    let total = fils(&made["created"]["total"]).unwrap_or_default();
                    // One fil above is the host's rounding (see net_of_vat); anything else needs a look.
                    if made["created"]["existing"] == true {
                        // Already changed, issued or trashed by a member. Leave their decision alone.
                        e.ok = true;
                    } else if (0..=1).contains(&(total - o.paid)) {
                        e.ok = !cfg.issue;
                    } else {
                        let notes = format!(
                            "The draft made from {} totals AED {} but the buyer paid AED {}. Check its lines before issuing it.",
                            o.label,
                            aed(total),
                            aed(o.paid)
                        );
                        task = Some(("check".to_string(), format!("Check the draft for {}", o.label), notes));
                    }
                }
            }
            e.review = task;
            self.orders.insert(o.id.clone(), e);
            self.save(host)?;
        }
        self.review(host, customer, &o.id, t)?;
        // 2. Issue a draft that waits for it (now, or again after a member's confirmation).
        let e = self.orders[&o.id].clone();
        if !e.ok {
            t.writes += 1;
            match host.write("issue_invoice", json!({ "invoice": e.d })) {
                Ok(_) => t.issued += 1,
                Err(err) if err.code == "confirmation_required" => {
                    return Err("Waiting for a confirmation to issue".into());
                }
                // Not issuable as it is (a business buyer without a TIN, a locked period…): it stays a draft.
                Err(err) => t.not_issued = Some(format!("{}: {}", o.label, describe("issue_invoice", &err))),
            }
            self.orders.entry(o.id.clone()).or_default().ok = true;
            self.save(host)?;
        }
        // 3. Refunds and cancellations of a booked order: a draft credit note each, once.
        if !e.d.is_empty() {
            for f in o.follow_ups.iter().filter(|f| !e.r.contains(&f.key)) {
                self.credit(host, cfg, customer, o, &e.d, f, t)?;
            }
        }
        Ok(())
    }

    /// A draft credit note for one refund or cancellation of the invoice `invoice`: all its lines for the
    /// whole order, one line for part of it. A task instead when Fiscenvo cannot make one.
    #[allow(clippy::too_many_arguments)]
    fn credit(
        &mut self,
        host: &mut impl Host,
        cfg: &Config,
        customer: &str,
        o: &Order,
        invoice: &str,
        f: &FollowUp,
        t: &mut Tally,
    ) -> Result<(), String> {
        let title = format!("Credit note: {}", f.what);
        // Federal Decree-Law 8/2017 Art. 61(1): a) the supply cancelled, c) its consideration altered.
        let reason_code = if f.amount.is_none() { "DL8.61.1.A" } else { "DL8.61.1.C" };
        let what: String = f.what.chars().take(500).collect();
        let external_id = json!([o.id, f.key]).to_string();
        let mut input =
            json!({ "external_id": external_id, "invoice": invoice, "reason_code": reason_code, "reason": what });
        if let Some(paid) = f.amount.filter(|a| *a != o.paid) {
            let Some(lines) = refund_lines(o, cfg, &f.what, paid) else {
                let notes = format!(
                    "{} (id {}) is invoice {invoice}. Its lines differ in VAT category or HS code, so the plugin \
                     cannot tell which ones the refund of AED {} is for: create the credit note from that invoice in Sales.",
                    o.label,
                    o.id,
                    aed(paid)
                );
                return self.task(host, customer, &o.id, &f.key, &title, notes, t);
            };
            input["lines"] = json!(lines);
        }
        t.writes += 1;
        match host.write("create_credit_note_draft", input) {
            Ok(_) => {
                t.credits += 1;
                self.orders.entry(o.id.clone()).or_default().r.push(f.key.clone());
                self.save(host)
            }
            // The invoice is still a draft (or gone), or the host refused the note: the user sees to it.
            Err(e) if ["conflict", "not_found", "validation_failed"].contains(&e.code.as_str()) => {
                let notes = format!(
                    "{} (id {}) is invoice {invoice}, and no credit note could be made for it ({}). Issue one from \
                     that invoice in Sales, or correct the invoice if it is still a draft.",
                    o.label,
                    o.id,
                    describe("create_credit_note_draft", &e)
                );
                self.task(host, customer, &o.id, &f.key, &title, notes, t)
            }
            Err(e) => Err(describe("create_credit_note_draft", &e)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn task(
        &mut self,
        host: &mut impl Host,
        customer: &str,
        id: &str,
        key: &str,
        title: &str,
        notes: String,
        t: &mut Tally,
    ) -> Result<(), String> {
        // Remembered before the write: a failed one is retried even when the store stops returning the order.
        let entry = self.orders.entry(id.to_string()).or_default();
        if entry.review.is_none() {
            entry.review = Some((key.to_string(), title.to_string(), notes.clone()));
            self.save(host)?;
        }
        t.writes += 1;
        let title: String = title.chars().take(300).collect();
        let external_id = json!([id, key]).to_string();
        host.write(
            "create_task",
            json!({ "external_id": external_id, "title": title, "customer": customer, "notes": notes }),
        )
        .map_err(|e| describe("create_task", &e))?;
        t.tasks += 1;
        let entry = self.orders.entry(id.to_string()).or_default();
        entry.r.push(key.to_string());
        entry.review = None;
        self.save(host)
    }

    fn save(&mut self, host: &mut impl Host) -> Result<(), String> {
        self.absorb(Book::load(host)?);
        host.save(self).map_err(|e| describe("storage_set", &e))
    }

    /// Keeps the newest [`MAX_ORDERS`] orders. The floor moves to the oldest one kept, so a forgotten
    /// order is never booked again.
    pub fn prune(&mut self) {
        if self.orders.len() <= MAX_ORDERS {
            return;
        }
        let mut placed: Vec<&String> = self.orders.values().map(|e| &e.c).collect();
        placed.sort();
        let cut = placed[self.orders.len() - MAX_ORDERS].clone();
        self.orders.retain(|_, e| e.c >= cut || e.review.is_some());
        self.floor = self.floor.clone().max(cut);
    }

    /// Ends a run: records how it went (shown by the widget and the Sync button) and saves. The status is an
    /// error when the run stopped or was not saved, so a background job fails and is run again.
    pub fn finish(&mut self, host: &mut impl Host, t: &Tally, outcome: Result<(), String>) -> Result<String, String> {
        let mut s = format!(
            "Last run: {} booked, {} issued, {} credit notes, {} tasks.",
            t.booked, t.issued, t.credits, t.tasks
        );
        if let Some(n) = &t.not_issued {
            s.push_str(&format!(" Not issued: {n}."));
        }
        if let Err(e) = &outcome {
            s.push_str(&format!(" Stopped: {e}."));
        }
        self.status = s.chars().take(1000).collect();
        self.prune();
        match (self.save(host), outcome) {
            (Ok(()), Ok(())) => Ok(self.status.clone()),
            (Ok(()), Err(_)) => Err(self.status.clone()),
            (Err(e), _) => Err(format!("{} Not saved: {e}.", self.status)),
        }
    }
}

/// One run of a channel with the real host: loads the book, calls `run` (which fetches orders and
/// [`Book::post`]s them), records how it went and saves. Returns the status for the Sync button, as an
/// error when the run did not finish (see [`Book::finish`]).
pub fn sync(run: impl FnOnce(&mut Book, &mut Tally) -> Result<(), String>) -> Result<String, String> {
    let mut book = Book::load(&mut Live).inspect_err(|e| fiscenvo::log("error", e))?;
    let mut t = Tally::default();
    let outcome = run(&mut book, &mut t);
    if let Err(e) = &outcome {
        fiscenvo::log("warn", e);
    }
    book.finish(&mut Live, &t, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fils_parses_platform_amounts() {
        assert_eq!(fils(&json!("154.99")), Some(15499));
        assert_eq!(fils(&json!("10.0")), Some(1000));
        assert_eq!(fils(&json!("12")), Some(1200));
        assert_eq!(fils(&json!("-3.5")), Some(-350));
        assert_eq!(fils(&json!("1.500")), Some(150));
        assert_eq!(fils(&json!(12.5)), Some(1250));
        assert_eq!(fils(&json!("1.005")), None);
        assert_eq!(fils(&json!("1e3")), None);
        assert_eq!(fils(&json!("")), None);
        assert_eq!(fils(&json!(null)), None);
        assert_eq!(aed(-350), "-3.50");
        assert_eq!(aed(100_005), "1000.05");
    }

    /// The host's arithmetic (backend/src/calc.rs) on nets in fils: Σ net + round(5% × Σ net).
    fn host_total(nets: &[i64]) -> i64 {
        let n: i64 = nets.iter().sum();
        n + div_round(i128::from(n) * 5, 100) as i64
    }

    #[test]
    fn vat_split_totals_back_to_what_was_paid() {
        assert_eq!(net_of_vat(&[10500]), vec![10000]);
        let mut off = 0;
        for paid in 1..5000 {
            let total = host_total(&net_of_vat(&[paid]));
            assert!(total == paid || total == paid + 1, "{paid}");
            off += i32::from(total != paid);
        }
        // Exactly the unreachable totals (one in 21) end one fil above.
        assert!((235..=240).contains(&off), "{off}");
        // Several lines: the nets add up to the document net and stay in proportion.
        let paid = [3333, 3333, 3334, 1];
        let nets = net_of_vat(&paid);
        assert_eq!(nets.iter().sum::<i64>(), 10001 - div_round(10001 * 5, 105) as i64);
        assert!(host_total(&nets) - 10001 <= 1);
        assert!(nets[0] >= 3174 && nets[0] <= 3175 && nets[3] <= 1);
        assert_eq!(net_of_vat(&[]), Vec::<i64>::new());
    }

    #[test]
    fn unit_price_round_trips_through_the_host() {
        assert_eq!(unit_price(9524, 3).as_deref(), Some("31.7467"));
        assert_eq!(unit_price(10000, 1).as_deref(), Some("100.0000"));
        assert_eq!(unit_price(0, 2).as_deref(), Some("0.0000"));
        // 1 fil for 1,000 units has no 4-decimal price that rounds back to it.
        assert_eq!(unit_price(1, 1000), None);
        for net in [1, 99, 12345, 999_999] {
            for qty in 1..60 {
                if let Some(p) = unit_price(net, qty) {
                    let p4: i128 = p.replace('.', "").parse().unwrap();
                    assert_eq!(div_round(i128::from(qty) * p4, 100), i128::from(net));
                }
            }
        }
    }

    #[test]
    fn dubai_dates() {
        assert_eq!(dubai_date("2026-12-31T19:59:59Z").as_deref(), Some("2026-12-31"));
        assert_eq!(dubai_date("2026-12-31T20:00:00Z").as_deref(), Some("2027-01-01"));
        assert_eq!(dubai_date("2028-02-28T21:00:00Z").as_deref(), Some("2028-02-29"));
        assert_eq!(dubai_date("2026-03-01T01:00:00+04:00").as_deref(), Some("2026-03-01"));
        assert_eq!(dubai_date("2026-02-30T01:00:00Z"), None);
        assert_eq!(dubai_midnight("2026-12-01").as_deref(), Some("2026-11-30T20:00:00Z"));
        assert_eq!(dubai_midnight("2027-01-01").as_deref(), Some("2026-12-31T20:00:00Z"));
        assert_eq!(dubai_midnight("2026-13-01"), None);
        assert_eq!(hs_code("6109.10.00").as_deref(), Some("61091000"));
        assert_eq!(hs_code("61"), None);
        assert_eq!(hs_code("61AB10"), None);
    }

    fn cfg() -> Config {
        Config {
            customer: "Shop".into(),
            start: "2026-12-01".into(),
            hs_code: Some("61091000".into()),
            vat_registered: true,
            issue: false,
        }
    }

    fn sale(paid: i64, qty: u32) -> Sale {
        Sale { description: "T-shirt".into(), quantity: qty, paid, goods: true, taxed: true, ..Default::default() }
    }

    fn order(id: &str, lines: Vec<Sale>) -> Order {
        let paid = lines.iter().map(|s| s.paid).sum();
        Order {
            id: id.into(),
            label: format!("Shopify order #{id}"),
            created: "2026-12-05T10:00:00Z".into(),
            date: "2026-12-05".into(),
            action: Action::Book,
            export: false,
            delivery_emirate: emirate("AE-SH"),
            lines,
            paid,
            follow_ups: vec![],
        }
    }

    #[test]
    fn draft_lines_split_vat_and_need_hs_codes() {
        let mut delivery = sale(2100, 1);
        delivery.goods = false;
        delivery.description = "Delivery".into();
        let o = order("1", vec![sale(10500, 2), delivery]);
        let lines = draft_lines(&o, &cfg()).unwrap();
        assert_eq!(lines[0]["unit_price"], "50.0000");
        assert_eq!(lines[0]["quantity"], "2");
        assert_eq!(lines[0]["tax_category"], "S");
        assert_eq!(lines[0]["item_type"], "G");
        assert_eq!(lines[0]["hs_code"], "61091000");
        assert_eq!(lines[1]["unit_price"], "20.0000");
        assert_eq!(lines[1]["item_type"], "S");
        assert!(lines[1].get("hs_code").is_none());

        // A product's own HS code wins over the default; without either, goods cannot be booked.
        let mut own = sale(10500, 1);
        own.hs_code = Some("42022100".into());
        assert_eq!(draft_lines(&order("2", vec![own]), &cfg()).unwrap()[0]["hs_code"], "42022100");
        let none = Config { hs_code: None, ..cfg() };
        assert!(draft_lines(&order("3", vec![sale(10500, 1)]), &none).unwrap_err().contains("HS code"));

        // Exports without VAT are zero-rated, vouchers out of scope, everything O without VAT registration.
        let mut export = order("4", vec![Sale { taxed: false, ..sale(10000, 1) }]);
        export.export = true;
        assert_eq!(draft_lines(&export, &cfg()).unwrap()[0]["tax_category"], "Z");
        assert_eq!(draft_lines(&export, &cfg()).unwrap()[0]["unit_price"], "100.0000");
        let card = order("5", vec![Sale { voucher: true, goods: false, ..sale(10000, 1) }]);
        assert_eq!(draft_lines(&card, &cfg()).unwrap()[0]["tax_category"], "O");
        let unregistered = Config { vat_registered: false, ..cfg() };
        let l = draft_lines(&order("6", vec![sale(10500, 1)]), &unregistered).unwrap();
        assert_eq!((l[0]["tax_category"].as_str(), l[0]["unit_price"].as_str()), (Some("O"), Some("105.0000")));
        // A domestic sale the platform charged no VAT on still includes it.
        let untaxed = order("7", vec![Sale { taxed: false, ..sale(10500, 1) }]);
        assert_eq!(draft_lines(&untaxed, &cfg()).unwrap()[0]["unit_price"], "100.0000");
        // A net that no 4-decimal unit price reaches becomes one line for all units.
        let l = draft_lines(&order("8", vec![sale(1, 1000)]), &cfg()).unwrap();
        assert_eq!((l[0]["quantity"].as_str(), l[0]["description"].as_str()), (Some("1"), Some("1000 × T-shirt")));
    }

    /// The host's side of the booking: what was written, what is stored, and failures on demand.
    #[derive(Default)]
    struct Fake {
        writes: Vec<(String, Value)>,
        saved: Option<Book>,
        total: Option<String>,
        existing: bool,
        fail: Option<(&'static str, &'static str)>,
    }

    fn err(code: &str) -> fiscenvo::Error {
        fiscenvo::Error { code: code.into(), message: "no".into(), fields: json!({ "customer.tin": "required" }) }
    }

    impl Host for Fake {
        fn read(&mut self, _op: &str, input: Value) -> fiscenvo::Result<Value> {
            assert_eq!(input["query"], "Shop");
            Ok(json!({ "customers": [{ "id": "c-2", "name": "Shop & Co" }, { "id": "c-1", "name": "shop " }] }))
        }
        fn write(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value> {
            if let Some((failing, code)) = self.fail
                && failing == op
            {
                return Err(err(code));
            }
            self.writes.push((op.to_string(), input.clone()));
            Ok(match op {
                "create_invoice_draft" if self.existing => json!({ "created": { "id":"d-1", "existing":true } }),
                "create_invoice_draft" => {
                    let total = self.total.clone().unwrap_or_else(|| "105.00".into());
                    json!({ "created": { "id": format!("d-{}", self.writes.len()), "total": total } })
                }
                _ => json!({}),
            })
        }
        fn load(&mut self) -> fiscenvo::Result<Value> {
            Ok(self.saved.as_ref().map_or(Value::Null, |b| json!(b)))
        }
        fn save(&mut self, book: &Book) -> fiscenvo::Result<()> {
            if let Some(("storage_set", code)) = self.fail {
                return Err(err(code));
            }
            self.saved = Some(book.clone());
            Ok(())
        }
    }

    fn ops(f: &Fake) -> Vec<&str> {
        f.writes.iter().map(|(op, _)| op.as_str()).collect()
    }

    #[test]
    fn finds_the_customer_by_exact_name() {
        assert_eq!(customer_id(&mut Fake::default(), "Shop").unwrap(), "c-1");
    }

    #[test]
    fn replay_does_not_issue_a_changed_document() {
        let (mut host, mut t) = (Fake { existing: true, ..Default::default() }, Tally::default());
        let o = order("order/1", vec![sale(10500, 1)]);
        Book::default().post(&mut host, &Config { issue: true, ..cfg() }, "c-1", &o, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft"]);
    }

    #[test]
    fn interrupted_writes_keep_the_same_external_identity() {
        let (mut host, mut t) = (Fake::default(), Tally::default());
        let mut o = order("order/1", vec![sale(10500, 1)]);
        for refund in [None, Some("r1"), Some("r2")] {
            if let Some(key) = refund {
                o.follow_ups.push(FollowUp { key: key.into(), what: "Return".into(), amount: Some(1050) });
            }
            let start = host.writes.len();
            host.fail = Some(("storage_set", "unavailable"));
            assert!(Book::load(&mut host).unwrap().post(&mut host, &cfg(), "c-1", &o, &mut t).is_err());
            host.fail = None;
            Book::load(&mut host).unwrap().post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
            let external = &host.writes[start].1["external_id"];
            assert!(external.is_string());
            assert_eq!(external, &host.writes[start + 1].1["external_id"]);
        }
        assert_ne!(host.writes[2].1["external_id"], host.writes[4].1["external_id"]);
    }

    #[test]
    fn an_order_is_booked_once_and_each_refund_credited_once() {
        let (mut book, mut host, mut t) = (Book::default(), Fake::default(), Tally::default());
        let mut o = order("1001", vec![sale(10500, 1)]);
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft"]);
        let draft = &host.writes[0].1;
        assert_eq!((draft["customer_id"].as_str(), draft["issue_date"].as_str()), (Some("c-1"), Some("2026-12-05")));
        assert_eq!(draft["ecommerce"], true);
        assert_eq!(draft["delivery_emirate"], "SHJ");
        assert_eq!(draft["lines"][0]["unit_price"], "100.0000");
        assert_eq!(
            host.saved.as_ref().unwrap().orders["1001"],
            Entry { c: o.created.clone(), d: "d-1".into(), ok: true, r: vec![], review: None }
        );

        // Seen again (an update): nothing new.
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert_eq!(host.writes.len(), 1);

        // A partial refund: one credit note for that amount, and only once.
        o.follow_ups.push(FollowUp { key: "r1".into(), what: "refund of AED 52.50".into(), amount: Some(5250) });
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_credit_note_draft"]);
        let note = &host.writes[1].1;
        assert_eq!((note["invoice"].as_str(), note["reason_code"].as_str()), (Some("d-1"), Some("DL8.61.1.C")));
        assert_eq!(note["lines"][0]["unit_price"], "50.00", "52.50 incl. 5% VAT");
        assert_eq!(
            (note["lines"][0]["item_type"].as_str(), note["lines"][0]["hs_code"].as_str()),
            (Some("G"), Some("61091000"))
        );
        assert_eq!(book.orders["1001"].r, ["r1"]);
        // A cancellation, or a refund of everything: the whole invoice.
        o.follow_ups.push(FollowUp { key: "r2".into(), what: "refund of AED 105.00".into(), amount: Some(10500) });
        o.follow_ups.push(FollowUp { key: "cancelled".into(), what: "cancelled".into(), amount: None });
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert!(host.writes[2].1.get("lines").is_none() && host.writes[3].1.get("lines").is_none());
        assert_eq!(host.writes[3].1["reason_code"], "DL8.61.1.A");
        assert_eq!((t.booked, t.credits, t.tasks, book.booked), (1, 3, 0, 1));
    }

    #[test]
    fn a_refund_review_retries_without_another_copy_of_the_order() {
        let (mut book, mut host, mut t) = (Book::default(), Fake::default(), Tally::default());
        let card = Sale { voucher: true, goods: false, ..sale(1000, 1) };
        let mut o = order("1", vec![sale(10500, 1), card]);
        o.follow_ups.push(FollowUp { key: "r1".into(), what: "refund of AED 21.00".into(), amount: Some(2100) });
        host.total = Some("115.00".into());
        host.fail = Some(("create_task", "unavailable"));
        assert!(book.post(&mut host, &cfg(), "c-1", &o, &mut t).is_err());
        host.fail = None;
        Book::load(&mut host).unwrap().resume_reviews(&mut host, "c-1", &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_task"]);
        assert_eq!(host.saved.unwrap().orders["1"].r, ["r1"]);
    }

    #[test]
    fn refunds_that_cannot_be_credited_become_tasks() {
        let (mut book, mut t) = (Book::default(), Tally::default());
        let mut delivery = sale(2100, 1);
        delivery.goods = false;
        let mut card = Sale { voucher: true, goods: false, ..sale(1000, 1) };
        // Goods and delivery share the category: one line of both kinds.
        let mut o = order("1", vec![sale(10500, 1), delivery.clone()]);
        let lines = refund_lines(&o, &cfg(), "refund", 2100).unwrap();
        assert_eq!((lines[0]["item_type"].as_str(), lines[0]["unit_price"].as_str()), (Some("B"), Some("20.00")));
        assert!(refund_lines(&o, &cfg(), "refund", o.paid + 1).is_none());
        // A gift card is out of scope: which part was refunded is unknown.
        o.lines.push(card.clone());
        o.paid += card.paid;
        assert!(refund_lines(&o, &cfg(), "refund", 2100).is_none());
        card.voucher = false;
        let services = order("2", vec![delivery, card]);
        assert_eq!(refund_lines(&services, &cfg(), "refund", 500).unwrap()[0]["item_type"], "S");

        o.follow_ups.push(FollowUp { key: "r1".into(), what: "refund of AED 21.00".into(), amount: Some(2100) });
        let mut host = Fake { total: Some("136.00".into()), ..Default::default() };
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_task"]);
        assert_eq!(host.writes[1].1["title"], "Credit note: refund of AED 21.00");
        // The invoice is still a draft: the host refuses, a task says so, once.
        let mut host = Fake { fail: Some(("create_credit_note_draft", "conflict")), ..Default::default() };
        let mut whole = order("3", vec![sale(10500, 1)]);
        whole.follow_ups.push(FollowUp { key: "cancelled".into(), what: "cancelled".into(), amount: None });
        book.post(&mut host, &cfg(), "c-1", &whole, &mut t).unwrap();
        book.post(&mut host, &cfg(), "c-1", &whole, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_task"]);
        assert!(host.writes[1].1["notes"].as_str().unwrap().contains("create_credit_note_draft: conflict"));
        // Anything else stops the run and is tried again.
        let mut host = Fake { fail: Some(("create_credit_note_draft", "permission_denied")), ..Default::default() };
        let mut other = order("4", vec![sale(10500, 1)]);
        other.follow_ups = whole.follow_ups.clone();
        assert!(book.post(&mut host, &cfg(), "c-1", &other, &mut t).is_err());
        assert!(book.orders["4"].r.is_empty());
    }

    #[test]
    fn skips_waits_reviews_and_ignores() {
        let (mut book, mut host, mut t) = (Book::default(), Fake::default(), Tally::default());
        let mut skip = order("1", vec![sale(10500, 1)]);
        skip.action = Action::Skip;
        skip.follow_ups.push(FollowUp { key: "r1".into(), what: "refund".into(), amount: Some(100) });
        book.post(&mut host, &cfg(), "c-1", &skip, &mut t).unwrap();
        assert!(book.orders["1"].ok && book.orders["1"].d.is_empty());

        let mut wait = order("2", vec![sale(10500, 1)]);
        wait.action = Action::Wait;
        book.post(&mut host, &cfg(), "c-1", &wait, &mut t).unwrap();
        assert!(!book.orders.contains_key("2"));

        let mut review = order("3", vec![sale(10500, 1)]);
        review.action = Action::Review("its VAT rate is 10%".into());
        book.post(&mut host, &cfg(), "c-1", &review, &mut t).unwrap();
        book.post(&mut host, &cfg(), "c-1", &order("4", vec![]), &mut t).unwrap();

        let mut early = order("5", vec![sale(10500, 1)]);
        early.date = "2026-11-30".into();
        book.post(&mut host, &cfg(), "c-1", &early, &mut t).unwrap();

        // Skipped orders get no follow-ups (nothing to credit); reviews and empty orders one task each.
        assert_eq!(ops(&host), ["create_task", "create_task"]);
        assert!(host.writes[0].1["notes"].as_str().unwrap().contains("VAT rate is 10%"));
        assert!(!book.orders.contains_key("5"));
    }

    #[test]
    fn issuing_is_opt_in_retried_after_confirmation_and_never_repeated() {
        let issue = Config { issue: true, ..cfg() };
        let (mut book, mut t) = (Book::default(), Tally::default());
        let o = order("1001", vec![sale(10500, 1)]);

        // A member must confirm: the draft is kept and the issue waits for the confirmed run.
        let mut host = Fake { fail: Some(("issue_invoice", "confirmation_required")), ..Default::default() };
        assert!(book.post(&mut host, &issue, "c-1", &o, &mut t).is_err());
        assert_eq!(host.saved.as_ref().unwrap().orders["1001"].d, "d-1");
        assert!(!book.orders["1001"].ok);
        host.fail = None;
        book.post(&mut host, &issue, "c-1", &o, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "issue_invoice"]);
        assert_eq!(host.writes[1].1["invoice"], "d-1");
        book.post(&mut host, &issue, "c-1", &o, &mut t).unwrap();
        assert_eq!(host.writes.len(), 2);
        assert_eq!(t.issued, 1);

        // A refused issue (a buyer without a TIN) leaves the draft and is not tried again.
        let mut host = Fake { fail: Some(("issue_invoice", "validation_failed")), ..Default::default() };
        let o2 = order("1002", vec![sale(10500, 1)]);
        book.post(&mut host, &issue, "c-1", &o2, &mut t).unwrap();
        book.post(&mut host, &issue, "c-1", &o2, &mut t).unwrap();
        assert!(t.not_issued.as_deref().unwrap().contains("customer.tin: required"));
        assert!(book.orders["1002"].ok);
    }

    #[test]
    fn a_draft_that_does_not_total_what_was_paid_is_not_issued() {
        let issue = Config { issue: true, ..cfg() };
        let (mut book, mut t) = (Book::default(), Tally::default());
        // One fil above is the host's rounding: issued.
        let mut host = Fake { total: Some("105.01".into()), ..Default::default() };
        book.post(&mut host, &issue, "c-1", &order("1", vec![sale(10500, 1)]), &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "issue_invoice"]);
        // More is a mismatch: a task, no issue.
        let mut host = Fake { total: Some("110.25".into()), ..Default::default() };
        book.post(&mut host, &issue, "c-1", &order("2", vec![sale(10500, 1)]), &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_task"]);
        assert!(host.writes[1].1["notes"].as_str().unwrap().contains("AED 110.25 but the buyer paid AED 105.00"));
        assert_eq!(book.orders["2"].r, ["check"]);
    }

    #[test]
    fn failed_reviews_survive_a_saved_run_and_retry_once() {
        for mismatch in [false, true] {
            let (mut book, mut host, mut t) = (Book::default(), Fake::default(), Tally::default());
            let mut o = order("001", vec![sale(10500, 1)]);
            if mismatch {
                host.total = Some("99.00".into());
            } else {
                o.action = Action::Review("paid in USD".into());
            }
            host.fail = Some(("create_task", "unavailable"));
            let result = book.post(&mut host, &cfg(), "c-1", &o, &mut t);
            assert!(result.is_err());
            assert!(book.finish(&mut host, &t, result).is_err());
            host.fail = None;
            for _ in 0..2 {
                let mut next = Book::load(&mut host).unwrap();
                if mismatch {
                    next.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
                } else {
                    // This page no longer contains the original order.
                    next.resume_reviews(&mut host, "c-1", &mut t).unwrap();
                }
            }
            assert_eq!(t.tasks, 1);
            assert_eq!(t.booked, u32::from(mismatch));
            let task = &host.writes.last().unwrap().1;
            assert!(task["external_id"].is_string());
            assert!(task["notes"].as_str().unwrap().contains(if mismatch { "99.00" } else { "USD" }));
        }
    }

    #[test]
    fn an_unfinished_run_fails_its_job() {
        let (mut host, t) = (Fake::default(), Tally::default());
        assert_eq!(Book::default().finish(&mut host, &t, Ok(())), Ok(host.saved.clone().unwrap().status));
        let stopped = Book::default().finish(&mut host, &t, Err("Shopify: HTTP 503".into())).unwrap_err();
        assert!(stopped.ends_with("Stopped: Shopify: HTTP 503."), "{stopped}");
        assert_eq!(host.saved.as_ref().unwrap().status, stopped, "the widget shows it too");
        host.fail = Some(("storage_set", "unavailable"));
        assert!(Book::default().finish(&mut host, &t, Ok(())).unwrap_err().contains("Not saved"));
    }

    #[test]
    fn pruning_keeps_an_unfinished_review() {
        let (mut book, mut host, mut t) = (Book::default(), Fake::default(), Tally::default());
        let mut o = order("old", vec![]);
        o.action = Action::Review("currency".into());
        host.fail = Some(("create_task", "unavailable"));
        assert!(book.post(&mut host, &cfg(), "c-1", &o, &mut t).is_err());
        for n in 0..MAX_ORDERS {
            book.orders.insert(n.to_string(), Entry { c: "2027-01-01".into(), ok: true, ..Default::default() });
        }
        book.prune();
        assert!(book.orders.contains_key("old"));
        host.fail = None;
        book.post(&mut host, &cfg(), "c-1", &o, &mut t).unwrap();
        assert_eq!(t.tasks, 1);
    }

    #[test]
    fn a_failed_draft_stops_the_run_without_remembering_the_order() {
        let (mut book, mut t) = (Book::default(), Tally::default());
        let mut host = Fake { fail: Some(("create_invoice_draft", "validation_failed")), ..Default::default() };
        let e = book.post(&mut host, &cfg(), "c-1", &order("1", vec![sale(10500, 1)]), &mut t).unwrap_err();
        assert!(e.starts_with("create_invoice_draft: validation_failed"), "{e}");
        assert!(book.orders.is_empty());
    }

    #[test]
    fn two_runs_at_once_neither_lose_nor_repeat_work() {
        let (mut host, mut t) = (Fake::default(), Tally::default());
        // Both start from the same (empty) storage.
        let (mut button, mut background) = (Book::default(), Book::default());
        button.post(&mut host, &cfg(), "c-1", &order("1", vec![sale(10500, 1)]), &mut t).unwrap();
        // The background run has not seen order 1 but finds it stored before making a draft of its own.
        background.post(&mut host, &cfg(), "c-1", &order("1", vec![sale(10500, 1)]), &mut t).unwrap();
        background.post(&mut host, &cfg(), "c-1", &order("2", vec![sale(10500, 1)]), &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_invoice_draft"]);
        // Whichever saves last keeps the other's orders.
        button.finish(&mut host, &Tally::default(), Ok(())).unwrap();
        let stored = host.saved.clone().unwrap();
        assert_eq!(stored.orders.keys().collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!((stored.orders["1"].d.as_str(), stored.orders["2"].d.as_str()), ("d-1", "d-2"));
        assert_eq!(stored.booked, 2);

        // A refund seen by both: one credit note, though the second run's book predates the first's.
        let stale = host.saved.clone().unwrap();
        let mut refunded = order("1", vec![sale(10500, 1)]);
        refunded.follow_ups.push(FollowUp { key: "r1".into(), what: "refund".into(), amount: Some(5250) });
        let (mut button, mut background) = (stale.clone(), stale);
        button.post(&mut host, &cfg(), "c-1", &refunded, &mut t).unwrap();
        background.post(&mut host, &cfg(), "c-1", &refunded, &mut t).unwrap();
        assert_eq!(ops(&host), ["create_invoice_draft", "create_invoice_draft", "create_credit_note_draft"]);
    }

    #[test]
    fn pruning_forgets_the_oldest_orders_for_good() {
        let mut book = Book::default();
        for i in 0..MAX_ORDERS + 10 {
            let c = format!("2026-12-{:02}T{:02}:{:02}:00Z", 1 + i / 1440, (i / 60) % 24, i % 60);
            book.orders.insert(i.to_string(), Entry { c, ok: true, ..Default::default() });
        }
        book.prune();
        assert_eq!(book.orders.len(), MAX_ORDERS);
        assert!(!book.orders.contains_key("9") && book.orders.contains_key("10"));
        assert_eq!(book.floor, "2026-12-01T00:10:00Z");
        let mut old = order("9", vec![sale(10500, 1)]);
        old.created = "2026-12-01T00:09:00Z".into();
        assert!(book.ignores(&old, &cfg()));
        // Stored compactly and read back as it was.
        let back: Book = serde_json::from_value(json!(book)).unwrap();
        assert_eq!(back.orders.len(), MAX_ORDERS);
        assert!(json!(book.orders["10"]).to_string().len() < 60);

        // Saving takes in the stored book but not what pruning dropped: storage stays bounded.
        let mut host =
            Fake { saved: Some(Book { orders: back.orders.clone(), ..Default::default() }), ..Default::default() };
        let mut grown = Book::load(&mut host).unwrap();
        grown.orders.insert("new".into(), Entry { c: "2026-12-02T00:00:00Z".into(), ok: true, ..Default::default() });
        grown.finish(&mut host, &Tally::default(), Ok(())).unwrap();
        let stored = host.saved.unwrap();
        assert_eq!((stored.orders.len(), stored.floor.as_str()), (MAX_ORDERS, "2026-12-01T00:11:00Z"));
    }
}
