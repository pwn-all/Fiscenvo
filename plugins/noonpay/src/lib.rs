//! noon payments pay-by-link for invoices (docs/plugins/noonpay.md).
//!
//! `payment_create` initiates a `PayLink` order (`POST /payment/v1/order`, `apiOperation: INITIATE`) for the
//! amount due and returns noon's checkout page; it stays payable until the invoice's due date, and at least
//! 7 days (noon's default), through `initiationValidity`.
//! A declined card may be retried four times, and each retry is a new noon order with the same merchant
//! reference, so the reference (unique per link) is what `payment_status` reads back
//! (`GET /payment/v1/order/getbyreference/…`, the newest order of that reference). Polling is the source
//! of truth, so there is no webhook. `payment_refund` refunds the captured payment of noon's order
//! (`apiOperation: REFUND`), tagged with Fiscenvo's refund id as its `transactionReference`, which noon keeps
//! unique per order.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// API host of the `environment` setting (noon's global endpoint, the one for UAE merchants).
fn api_host(environment: Option<&str>) -> Result<&'static str, String> {
    match environment {
        Some("live") => Ok("api.noonpayments.com"),
        Some("test") => Ok("api-test.noonpayments.com"),
        _ => Err("Choose the noon payments environment (test or live) on the plugin page".into()),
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

/// A JSON number of noon's decimal amount (47.5) in minor units.
fn number_minor(v: &Value) -> Option<u64> {
    let x = v.as_f64().filter(|x| x.is_finite() && *x > 0.0)?;
    Some((x * 100.0).round() as u64)
}

/// The merchant reference of a link: the invoice number in letters, digits and hyphens (noon warns that
/// gateways may reject other characters) and the link's sequence number, so each link has its own.
fn order_reference(number: &str, seq: u64) -> String {
    let n: String =
        number.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).take(36).collect();
    let n = if n.bytes().any(|b| b.is_ascii_alphanumeric()) { n } else { "INV".into() };
    format!("{n}-{seq}")
}

fn is_reference(s: &str) -> bool {
    (1..=50).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The INITIATE request for `payment_create`'s input. noon emails nobody (no `deliveryConfiguration`):
/// Fiscenvo already sends the invoice with the link.
fn initiate_body(input: &Value, reference: &str, category: &str) -> Result<Value, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    // noon's order name: 50 characters, no leading, trailing or repeated spaces.
    let name: String =
        input["description"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = Some(name.as_str()).filter(|n| !n.is_empty()).unwrap_or("Invoice").chars().take(50).collect();
    let mut body = json!({
        "apiOperation": "INITIATE",
        "order": { "amount": amount as f64 / 100.0, "currency": currency, "name": name.trim_end(), "reference": reference,
                   "category": category, "channel": "web", "context": "PayLink" },
        "configuration": { "paymentAction": "SALE", "allowedRetries": 4, "locale": "en" }
    });
    if let Some(at) = input["now"].as_str().and_then(|now| link_expiry(now, input["due_date"].as_str())) {
        body["configuration"]["initiationValidity"] = json!(at);
    }
    Ok(body)
}

/// `initiationValidity` (UTC, `yyyy-mm-ddThh:mm:ss`): the end of the due date in the UAE (19:59:59 UTC),
/// and never sooner than noon's default of 7 days after `now` (RFC 3339 UTC).
fn link_expiry(now: &str, due: Option<&str>) -> Option<String> {
    let b = now.as_bytes();
    let utc = now.get(19..).is_some_and(|z| z == "Z" || z == "+00:00" || z.starts_with('.') && z.ends_with('Z'));
    if b.len() < 20 || b[10] != b'T' || b[13] != b':' || b[16] != b':' || !utc {
        return None;
    }
    let (mut y, mut m, mut d) = ymd(&now[..10])?;
    for _ in 0..7 {
        (y, m, d) = add_days(y, m, d, 1);
    }
    let floor = format!("{y:04}-{m:02}-{d:02}T{}", &now[11..19]);
    let due_end = due.filter(|d| ymd(d).is_some()).map(|d| format!("{d}T19:59:59"));
    Some(due_end.map_or(floor.clone(), |e| e.max(floor)))
}

/// A `YYYY-MM-DD` date.
fn ymd(s: &str) -> Option<(i64, i64, i64)> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| Some(&s[r]).filter(|t| t.bytes().all(|c| c.is_ascii_digit()))?.parse().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    ((1..=12).contains(&m) && d >= 1 && d <= days_in(y, m)).then_some((y, m, d))
}

/// noon's order id (a bigint), as `payment_status` reports it.
fn order_id(s: &str) -> Option<u64> {
    Some(s).filter(|s| (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()
}

/// Fiscenvo's refund id: a UUID, sent as the refund's `transactionReference`.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

fn failed(message: impl Into<String>) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message.into()) }
}

/// A transaction's noon identifier (`identifier`, else `id`).
fn txn_ref(t: &Value) -> Option<&str> {
    let id = t["identifier"].as_str().filter(|i| !i.is_empty()).or(t["id"].as_str())?;
    Some(id).filter(|i| (1..=64).contains(&i.len()) && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// A `REFUND` transaction as Fiscenvo's answer.
fn refund_answer(t: &Value) -> Option<RefundAnswer> {
    let id = txn_ref(t)?.to_string();
    let (status, message) = match t["status"].as_str() {
        Some("SUCCESS") => (RefundStatus::Refunded, None),
        Some("FAILURE" | "REJECTED" | "REVERSED") => {
            (RefundStatus::Failed, Some("noon payments declined the refund".into()))
        }
        _ => (RefundStatus::Pending, None), // PENDING, MARKED_FOR_REVIEW
    };
    Some(RefundAnswer { status, refund_reference: Some(id), message })
}

/// The order's `REFUND` transaction that `matches`, from `GET /payment/v1/order/{id}`.
fn refund_in(v: &Value, matches: impl Fn(&Value) -> bool) -> Option<RefundAnswer> {
    let txs = v["result"]["transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    txs.iter().filter(|t| t["type"] == "REFUND").find(|t| matches(t)).and_then(refund_answer)
}

/// The `identifier` of the captured transaction (a `SALE` or `CAPTURE`) with `cents` left to refund in
/// `currency`; noon refunds against a capture.
fn refund_target(v: &Value, currency: &str, cents: u64) -> Result<String, String> {
    if v["result"]["order"]["currency"] != currency {
        return Err(format!("The noon payments order is not in {currency}"));
    }
    let txs = v["result"]["transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut captured = txs.iter().filter(|t| {
        matches!(t["type"].as_str(), Some("SALE" | "CAPTURE"))
            && matches!(t["status"].as_str(), Some("SUCCESS" | "PARTIALLY_REFUNDED"))
    });
    let left = |t: &Value| {
        number_minor(&t["amount"]).unwrap_or(0).saturating_sub(number_minor(&t["amountRefunded"]).unwrap_or(0))
    };
    let target = captured.clone().find(|t| left(t) >= cents).or(captured.next_back());
    target
        .and_then(txn_ref)
        .map(str::to_string)
        .ok_or_else(|| "noon payments shows no captured payment to refund on this order".into())
}

/// The REFUND request: the amount as a decimal in the order's currency, against `target`, tagged with our id.
fn refund_body(order: u64, cents: u64, currency: &str, target: &str, refund_id: &str, reason: Option<&str>) -> Value {
    let mut transaction = json!({ "amount": cents as f64 / 100.0, "currency": currency,
                                  "targetTransactionIdentifier": target, "transactionReference": refund_id });
    if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        transaction["description"] = json!(r.chars().take(200).collect::<String>());
    }
    json!({ "apiOperation": "REFUND", "order": { "id": order }, "transaction": transaction })
}

/// The answer to a REFUND: its transaction; `Ok(None)` when noon already has a successful refund with our
/// reference (result code 19069: look it up); a refusal is `failed`, unless noon asks to retry or failed
/// itself (`Err`: unknown, asked again).
fn created_refund(v: &Value) -> Result<Option<RefundAnswer>, String> {
    match v["resultCode"].as_i64() {
        Some(0) => refund_answer(&v["result"]["transaction"])
            .map(Some)
            .ok_or_else(|| "noon payments returned no refund".into()),
        Some(19069) => Ok(None),
        _ => {
            let why = refused(v).unwrap_or_default();
            let class = v["classDescription"].as_str().unwrap_or_default();
            if matches!(v["actionHint"].as_str(), Some("Retry" | "System")) || class.contains("System") {
                Err(why)
            } else {
                Ok(Some(failed(why)))
            }
        }
    }
}

/// noon's refusal for people: its result code and message, never the whole body.
fn refused(v: &Value) -> Option<String> {
    let code = v["resultCode"].as_i64();
    if code == Some(0) {
        return None;
    }
    let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
    Some(format!("noon payments refused the request ({}): {why}", code.map(|c| c.to_string()).unwrap_or_default()))
}

/// The checkout page of an initiated order.
fn created(v: &Value) -> Result<String, String> {
    if let Some(e) = refused(v) {
        return Err(e);
    }
    let url = v["result"]["checkoutData"]["postUrl"].as_str().filter(|u| u.starts_with("https://"));
    url.map(str::to_string).ok_or_else(|| "noon payments returned no payment page".into())
}

/// The `payment_status` answer for the newest order of a reference: `paid` once it is captured (a SALE
/// is captured at once), reported under noon's order id so a payment is recorded once.
fn order_status(reference: &str, v: &Value) -> Result<Value, String> {
    if let Some(e) = refused(v) {
        return Err(e);
    }
    let order = &v["result"]["order"];
    if order["reference"].as_str() != Some(reference) {
        return Err("noon payments answered for another reference".into());
    }
    let status = order["status"].as_str().unwrap_or("pending");
    if !matches!(status, "CAPTURED" | "PARTIALLY_REFUNDED") {
        return Ok(json!({ "status": status.to_ascii_lowercase(), "reference": reference }));
    }
    let id = match &order["id"] {
        Value::Number(n) => n.as_u64().map(|n| n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    let txs = v["result"]["transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let at = txs
        .iter()
        .filter(|t| t["status"] == "SUCCESS" && matches!(t["type"].as_str(), Some("SALE" | "CAPTURE")))
        .filter_map(|t| t["creationTime"].as_str())
        .max();
    Ok(json!({ "status": "paid", "amount": number_minor(&order["totalCapturedAmount"]).map(decimal),
               "currency": order["currency"], "date": at.and_then(uae_date), "reference": id }))
}

/// The UAE date (UTC+4) of a timestamp "YYYY-MM-DDTHH:MM[:SS[.f]]" with "Z", "±HH:MM" or "±HHMM"
/// (noon's are UTC, "2020-06-14T08:08:37.211Z"); one without a zone is taken as UAE time.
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

/// Standard Base64 with padding (noon's `Key` header).
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n =
            (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// noon's header: `Key Base64(BusinessIdentifier.ApplicationIdentifier:ApplicationKey)`, values trimmed.
fn authorization(business: &str, app: &str, key: &str) -> String {
    format!("Key {}", base64(format!("{}.{}:{}", business.trim(), app.trim(), key.trim()).as_bytes()))
}

struct Api {
    host: &'static str,
    auth: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let host = api_host(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let text = |k: &str, label: &str| -> Result<String, Error> {
            let v = fiscenvo::setting(k)?.as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
            v.ok_or_else(|| Error::msg(format!("Set the noon payments {label} on the plugin page")))
        };
        let (business, app) = (text("business_id", "business identifier")?, text("app_id", "application identifier")?);
        let key = fiscenvo::secret("app_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let key = key.ok_or_else(|| Error::msg("Set the noon payments application key on the plugin page"))?;
        Ok(Api { host, auth: authorization(&business, &app, &key) })
    }

    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value, Error> {
        let headers = [
            ("authorization", self.auth.as_str()),
            ("content-type", "application/json"),
            ("accept", "application/json"),
        ];
        let r = fiscenvo::http(method, &format!("https://{}{path}", self.host), &headers, body)?;
        // noon answers errors as JSON with a result code, also with a 4xx status.
        match r.json() {
            Ok(v) if v["resultCode"].is_i64() => Ok(v),
            _ => Err(Error::msg(format!("noon payments answered {}", r.status))),
        }
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let api = Api::load()?;
    let category = fiscenvo::setting("category")?.as_str().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
    let category = category.ok_or_else(|| Error::msg("Set the noon payments order category on the plugin page"))?;
    let seq = fiscenvo::storage_get("seq")?.as_u64().unwrap_or(0) + 1;
    fiscenvo::storage_set("seq", json!(seq))?;
    let reference = order_reference(input["number"].as_str().unwrap_or_default(), seq);
    let body = initiate_body(&input, &reference, &category).map_err(Error::msg)?;
    let url = created(&api.call("POST", "/payment/v1/order", Some(&body.to_string()))?).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_reference(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a noon payments link reference"))?;
    let api = Api::load()?;
    let order = api.call("GET", &format!("/payment/v1/order/getbyreference/{reference}"), None)?;
    let answer = order_status(reference, &order).map_err(Error::msg)?;
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("noon payments link {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let Some(cents) = minor_units(&input.amount) else {
        return Ok(Json(failed("The refund amount is not a valid amount")));
    };
    let Some(order) = order_id(&input.reference).filter(|_| is_uuid(&input.refund_id)) else {
        return Ok(Json(failed("Not a noon payments order or refund")));
    };
    let api = Api::load()?;
    let path = format!("/payment/v1/order/{order}");
    // Any refusal of this read leaves it unknown whether an earlier ask refunded: asked again.
    let read = || -> Result<Value, Error> {
        let v = api.call("GET", &path, None)?;
        match refused(&v) {
            Some(why) => Err(Error::msg(why)),
            None => Ok(v),
        }
    };
    let v = read()?;
    // Asked again: noon already gave the refund's identifier, or holds a refund with our reference.
    if let Some(id) = input.refund_reference.as_deref() {
        let found = refund_in(&v, |t| txn_ref(t) == Some(id));
        return Ok(Json(found.ok_or_else(|| Error::msg("noon payments does not list this refund"))?));
    }
    if let Some(found) = refund_in(&v, |t| t["transactionReference"] == input.refund_id.as_str()) {
        return Ok(Json(found));
    }
    let target = match refund_target(&v, &input.currency, cents) {
        Ok(t) => t,
        Err(why) => return Ok(Json(failed(why))),
    };
    let body = refund_body(order, cents, &input.currency, &target, &input.refund_id, input.reason.as_deref());
    match created_refund(&api.call("POST", "/payment/v1/order", Some(&body.to_string()))?).map_err(Error::msg)? {
        Some(answer) => Ok(Json(answer)),
        None => {
            let found = refund_in(&read()?, |t| t["transactionReference"] == input.refund_id.as_str());
            Ok(Json(found.ok_or_else(|| Error::msg("noon payments has this refund but does not list it yet"))?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The INITIATE response of noon's "Pay by link" docs (trimmed).
    const INITIATED: &str = r#"{
        "resultCode": 0, "message": "Processed successfully", "resultClass": 0, "classDescription": "", "actionHint": "",
        "requestReference": "f22459f8-cd86-4b95-8660-c87c7c9f337d",
        "result": {
            "nextActions": "ADD_PAYMENT_INFO",
            "order": { "type": "CIT", "status": "INITIATED", "creationTime": "2025-08-10T08:11:10.8564184Z", "errorCode": 0,
                       "id": 123456789012, "amount": 73.71, "currency": "AED", "name": "Payment link 01",
                       "reference": "NPORDTEST0001", "category": "pay", "channel": "web", "context": "PayLink" },
            "configuration": { "tokenizeCc": false, "locale": "en", "paymentAction": "AUTHORIZE,SALE",
                               "initiationValidity": "2025-08-16T12:11:00", "allowedRetries": 3 },
            "business": { "id": "noonpayments", "name": "noon payments" },
            "checkoutData": { "postUrl": "https://pay.noonpayments.com/en/default/index?info=mAJQmXAeOuv9nIzA9s1zeMG8ov0MQZbfYL58T5WcDTej07wkgG2QY4Pg5Jw%3D%3D" }
        }
    }"#;

    /// The "Get order by reference" response of noon's docs (trimmed; card details as given there).
    const ORDER: &str = r#"{
        "resultCode": 0, "message": "Processed successfully", "resultClass": 0,
        "requestReference": "1022e19b-4d08-4500-aba5-0f36f8b7ba7c",
        "result": {
            "nextActions": "REFUND",
            "transactions": [
                { "type": "AUTHORIZATION", "authorizationCode": "831000", "creationTime": "2020-06-14T08:08:35.003Z",
                  "status": "SUCCESS", "id": "7458290927876406704805", "amount": 47.5, "currency": "AED" },
                { "type": "CAPTURE", "authorizationCode": "831000", "creationTime": "2020-06-14T08:08:37.211Z",
                  "status": "SUCCESS", "amountRefunded": 0.0, "id": "7458291852496424804805", "amount": 47.5,
                  "currency": "AED", "targetTransactionId": "7458290927876406704805" }
            ],
            "order": { "type": "CIT-Unscheduled", "status": "CAPTURED", "creationTime": "2020-06-14T08:07:03.767Z",
                       "totalAuthorizedAmount": 47.5, "totalCapturedAmount": 47.5, "totalRefundedAmount": 0.0,
                       "totalRemainingAmount": 0.0, "totalReversedAmount": 0.0, "totalSalesAmount": 47.5, "errorCode": 0,
                       "id": 123456789012, "amount": 50.0, "currency": "AED", "name": "Test Order",
                       "reference": "NPORDTEST0001", "category": "pay", "channel": "Web" },
            "paymentDetails": { "mode": "Card", "paymentInfo": "445653xxxxxx1096", "brand": "VISA" }
        }
    }"#;

    const REF: &str = "NPORDTEST0001";

    fn order_with(status: &str, txs: Value) -> Value {
        let mut v: Value = serde_json::from_str(ORDER).unwrap();
        v["result"]["order"]["status"] = json!(status);
        if !txs.is_null() {
            v["result"]["transactions"] = txs;
        }
        v
    }

    #[test]
    fn amounts_go_out_as_decimals() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice  INV/2026/0007 ", "buyer": { "name": "Oasis", "email": "a@b.example" } });
        let body = initiate_body(&input, "INV-2026-0007-3", "pay").unwrap();
        assert_eq!(
            body,
            json!({ "apiOperation": "INITIATE",
                    "order": { "amount": 1050.5, "currency": "AED", "name": "Invoice INV/2026/0007",
                               "reference": "INV-2026-0007-3", "category": "pay", "channel": "web", "context": "PayLink" },
                    "configuration": { "paymentAction": "SALE", "allowedRetries": 4, "locale": "en" } })
        );
        assert_eq!(body.to_string().matches("1050.5,").count(), 1, "a plain decimal: {body}");
        let small = initiate_body(&json!({ "amount": "0.07", "currency": "USD" }), "R-1", "pay").unwrap();
        assert_eq!(small["order"]["amount"].to_string(), "0.07");
        assert_eq!(small["order"]["name"], "Invoice");
        let long =
            initiate_body(&json!({ "amount": "1", "currency": "AED", "description": "x ".repeat(40) }), "R-1", "c");
        assert_eq!(long.unwrap()["order"]["name"].as_str().unwrap().len(), 49, "50 characters, no trailing space");
        assert!(initiate_body(&json!({ "amount": "1.005", "currency": "AED" }), "R-1", "c").is_err());
        assert!(initiate_body(&json!({ "amount": "10" }), "R-1", "c").is_err());
        assert_eq!(
            (number_minor(&json!(47.5)), number_minor(&json!(0.07)), number_minor(&json!(0))),
            (Some(4750), Some(7), None)
        );
    }

    #[test]
    fn each_link_has_its_own_safe_reference() {
        assert_eq!(order_reference("INV/2026/0007", 3), "INV-2026-0007-3");
        assert_eq!(order_reference("٧", 1), "INV-1");
        assert_eq!(order_reference("", 12), "INV-12");
        assert_eq!(order_reference(&"A".repeat(60), 7).len(), 38);
        assert!(is_reference(&order_reference("INV #7?", 99)));
        for bad in ["", "a/b", "a?b", "a b", "../x", &"a".repeat(51)] {
            assert!(!is_reference(bad), "{bad}");
        }
    }

    #[test]
    fn an_initiated_order_gives_its_page() {
        let v: Value = serde_json::from_str(INITIATED).unwrap();
        assert_eq!(
            created(&v).as_deref(),
            Ok(
                "https://pay.noonpayments.com/en/default/index?info=mAJQmXAeOuv9nIzA9s1zeMG8ov0MQZbfYL58T5WcDTej07wkgG2QY4Pg5Jw%3D%3D"
            )
        );
        let refused = json!({ "resultCode": 19012, "message": "Duplicate order reference", "resultClass": 19 });
        assert_eq!(
            created(&refused),
            Err("noon payments refused the request (19012): Duplicate order reference".into())
        );
        let mut plain = v;
        plain["result"]["checkoutData"]["postUrl"] = json!("http://pay.noonpayments.com/x");
        assert!(created(&plain).is_err());
    }

    #[test]
    fn only_a_captured_order_is_paid_under_its_noon_id() {
        let v: Value = serde_json::from_str(ORDER).unwrap();
        assert_eq!(
            order_status(REF, &v),
            Ok(
                json!({ "status": "paid", "amount": "47.50", "currency": "AED", "date": "2020-06-14", "reference": "123456789012" })
            )
        );
        let sale = order_with(
            "CAPTURED",
            json!([{ "type": "SALE", "status": "SUCCESS", "creationTime": "2020-06-14T20:30:00.1Z" },
                   { "type": "SALE", "status": "FAILURE", "creationTime": "2020-06-15T20:30:00Z" }]),
        );
        assert_eq!(order_status(REF, &sale).unwrap()["date"], "2020-06-15", "paid after midnight in Dubai");
        assert_eq!(order_status(REF, &order_with("PARTIALLY_REFUNDED", Value::Null)).unwrap()["status"], "paid");
        for status in ["INITIATED", "AUTHORIZED", "FAILED", "EXPIRED", "REFUNDED", "REVERSED", "PENDING", "CANCELLED"] {
            assert_eq!(
                order_status(REF, &order_with(status, Value::Null)),
                Ok(json!({ "status": status.to_ascii_lowercase(), "reference": REF }))
            );
        }
        assert!(order_status("OTHER-1", &v).is_err(), "another reference");
        assert!(order_status(REF, &json!({ "resultCode": 5021, "message": "Order not found" })).is_err());
    }

    #[test]
    fn the_key_header() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(authorization(" Biz ", "App", "k3y\n"), format!("Key {}", base64(b"Biz.App:k3y")));
        assert_eq!(api_host(Some("live")), Ok("api.noonpayments.com"));
        assert_eq!(api_host(Some("test")), Ok("api-test.noonpayments.com"));
        assert!(api_host(None).is_err(), "never live by accident");
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2020-06-14T08:08:37.211Z").as_deref(), Some("2020-06-14"));
        assert_eq!(uae_date("2025-08-10T08:11:10.8564184Z").as_deref(), Some("2025-08-10"));
        assert_eq!(uae_date("2024-02-28T21:00:00Z").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2025-12-31T20:00:00Z").as_deref(), Some("2026-01-01"));
        assert_eq!(uae_date("2025-03-01T00:30:00+05:00").as_deref(), Some("2025-02-28"));
        for bad in ["", "2025-08-10", "2025-02-30T00:00:00Z", "2025-08-10T08:11:10 UTC"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_link_lasts_until_the_due_date_and_at_least_7_days() {
        let now = "2026-12-11T20:54:33.120Z";
        assert_eq!(
            link_expiry(now, Some("2027-03-31")).as_deref(),
            Some("2027-03-31T19:59:59"),
            "end of the day in Dubai"
        );
        assert_eq!(link_expiry(now, Some("2026-12-15")).as_deref(), Some("2026-12-18T20:54:33"), "7 days at least");
        assert_eq!(link_expiry(now, None).as_deref(), Some("2026-12-18T20:54:33"));
        assert_eq!(link_expiry("2026-12-28T00:00:00Z", Some("bad")).as_deref(), Some("2027-01-04T00:00:00"));
        assert_eq!(link_expiry("2028-02-25T10:00:00+00:00", None).as_deref(), Some("2028-03-03T10:00:00"));
        for bad in ["2026-12-11T20:54:33+04:00", "2026-12-11", "", "2026-02-30T00:00:00Z"] {
            assert_eq!(link_expiry(bad, Some("2027-01-01")), None, "{bad}");
        }
        let input =
            json!({ "amount": "10", "currency": "AED", "due_date": "2027-03-31", "today": "2026-12-12", "now": now });
        assert_eq!(
            initiate_body(&input, "R-1", "pay").unwrap()["configuration"]["initiationValidity"],
            "2027-03-31T19:59:59"
        );
    }

    /// The REFUND request and responses of noon's "Refund" docs (without splits).
    const REFUNDED: &str = r#"{
        "resultCode": 0, "message": "Processed successfully", "resultClass": 0, "classDescription": "", "actionHint": "",
        "requestReference": "e71c884d-ccc9-4fa3-ba60-8d0f1b8195b2",
        "result": { "transaction": {
            "type": "REFUND", "creationTime": "2020-03-09T09:10:59.9148946Z", "status": "SUCCESS",
            "id": "5837450607836664504007", "identifier": "92859884853710102", "amount": 45.96, "currency": "AED",
            "transactionReference": "ref-001", "targetTransactionId": "5837449819556625004007",
            "targetTransactionIdentifier": "95915884685310002", "description": "Test Refund" } }
    }"#;

    const REFUSED: &str = r#"{
        "resultCode": 19019, "message": "This operation is invalid as order 123456789012 has REFUNDED state.",
        "resultClass": 60, "classDescription": "Failed BusinessViolation", "actionHint": "Caller",
        "requestReference": "fcdce59b-bca0-4128-afe1-d3a2a20f9472", "result": null
    }"#;

    const RID: &str = "0193b6e2-6c1f-7a3e-9d4b-2f1e8c7a5b10";

    fn with_identifiers() -> Value {
        let mut v: Value = serde_json::from_str(ORDER).unwrap();
        v["result"]["transactions"][0]["identifier"] = json!("91757884853710001");
        v["result"]["transactions"][1]["identifier"] = json!("95915884685310002");
        v
    }

    fn parts(a: &RefundAnswer) -> (RefundStatus, Option<&str>) {
        (a.status, a.refund_reference.as_deref())
    }

    #[test]
    fn the_refund_goes_against_the_capture_with_our_reference() {
        let v = with_identifiers();
        assert_eq!(refund_target(&v, "AED", 4596), Ok("95915884685310002".into()));
        assert!(refund_target(&v, "USD", 4596).is_err(), "another currency");
        assert_eq!(
            refund_body(123456789012, 4596, "AED", "95915884685310002", RID, Some(" Returned ")),
            json!({ "apiOperation": "REFUND", "order": { "id": 123456789012u64 },
                    "transaction": { "amount": 45.96, "currency": "AED", "targetTransactionIdentifier": "95915884685310002",
                                     "transactionReference": RID, "description": "Returned" } })
        );
        assert!(refund_body(1, 7, "AED", "x", RID, None)["transaction"].get("description").is_none());
        assert_eq!(refund_body(1, 7, "AED", "x", RID, None)["transaction"]["amount"].to_string(), "0.07");
        // Two partial captures: the one with enough left.
        let mut two = v.clone();
        two["result"]["transactions"][1]["amountRefunded"] = json!(40.0);
        let mut second = two["result"]["transactions"][1].clone();
        second["identifier"] = json!("95915884685310003");
        second["amountRefunded"] = json!(0.0);
        second["amount"] = json!(10.0);
        two["result"]["transactions"].as_array_mut().unwrap().push(second);
        assert_eq!(refund_target(&two, "AED", 1000), Ok("95915884685310003".into()));
        assert_eq!(refund_target(&two, "AED", 700), Ok("95915884685310002".into()), "7.50 left on the first");
        let mut none = v;
        none["result"]["transactions"][1]["status"] = json!("REFUNDED");
        none["result"]["transactions"][1]["type"] = json!("CAPTURE");
        assert!(refund_target(&none, "AED", 100).is_err(), "nothing captured is left");
        assert_eq!(order_id("123456789012"), Some(123456789012));
        assert_eq!((order_id("NPORDTEST0001"), order_id(""), order_id(&"1".repeat(21))), (None, None, None));
        assert!(is_uuid(RID) && !is_uuid("ref-001"));
    }

    #[test]
    fn refund_answers() {
        let ok: Value = serde_json::from_str(REFUNDED).unwrap();
        let a = created_refund(&ok).unwrap().unwrap();
        assert_eq!(parts(&a), (RefundStatus::Refunded, Some("92859884853710102")));
        let mut pending = ok.clone();
        pending["result"]["transaction"]["status"] = json!("PENDING");
        assert_eq!(
            parts(&created_refund(&pending).unwrap().unwrap()),
            (RefundStatus::Pending, Some("92859884853710102"))
        );
        let mut declined = ok.clone();
        declined["result"]["transaction"]["status"] = json!("FAILURE");
        assert_eq!(created_refund(&declined).unwrap().unwrap().status, RefundStatus::Failed);

        let no: Value = serde_json::from_str(REFUSED).unwrap();
        let f = created_refund(&no).unwrap().unwrap();
        assert_eq!(f.status, RefundStatus::Failed);
        assert_eq!(
            f.message.as_deref(),
            Some(
                "noon payments refused the request (19019): This operation is invalid as order 123456789012 has REFUNDED state."
            )
        );
        let duplicate =
            json!({ "resultCode": 19069, "message": "Duplicate transaction reference", "actionHint": "Caller" });
        assert!(created_refund(&duplicate).unwrap().is_none(), "already refunded under our reference: look it up");
        for unknown in [
            json!({ "resultCode": 5000, "message": "x", "classDescription": "Failed SystemError", "actionHint": "System" }),
            json!({ "resultCode": 7000, "message": "x", "classDescription": "Failed ExternalSystemError", "actionHint": "Retry" }),
        ] {
            assert!(created_refund(&unknown).is_err(), "{unknown}: asked again");
        }
    }

    #[test]
    fn an_earlier_refund_is_found_on_the_order() {
        let mut v = with_identifiers();
        let refund: Value = serde_json::from_str(REFUNDED).unwrap();
        let mut ours = refund["result"]["transaction"].clone();
        ours["transactionReference"] = json!(RID);
        v["result"]["transactions"].as_array_mut().unwrap().push(ours);
        let by_ref = refund_in(&v, |t| t["transactionReference"] == RID).unwrap();
        assert_eq!(parts(&by_ref), (RefundStatus::Refunded, Some("92859884853710102")));
        assert!(refund_in(&v, |t| t["transactionReference"] == "0193b6e2-0000-7a3e-9d4b-2f1e8c7a5b10").is_none());
        assert!(refund_in(&v, |t| txn_ref(t) == Some("92859884853710102")).is_some());
        assert!(refund_in(&v, |t| txn_ref(t) == Some("95915884685310002")).is_none(), "the capture is no refund");
    }
}
