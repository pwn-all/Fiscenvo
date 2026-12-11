//! Paymennt payment links for invoices (docs/plugins/paymennt.md).
//!
//! `payment_create` creates a payment link checkout (`POST /checkout/link`) for the amount due, valid for
//! 30 days, and returns its checkout id and payment page; `payment_status` reads the checkout back
//! (`GET /checkout/{id}`). Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// How long a link stays payable, in minutes (Paymennt's `expiresIn`): 30 days.
const EXPIRES_IN: u32 = 30 * 24 * 60;

/// API base of the `environment` setting.
fn api_base(environment: Option<&str>) -> Result<&'static str, String> {
    match environment {
        Some("live") => Ok("https://api.paymennt.com/mer/v2.0"),
        Some("test") => Ok("https://api.test.paymennt.com/mer/v2.0"),
        _ => Err("Choose the Paymennt environment (test or live) on the plugin page".into()),
    }
}

/// The host's decimal amount ("950.00", "1050.5") in minor units; `None` unless it is positive with at
/// most two decimals.
fn minor_units(amount: &str) -> Option<u64> {
    let (int, frac) = amount.split_once('.').unwrap_or((amount, ""));
    let frac = frac.trim_end_matches('0');
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || frac.len() > 2 || !digits(frac) {
        return None;
    }
    let cents: u64 = format!("{frac:0<2}").parse().ok()?;
    let value = int.parse::<u64>().ok()?.checked_mul(100)?.checked_add(cents)?;
    (value > 0).then_some(value)
}

fn decimal(minor: u64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// A JSON number of Paymennt's decimal amount (100.5) in minor units.
fn number_minor(v: &Value) -> Option<u64> {
    let x = v.as_f64().filter(|x| x.is_finite() && *x > 0.0)?;
    Some((x * 100.0).round() as u64)
}

/// A checkout id: digits only, so it is safe in a URL path.
fn is_checkout_id(s: &str) -> bool {
    (1..=30).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// The invoice number as Paymennt's `orderId` (shown to the customer) and the link's own `requestId`.
fn ids(number: &str, seq: u64) -> (String, String) {
    let n: String =
        number.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(40).collect();
    let n = if n.bytes().any(|b| b.is_ascii_alphanumeric()) { n } else { "INV".into() };
    (n.clone(), format!("{n}-{seq}"))
}

/// Forenames and surname: the last word is the surname.
fn split_name(name: &str) -> (String, String) {
    let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("Customer");
    match name.rsplit_once(' ') {
        Some((first, last)) => (first.trim().to_string(), last.to_string()),
        None => (name.to_string(), name.to_string()),
    }
}

/// The link checkout for `payment_create`'s input. Paymennt sends no SMS or email: Fiscenvo already sends
/// the invoice with the link.
fn link_body(input: &Value, seq: u64) -> Result<Value, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let (order_id, request_id) = ids(input["number"].as_str().unwrap_or_default(), seq);
    let description = input["description"].as_str().map(str::trim).filter(|d| !d.is_empty()).unwrap_or("Invoice");
    let mut body = json!({ "requestId": request_id, "orderId": order_id, "description": description,
                           "currency": currency, "amount": amount as f64 / 100.0, "sendSms": false, "sendEmail": false,
                           "expiresIn": EXPIRES_IN, "language": "EN" });
    // Paymennt's customer needs an email, first and last name; without an email it asks on its page.
    if let Some(email) = input["buyer"]["email"].as_str().map(str::trim).filter(|e| e.contains('@')) {
        let (first, last) = split_name(input["buyer"]["name"].as_str().unwrap_or_default());
        body["customer"] = json!({ "firstName": first, "lastName": last, "email": email });
    }
    Ok(body)
}

/// Paymennt's refusal for people, never the whole body.
fn refused(status: u16, v: &Value) -> Option<String> {
    if (200..300).contains(&status) && v["success"] == true {
        return None;
    }
    let why: String = v["error"].as_str().unwrap_or_default().chars().take(200).collect();
    Some(if why.is_empty() {
        format!("Paymennt answered {status}")
    } else {
        format!("Paymennt answered {status}: {why}")
    })
}

/// A checkout id as text: Paymennt's examples give a string, a JSON number is read too.
fn text_id(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))
}

/// The checkout id and payment page of a created link.
fn created(v: &Value) -> Option<(String, String)> {
    let id = text_id(&v["result"]["id"]).filter(|i| is_checkout_id(i))?;
    let url = v["result"]["redirectUrl"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id, url.to_string()))
}

/// The `payment_status` answer for a checkout: `paid` once Paymennt reports it paid. The date is the
/// checkout's `paidOn` (in Paymennt's checkout payload) or else the UAE date of Paymennt's answer (`seen`).
fn checkout_status(reference: &str, v: &Value, seen: Option<&str>) -> Result<Value, String> {
    let c = &v["result"];
    if text_id(&c["id"]).as_deref() != Some(reference) {
        return Err("Paymennt answered for another checkout".into());
    }
    // Paymennt writes statuses as "Paid" or "PAID", "Partially refunded" or "PARTIALLY_REFUNDED".
    let status = c["status"].as_str().unwrap_or("pending").to_ascii_uppercase().replace(' ', "_");
    if !matches!(status.as_str(), "PAID" | "PARTIALLY_REFUNDED") {
        return Ok(json!({ "status": status.to_ascii_lowercase(), "reference": reference }));
    }
    let date = c["paidOn"].as_str().and_then(uae_date).or_else(|| seen.and_then(http_date));
    Ok(json!({ "status": "paid", "amount": number_minor(&c["amount"]).map(decimal), "currency": c["currency"],
               "date": date, "reference": reference }))
}

/// The UAE date of an HTTP `Date` header ("Thu, 11 Dec 2026 21:30:00 GMT").
fn http_date(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let w: Vec<&str> = s.split_whitespace().collect();
    let [_, d, mon, y, time, "GMT"] = w.as_slice() else { return None };
    let m = MONTHS.iter().position(|x| x == mon)? + 1;
    uae_date(&format!("{y:0>4}-{m:02}-{d:0>2}T{time}Z"))
}

/// The UAE date (UTC+4) of a timestamp "YYYY-MM-DDTHH:MM[:SS[.f]]" with "Z", "±HH:MM" or "±HHMM"; one
/// without a zone is taken as UAE time.
fn uae_date(ts: &str) -> Option<String> {
    let b = ts.as_bytes();
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b' ') || b[13] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, m, d, h, min) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?);
    let mut rest = &ts[16..];
    if let Some(s) = rest.strip_prefix(':') {
        rest = s.get(2..).filter(|_| s.get(..2).is_some_and(|x| x.bytes().all(|c| c.is_ascii_digit())))?;
        if let Some(f) = rest.strip_prefix('.') {
            rest = f.trim_start_matches(|c: char| c.is_ascii_digit());
        }
    }
    let offset = match rest.as_bytes() {
        [] => 240,
        [b'Z'] => 0,
        [s @ (b'+' | b'-'), ..] => {
            let z = rest[1..].replace(':', "");
            let (zh, zm) = (z.get(0..2)?.parse::<i64>().ok()?, z.get(2..4)?.parse::<i64>().ok()?);
            if z.len() != 4 || zh > 14 || zm > 59 {
                return None;
            }
            if *s == b'+' { zh * 60 + zm } else { -(zh * 60 + zm) }
        }
        _ => return None,
    };
    if !(1..=12).contains(&m) || d < 1 || d > days_in(y, m) || h > 23 || min > 59 {
        return None;
    }
    let (y, m, d) = add_days(y, m, d, (h * 60 + min - offset + 240).div_euclid(1440));
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// The date `shift` days (-1, 0 or 1) away.
fn add_days(y: i64, m: i64, d: i64, shift: i64) -> (i64, i64, i64) {
    match shift {
        1 if d == days_in(y, m) => {
            if m == 12 {
                (y + 1, 1, 1)
            } else {
                (y, m + 1, 1)
            }
        }
        1 => (y, m, d + 1),
        -1 if d == 1 => {
            if m == 1 {
                (y - 1, 12, 31)
            } else {
                (y, m - 1, days_in(y, m - 1))
            }
        }
        -1 => (y, m, d - 1),
        _ => (y, m, d),
    }
}

fn days_in(y: i64, m: i64) -> i64 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

struct Api {
    base: &'static str,
    key: String,
    secret: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let base = api_base(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let secret = |k: &str, label: &str| -> Result<String, Error> {
            let v = fiscenvo::secret(k)?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            v.ok_or_else(|| Error::msg(format!("Set the Paymennt {label} on the plugin page")))
        };
        Ok(Api { base, key: secret("api_key", "API key")?, secret: secret("api_secret", "API secret")? })
    }

    /// A call and Paymennt's answer, with the response's `Date` header.
    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<(Value, Option<String>), Error> {
        let headers = [
            ("x-paymennt-api-key", self.key.as_str()),
            ("x-paymennt-api-secret", self.secret.as_str()),
            ("content-type", "application/json"),
            ("accept", "application/json"),
        ];
        let r = fiscenvo::http(method, &format!("{}{path}", self.base), &headers, body)?;
        let v: Value = serde_json::from_str(&r.body).unwrap_or_default();
        if let Some(e) = refused(r.status, &v) {
            return Err(Error::msg(e));
        }
        Ok((v, r.headers.get("date").cloned()))
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let api = Api::load()?;
    let seq = fiscenvo::storage_get("seq")?.as_u64().unwrap_or(0) + 1;
    fiscenvo::storage_set("seq", json!(seq))?;
    let body = link_body(&input, seq).map_err(Error::msg)?;
    let (v, _) = api.call("POST", "/checkout/link", Some(&body.to_string()))?;
    let (reference, url) = created(&v).ok_or_else(|| Error::msg("Paymennt returned no payment link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_checkout_id(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a Paymennt checkout id"))?;
    let api = Api::load()?;
    let (v, seen) = api.call("GET", &format!("/checkout/{reference}"), None)?;
    let answer = checkout_status(reference, &v, seen.as_deref()).map_err(Error::msg)?;
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("Paymennt checkout {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create payment link checkout" response from Paymennt's API reference (OpenAPI examples).
    const CREATED: &str = r#"{
        "success": true, "elapsed": 12,
        "result": {
            "id": "1653241101733169556", "displayId": "QS3IM5",
            "checkoutKey": "90ed4298f15d46df994fd1cfbbec5aa24390e811295cf8b5",
            "requestId": "ORD-1234-r1", "orderId": "ORD-1234", "currency": "AED", "amount": 100, "cashAmount": 0.0,
            "status": "PENDING", "totalRefunded": 0.0,
            "redirectUrl": "https://pay.test.paymennt.com/checkout/7a3ce540effe3c9a568a577d1f717e5267e73dc503663d4f",
            "branchId": "1601731695315563241", "branchName": "Test store"
        }
    }"#;

    const REF: &str = "1653241101733169556";

    fn checkout(changes: Value) -> Value {
        let mut v: Value = serde_json::from_str(CREATED).unwrap();
        for (k, x) in changes.as_object().unwrap() {
            v["result"][k] = x.clone();
        }
        v
    }

    #[test]
    fn the_link_carries_the_invoice() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007",
                            "buyer": { "name": "Fatima Al Zahra", "email": "fatima@oasis.example" } });
        let body = link_body(&input, 3).unwrap();
        assert_eq!(
            body,
            json!({ "requestId": "INV-2026-0007-3", "orderId": "INV-2026-0007", "description": "Invoice INV/2026/0007",
                    "currency": "AED", "amount": 1050.5, "sendSms": false, "sendEmail": false, "expiresIn": 43200,
                    "language": "EN",
                    "customer": { "firstName": "Fatima Al", "lastName": "Zahra", "email": "fatima@oasis.example" } })
        );
        let bare = link_body(&json!({ "number": "٧", "amount": "0.07", "currency": "USD", "buyer": null }), 1).unwrap();
        assert_eq!((bare["orderId"].as_str(), bare["requestId"].as_str()), (Some("INV"), Some("INV-1")));
        assert_eq!(bare["amount"].to_string(), "0.07");
        assert!(bare.get("customer").is_none(), "no email, no customer");
        assert!(link_body(&json!({ "amount": "1.005", "currency": "AED" }), 1).is_err());
        assert!(link_body(&json!({ "amount": "10", "currency": "aed" }), 1).is_err());
        assert_eq!(split_name("Oasis"), ("Oasis".into(), "Oasis".into()));
    }

    #[test]
    fn a_created_link_gives_its_checkout_and_page() {
        let v: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(refused(200, &v), None);
        assert_eq!(
            created(&v),
            Some((
                REF.into(),
                "https://pay.test.paymennt.com/checkout/7a3ce540effe3c9a568a577d1f717e5267e73dc503663d4f".into()
            ))
        );
        assert_eq!(created(&checkout(json!({ "redirectUrl": "http://pay.paymennt.com/x" }))), None);
        assert_eq!(created(&checkout(json!({ "id": "../1" }))), None);
        assert_eq!(created(&checkout(json!({ "id": 1653241101733169556u64 }))).map(|c| c.0).as_deref(), Some(REF));
        let error = json!({ "success": false, "elapsed": 3, "error": "Checkout not found for API merchant" });
        assert_eq!(refused(400, &error).as_deref(), Some("Paymennt answered 400: Checkout not found for API merchant"));
        assert_eq!(refused(500, &Value::Null).as_deref(), Some("Paymennt answered 500"));
    }

    #[test]
    fn only_a_paid_checkout_is_paid() {
        let seen = "Thu, 11 Dec 2026 21:30:00 GMT";
        assert_eq!(
            checkout_status(REF, &checkout(json!({ "status": "Paid", "amount": 1050.5 })), Some(seen)),
            Ok(
                json!({ "status": "paid", "amount": "1050.50", "currency": "AED", "date": "2026-12-12", "reference": REF })
            )
        );
        let paid_on = checkout(json!({ "status": "PAID", "paidOn": "2026-01-01T00:00:00.000Z" }));
        assert_eq!(checkout_status(REF, &paid_on, Some(seen)).unwrap()["date"], "2026-01-01", "paidOn wins");
        let refunded = checkout(json!({ "status": "Partially refunded" }));
        assert_eq!(checkout_status(REF, &refunded, Some(seen)).unwrap()["status"], "paid");
        for (status, answer) in [
            ("PENDING", "pending"),
            ("Authorized", "authorized"),
            ("Failed", "failed"),
            ("Expired", "expired"),
            ("Refunded", "refunded"),
        ] {
            assert_eq!(
                checkout_status(REF, &checkout(json!({ "status": status })), Some(seen)),
                Ok(json!({ "status": answer, "reference": REF }))
            );
        }
        assert!(checkout_status("1", &checkout(json!({})), None).is_err(), "another checkout");
        assert_eq!(checkout_status(REF, &checkout(json!({ "status": "Paid" })), None).unwrap()["date"], Value::Null);
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(http_date("Thu, 11 Dec 2026 19:59:59 GMT").as_deref(), Some("2026-12-11"));
        assert_eq!(http_date("Wed, 31 Dec 2025 20:00:00 GMT").as_deref(), Some("2026-01-01"));
        assert_eq!(http_date("Sun, 6 Nov 1994 08:49:37 GMT").as_deref(), Some("1994-11-06"));
        for bad in ["", "Thu, 11 Dec 2026 21:30:00 PST", "11 Dec 2026", "Thu, 32 Dec 2026 00:00:00 GMT"] {
            assert_eq!(http_date(bad), None, "{bad}");
        }
        assert_eq!(uae_date("2026-01-01T00:00:00.000Z").as_deref(), Some("2026-01-01"));
        assert_eq!(uae_date("2024-02-28T21:00:00.000+00:00").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2026-03-01T01:00:00.000+0800").as_deref(), Some("2026-02-28"));
        assert_eq!(uae_date("2026-02-30T00:00:00Z"), None);
    }

    #[test]
    fn environments_and_ids() {
        assert_eq!(api_base(Some("live")), Ok("https://api.paymennt.com/mer/v2.0"));
        assert_eq!(api_base(Some("test")), Ok("https://api.test.paymennt.com/mer/v2.0"));
        assert!(api_base(None).is_err(), "never live by accident");
        assert!(is_checkout_id(REF));
        for bad in ["", "12a", "../1", &"1".repeat(31)] {
            assert!(!is_checkout_id(bad), "{bad}");
        }
        assert_eq!(ids(&"A".repeat(50), 2).1.len(), 42);
    }
}
