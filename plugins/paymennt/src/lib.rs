//! Paymennt payment links for invoices (docs/plugins/paymennt.md).
//!
//! `payment_create` creates a payment link checkout (`POST /checkout/link`) for the amount due, valid for
//! 7 days (Paymennt's maximum), and returns its checkout id and payment page; `payment_status` reads the
//! checkout back (`GET /checkout/{id}`); `payment_refund` refunds it (`POST /checkout/{id}/refund`).
//! Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// How long a link stays payable, in minutes (Paymennt's `expiresIn`): 7 days, the most Paymennt's API
/// reference allows for a link checkout (15 to 10,080), so the invoice's due date cannot lengthen it.
const EXPIRES_IN: u32 = 7 * 24 * 60;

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

// Refunds: Paymennt's refund (`POST /checkout/{id}/refund`) answers with the checkout and its
// `totalRefunded`; a refund has no id of its own and no documented idempotency. So the plugin marks
// `refund_<refund_id>` in its storage before asking and keeps Paymennt's answer there once it has one:
// asked again, it repeats that answer. When the answer never came, it is not known whether Paymennt
// refunded, and a grown total proves nothing (another refund of the checkout, or one made by hand, grows
// it too), so the refund stays pending for an admin to check in the Paymennt dashboard; never sent twice.

/// Fiscenvo's refund id (a UUID).
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// What an earlier ask about this refund left in storage: Paymennt's answer, or (sent, the answer lost,
/// also a 1.1.0 marker) `pending` for an admin to check; `None` when it was never sent.
fn earlier(marker: &Value, checkout: &str) -> Option<RefundAnswer> {
    if marker.is_null() {
        return None;
    }
    Some(serde_json::from_value(marker["answer"].clone()).unwrap_or_else(|_| {
        let why = format!(
            "Paymennt's answer to this refund was lost, so it is not known whether Paymennt made it: check checkout {checkout} in the Paymennt dashboard"
        );
        answer(RefundStatus::Pending, None, Some(why))
    }))
}

/// Why a checkout cannot be refunded as asked, if so (statuses as `checkout_status` reads them).
fn not_refundable(checkout: &Value, currency: &str) -> Option<String> {
    let c = &checkout["result"];
    if c["currency"].as_str() != Some(currency) {
        return Some(format!("The Paymennt payment is not in {currency}"));
    }
    let status = c["status"].as_str().unwrap_or_default().to_ascii_uppercase().replace(' ', "_");
    (!matches!(status.as_str(), "PAID" | "PARTIALLY_REFUNDED"))
        .then(|| format!("Paymennt cannot refund a checkout that is {}", status.to_ascii_lowercase()))
}

/// The refund request: Paymennt's API reference takes everything as query parameters; its PHP client
/// sends amount and currency in the body, so they go both ways.
fn refund_request(checkout: &str, amount: u64, currency: &str, note: &str, refund_id: &str) -> (String, Value) {
    let q = |s: &str| -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    let path = format!(
        "/checkout/{checkout}/refund?amount={}&currency={currency}&note={}&referenceId={refund_id}",
        decimal(amount),
        q(note)
    );
    (path, json!({ "amount": amount as f64 / 100.0, "currency": currency }))
}

/// The answer to Paymennt's reply to a refund request: done, refused (nothing refunded) or `Err` when
/// it is unknown whether Paymennt refunded (asked again later).
fn refund_reply(status: u16, v: &Value, refund_id: &str) -> Result<RefundAnswer, String> {
    match refused(status, v) {
        None => Ok(answer(RefundStatus::Refunded, Some(refund_id), None)),
        Some(why) if matches!(status, 400 | 401 | 403 | 404) => Ok(answer(RefundStatus::Failed, None, Some(why))),
        Some(why) => Err(why),
    }
}

fn answer(status: RefundStatus, reference: Option<&str>, message: Option<String>) -> RefundAnswer {
    RefundAnswer { status, refund_reference: reference.map(str::to_string), message }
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

    /// A call: the status, Paymennt's answer and the response's `Date` header.
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<(u16, Value, Option<String>), Error> {
        let headers = [
            ("x-paymennt-api-key", self.key.as_str()),
            ("x-paymennt-api-secret", self.secret.as_str()),
            ("content-type", "application/json"),
            ("accept", "application/json"),
        ];
        let r = fiscenvo::http(method, &format!("{}{path}", self.base), &headers, body)?;
        Ok((r.status, serde_json::from_str(&r.body).unwrap_or_default(), r.headers.get("date").cloned()))
    }

    /// A call and Paymennt's answer, with the response's `Date` header; `Err` unless it succeeded.
    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<(Value, Option<String>), Error> {
        let (status, v, date) = self.send(method, path, body)?;
        if let Some(e) = refused(status, &v) {
            return Err(Error::msg(e));
        }
        Ok((v, date))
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

#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let fail = |m: &str| Ok(Json(answer(RefundStatus::Failed, None, Some(m.to_string()))));
    let Some(amount) = minor_units(&input.amount) else { return fail("Not a valid amount to refund") };
    if !is_checkout_id(&input.reference) || !is_uuid(&input.refund_id) {
        return fail("Not a Paymennt checkout or refund");
    }
    let (checkout, slot) = (input.reference.as_str(), format!("refund_{}", input.refund_id));
    if let Some(known) = earlier(&fiscenvo::storage_get(&slot)?, checkout) {
        return Ok(Json(known));
    }
    let api = Api::load()?;
    let (v, _) = api.call("GET", &format!("/checkout/{checkout}"), None)?;
    if let Some(why) = not_refundable(&v, &input.currency) {
        return fail(&why);
    }
    let note = input.reason.as_deref().map(str::trim).filter(|r| !r.is_empty()).unwrap_or("Refund");
    let note: String = note.chars().take(200).collect();
    let (path, body) = refund_request(checkout, amount, &input.currency, &note, &input.refund_id);
    // shortcut: markers are never pruned (about 60 bytes each in the 256 KiB storage), prune by age once
    // a company makes thousands of Paymennt refunds. Written first: asked again, it is never sent twice.
    fiscenvo::storage_set(&slot, json!({ "sent": true }))?;
    let (status, v, _) = api.send("POST", &path, Some(&body.to_string()))?;
    let reply = refund_reply(status, &v, &input.refund_id).map_err(Error::msg)?;
    fiscenvo::storage_set(&slot, json!({ "answer": reply }))?;
    Ok(Json(reply))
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
                    "currency": "AED", "amount": 1050.5, "sendSms": false, "sendEmail": false, "expiresIn": 10080,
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

    const RID: &str = "0193b4f2-7c1e-7a7b-9f3e-2b1c4d5e6f70";

    #[test]
    fn refund_ids_are_uuids() {
        assert!(is_uuid(RID) && !is_uuid("0193b4f2-7c1e-7a7b-9f3e-2b1c4d5e6f7") && !is_uuid(&RID.replace('-', "x")));
    }

    #[test]
    fn asked_again_a_refund_is_never_sent_twice_nor_guessed_from_the_total() {
        assert!(earlier(&Value::Null, REF).is_none(), "never sent: send it");
        // Paymennt's answer was kept: repeated as it was.
        let done = refund_reply(200, &checkout(json!({ "totalRefunded": 1500.5 })), RID).unwrap();
        let kept = earlier(&json!({ "answer": done }), REF).unwrap();
        assert_eq!((kept.status, kept.refund_reference.as_deref()), (RefundStatus::Refunded, Some(RID)));
        let refused = json!({ "success": false, "error": "Amount exceeds the refundable amount" });
        let no = refund_reply(400, &refused, RID).unwrap();
        assert_eq!(earlier(&json!({ "answer": no }), REF).unwrap().status, RefundStatus::Failed);
        // Sent with its answer lost (and 1.1.0's bare refunded total): pending for an admin, whatever the
        // total says now, as another refund of the checkout would have grown it as well.
        for lost in [json!({ "sent": true }), json!(10000)] {
            let a = earlier(&lost, REF).unwrap();
            assert_eq!((a.status, a.refund_reference), (RefundStatus::Pending, None), "{lost}");
            assert!(a.message.unwrap().contains(&format!("check checkout {REF} in the Paymennt dashboard")));
        }
    }

    #[test]
    fn only_a_paid_checkout_in_the_currency_is_refunded() {
        assert_eq!(not_refundable(&checkout(json!({ "status": "Paid" })), "AED"), None);
        assert_eq!(not_refundable(&checkout(json!({ "status": "Partially refunded" })), "AED"), None);
        assert_eq!(
            not_refundable(&checkout(json!({ "status": "Paid" })), "USD").as_deref(),
            Some("The Paymennt payment is not in USD")
        );
        assert_eq!(
            not_refundable(&checkout(json!({ "status": "Refunded" })), "AED").as_deref(),
            Some("Paymennt cannot refund a checkout that is refunded")
        );
        assert!(not_refundable(&checkout(json!({})), "AED").is_some(), "PENDING");
    }

    #[test]
    fn the_refund_request_follows_the_api_reference() {
        let (path, body) = refund_request(REF, 150050, "AED", "Out of stock / نفد", RID);
        assert_eq!(
            path,
            format!(
                "/checkout/{REF}/refund?amount=1500.50&currency=AED&note=Out%20of%20stock%20%2F%20%D9%86%D9%81%D8%AF&referenceId={RID}"
            )
        );
        assert_eq!(body, json!({ "amount": 1500.5, "currency": "AED" }));
    }

    #[test]
    fn refund_replies_map_to_fiscenvo() {
        let ok = checkout(json!({ "status": "Partially refunded", "totalRefunded": 1500.5 }));
        let done = refund_reply(200, &ok, RID).unwrap();
        assert_eq!((done.status, done.refund_reference.as_deref()), (RefundStatus::Refunded, Some(RID)));
        let refused = json!({ "success": false, "elapsed": 3, "error": "Insufficient balance" });
        let failed = refund_reply(400, &refused, RID).unwrap();
        assert_eq!(failed.status, RefundStatus::Failed);
        assert_eq!(failed.message.as_deref(), Some("Paymennt answered 400: Insufficient balance"));
        assert!(refund_reply(500, &Value::Null, RID).is_err(), "unknown: asked again");
        assert!(refund_reply(200, &json!({ "success": false }), RID).is_err());
        assert!(refund_reply(429, &refused, RID).is_err());
    }
}
