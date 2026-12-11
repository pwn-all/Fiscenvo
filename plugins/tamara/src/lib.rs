//! Tamara (buy now, pay later) for Fiscenvo invoices. Private: see README.md.
//!
//! A Tamara checkout lasts 30 minutes, so this is an on-demand provider (`provides.payment.on_demand`):
//! the invoice carries Fiscenvo's own pay link, and each click on it calls `payment_create` for a fresh
//! checkout for the amount due then. An order the customer completed is `approved`; the merchant must
//! authorise it within 72 hours and then capture it. `payment_status` reports `approved` and
//! `authorised` as `authorized`; Fiscenvo checks it against the amount due and only then calls
//! `payment_capture`, which authorises (if needed) and captures, and the payment is recorded once
//! Tamara says `fully_captured`.
//!
//! The optional webhook authorises an approved order at once (verified with the notification token),
//! so the 72 hours never run out while nobody opens the invoice; it records nothing itself.
//!
//! `payment_refund` refunds a captured order (`POST /payments/simplified-refund/{order_id}`) with
//! Fiscenvo's refund id as `merchant_refund_id` and `X-Idempotency-Key`, after looking for a refund
//! carrying it on the order.
//!
//! Pure functions (request building, response parsing, status mapping, the token check) are split from
//! the host calls so `cargo test` checks them without the host.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// The only currency (and country) this plugin is for.
const CURRENCY: &str = "AED";

/// API host of the `environment` setting.
fn api_host(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("api.tamara.co"),
        Some("sandbox") => Ok("api-sandbox.tamara.co"),
        _ => Err("Choose the Tamara environment (sandbox or live) on the plugin page".into()),
    }
}

/// A decimal amount with at most two decimals, positive: "1050.5" → "1050.50".
fn amount(s: &str) -> Option<String> {
    let s = s.trim();
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let frac = frac.trim_end_matches('0');
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || int.len() > 12 || !digits(int) || frac.len() > 2 || !digits(frac) {
        return None;
    }
    let cents: u64 = int.parse::<u64>().ok()? * 100 + format!("{frac:0<2}").parse::<u64>().ok()?;
    (cents > 0).then(|| format!("{}.{:02}", cents / 100, cents % 100))
}

/// Tamara's money object: the amount as a JSON number ("1050.50" → 1050.5), and the currency.
fn money(decimal: &str) -> Value {
    json!({ "amount": decimal.parse::<f64>().unwrap_or_default(), "currency": CURRENCY })
}

/// A money object Tamara sent, as a two-decimal string ("amount": 300 → "300.00").
fn read_money(m: &Value) -> Option<String> {
    let a = &m["amount"];
    a.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| format!("{f:.2}")).or_else(|| a.as_str().and_then(amount))
}

/// An order id that is safe in a URL path (Tamara uses UUIDs).
fn is_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect())
}

/// "Oasis Retail LLC" → ("Oasis Retail", "LLC"); one word is both names (Tamara asks for both).
fn split_name(name: &str) -> (String, String) {
    match name.trim().rsplit_once(' ') {
        Some((first, last)) => (first.trim().to_string(), last.to_string()),
        None => (name.trim().to_string(), name.trim().to_string()),
    }
}

/// A phone number as Tamara takes it (13 characters at most): "+971 50-123 4567" → "+971501234567".
fn phone(s: &str) -> Option<String> {
    let p: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
    (p.len() >= 9 && p.len() <= 13).then_some(p)
}

/// The emirate of a Fiscenvo address code, for Tamara's `region`.
fn emirate(code: &str) -> Option<&'static str> {
    Some(match code {
        "AUH" => "Abu Dhabi",
        "DXB" => "Dubai",
        "SHJ" => "Sharjah",
        "AJM" => "Ajman",
        "UAQ" => "Umm Al Quwain",
        "RAK" => "Ras Al Khaimah",
        "FUJ" => "Fujairah",
        _ => return None,
    })
}

/// "2024-03-01T08:00:00Z" → "01-03-2024" (Tamara's risk dates).
fn dmy(ts: &str) -> Option<String> {
    let (y, m, d) = (ts.get(0..4)?, ts.get(5..7)?, ts.get(8..10)?);
    [y, m, d].iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{d}-{m}-{y}"))
}

/// The checkout for `payment_create`'s input: the amount due on the invoice, its number, the payer as
/// frozen on it, and the pay page to come back to (`return_url`, Fiscenvo's stable link).
fn checkout_body(input: &Value, default_city: &str) -> Result<Value, String> {
    let total = input["amount"].as_str().and_then(amount).ok_or("The amount due is not a valid amount")?;
    if input["currency"].as_str() != Some(CURRENCY) {
        return Err("Tamara takes invoices in AED only".into());
    }
    let back = input["return_url"].as_str().filter(|u| u.starts_with("https://") && !u.contains(['?', '#']));
    let back = back.ok_or("Tamara is offered through the invoice's pay link only")?;
    let number = text(&input["number"], 128).ok_or("The invoice has no number")?;
    let buyer = &input["buyer"];
    let name = text(&buyer["name"], 200).ok_or("Tamara needs the customer's name on the invoice")?;
    let (first, last) = split_name(&name);
    let email = text(&buyer["email"], 128).ok_or("Tamara needs the customer's email on the invoice")?;
    let tel =
        buyer["phone"].as_str().and_then(phone).ok_or("Tamara needs the customer's mobile number on the invoice")?;
    let since = buyer["since"].as_str().and_then(dmy).ok_or("The invoice has no customer")?;
    let addr = &buyer["address"];
    let city = text(&addr["city"], 100).unwrap_or_else(|| default_city.to_string());
    let line1 = text(&addr["street"], 255).unwrap_or_else(|| city.clone());
    let line2: Vec<String> = ["building", "additional"].iter().filter_map(|k| text(&addr[*k], 120)).collect();
    let region = addr["emirate"].as_str().and_then(emirate).map_or_else(|| city.clone(), str::to_string);
    let description = text(&input["description"], 256).unwrap_or_else(|| format!("Invoice {number}"));
    let locale = if input["lang"] == "ar" { "ar_SA" } else { "en_US" };
    let mut shipping = json!({ "first_name": first, "last_name": last, "line1": line1, "line2": line2.join(", "),
                               "region": region, "city": city, "country_code": "AE", "phone_number": tel });
    if let Some(zip) = text(&addr["postal_code"], 20) {
        shipping["postal_code"] = json!(zip);
    }
    Ok(json!({
        "total_amount": money(&total), "shipping_amount": money("0"), "tax_amount": money("0"),
        "order_reference_id": number, "order_number": number,
        // One line for the whole amount due (VAT included), so the lines add up to the total.
        "items": [{ "name": description, "quantity": 1, "reference_id": number, "sku": number,
                    "unit_price": money(&total), "total_amount": money(&total) }],
        "consumer": { "first_name": first, "last_name": last, "phone_number": tel, "email": email },
        "country_code": "AE", "description": description,
        "merchant_url": {
            "success": format!("{back}?result=success"),
            "failure": format!("{back}?result=failure"),
            "cancel": format!("{back}?result=cancel")
        },
        "shipping_address": shipping, "billing_address": shipping,
        "platform": "Fiscenvo", "is_mobile": false, "locale": locale,
        // What the books know: since when the customer is on them; no order history is kept here.
        "risk_assessment": { "is_premium_customer": false, "account_creation_date": since, "total_order_count": 0,
                             "date_first_paid": null, "date_last_paid": null }
    }))
}

/// The order id and checkout page of a created checkout.
fn created(c: &Value) -> Result<(String, String), String> {
    let id = c["order_id"].as_str().filter(|i| is_id(i)).ok_or("Tamara returned no order")?;
    let url =
        c["checkout_url"].as_str().filter(|u| u.starts_with("https://")).ok_or("Tamara returned no checkout page")?;
    Ok((id.to_string(), url.to_string()))
}

/// The `payment_status` answer for a Tamara order. `approved` (to authorise) and `authorised` wait for
/// a capture; captured in full (refunded later or not) is paid, with what was captured; a partial
/// capture made elsewhere is left alone.
fn order_answer(reference: &str, o: &Value) -> Value {
    let status = o["status"].as_str().unwrap_or("new");
    let currency = o["total_amount"]["currency"].as_str().unwrap_or_default();
    let created = o["created_at"].as_str().and_then(uae_date);
    match status {
        "approved" | "authorised" => json!({ "status": "authorized", "amount": read_money(&o["total_amount"]),
                                             "currency": currency, "date": created, "reference": reference }),
        "fully_captured" | "fully_refunded" | "partially_refunded" => {
            let Some(captured) = read_money(&o["captured_amount"]).filter(|a| a != "0.00") else {
                return json!({ "status": status, "reference": reference });
            };
            let captures = o["transactions"]["captures"].as_array().map(Vec::as_slice).unwrap_or_default();
            let at = captures.iter().filter_map(|c| c["shipping_info"]["shipped_at"].as_str().and_then(uae_date)).max();
            json!({ "status": "paid", "amount": captured, "currency": currency, "date": at.or(created),
                    "reference": reference })
        }
        "new" => json!({ "status": "pending", "reference": reference }),
        other => json!({ "status": other, "reference": reference }),
    }
}

/// The capture of the authorised amount. Capturing confirms the order is fulfilled: an invoice is.
fn capture_body(reference: &str, input: &Value) -> Result<Value, String> {
    let total = input["amount"].as_str().and_then(amount).ok_or("Not a valid amount to capture")?;
    if input["currency"].as_str() != Some(CURRENCY) {
        return Err("Tamara takes AED only".into());
    }
    let now = input["now"].as_str().filter(|n| uae_date(n).is_some()).ok_or("No time given for the capture")?;
    Ok(json!({ "order_id": reference, "total_amount": money(&total),
               "shipping_info": { "shipped_at": now, "shipping_company": "Invoice (no shipment)" } }))
}

/// Whether a notification came from Tamara: `Authorization: Bearer <tamaraToken>`, an HS256 JWT signed
/// with the merchant's notification token (compared in constant time). Anything else is refused.
fn from_tamara(authorization: Option<&str>, notification_token: &str) -> bool {
    let Some(jwt) = authorization.and_then(|a| a.strip_prefix("Bearer ")).map(str::trim) else { return false };
    let mut parts = jwt.split('.');
    let (Some(h), Some(p), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let header: Value = B64URL.decode(h).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let Ok(sig) = B64URL.decode(sig) else { return false };
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(notification_token.as_bytes()) else { return false };
    mac.update(format!("{h}.{p}").as_bytes());
    header["alg"] == "HS256" && !notification_token.is_empty() && mac.verify_slice(&sig).is_ok()
}

/// The order a verified `order_approved` notification names; other events are not acted on.
fn approved_order(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    (v["event_type"] == "order_approved").then(|| v["order_id"].as_str().filter(|i| is_id(i)).map(str::to_string))?
}

/// Fiscenvo's refund id (a UUID).
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

fn answer(status: RefundStatus, reference: Option<&str>, message: Option<String>) -> RefundAnswer {
    RefundAnswer { status, refund_reference: reference.map(str::to_string), message }
}

/// The refund of `refund_id` on an order, if Tamara lists it (`transactions.refunds`, Fiscenvo's id as
/// `merchant_refund_id`, or the id an earlier answer gave as `refund_id`), as an answer: Tamara's
/// examples show `refund_status: "success"`; other values are not documented.
fn listed_refund(order: &Value, refund_id: &str, known: Option<&str>) -> Option<RefundAnswer> {
    let refunds = order["transactions"]["refunds"].as_array().map(Vec::as_slice).unwrap_or_default();
    let r = refunds
        .iter()
        .find(|r| r["merchant_refund_id"] == refund_id || (known.is_some() && r["refund_id"].as_str() == known))?;
    let id = r["refund_id"].as_str().filter(|i| !i.is_empty());
    Some(match r["refund_status"].as_str().unwrap_or_default() {
        "success" => answer(RefundStatus::Refunded, id, None),
        "failed" | "declined" | "rejected" | "canceled" | "cancelled" => {
            answer(RefundStatus::Failed, None, Some("Tamara did not make the refund".into()))
        }
        _ => answer(RefundStatus::Pending, id, None),
    })
}

/// The simplified refund: the amount as a JSON number in the order's currency, the credit note's reason
/// as the required comment, Fiscenvo's refund id as `merchant_refund_id`.
fn refund_body(amount: &str, refund_id: &str, reason: Option<&str>) -> Value {
    let comment = reason.map(str::trim).filter(|r| !r.is_empty()).unwrap_or("Refund");
    json!({ "total_amount": money(amount), "comment": comment.chars().take(255).collect::<String>(),
            "merchant_refund_id": refund_id })
}

/// The answer to Tamara's reply to a refund request (`order` read again after a 409, which Tamara
/// documents for a currency other than the order's). `Err` when it is unknown whether Tamara refunded.
fn refund_reply(status: u16, reply: &Value, refund_id: &str, order: Option<&Value>) -> Result<RefundAnswer, String> {
    if (200..300).contains(&status) {
        let done = matches!(reply["status"].as_str(), Some("fully_refunded" | "partially_refunded"));
        let id = reply["refund_id"].as_str().filter(|i| !i.is_empty());
        return Ok(answer(if done { RefundStatus::Refunded } else { RefundStatus::Pending }, id, None));
    }
    if let Some(a) = order.and_then(|o| listed_refund(o, refund_id, None)) {
        return Ok(a);
    }
    let why = reply["error"].as_str().unwrap_or("Tamara failed").to_string();
    match status {
        400 | 401 | 403 | 404 | 409 => Ok(answer(RefundStatus::Failed, None, Some(why))),
        _ => Err(why),
    }
}

/// The date in the UAE (UTC+4) of a UTC timestamp: "2026-10-05T21:14:15+00:00" → "2026-10-06". Also
/// takes "Z" and fractions of a second.
fn uae_date(ts: &str) -> Option<String> {
    let (head, tail) = (ts.get(..19)?, ts.get(19..)?);
    let tail = tail.strip_prefix('.').map_or(tail, |t| t.trim_start_matches(|c: char| c.is_ascii_digit()));
    let b = head.as_bytes();
    if !matches!(tail, "Z" | "+00:00") || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| head.get(r)?.parse::<u32>().ok();
    let (mut y, mut m, mut d, h) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?);
    if !(1..=12).contains(&m) || d == 0 || d > days_in(y, m) || h > 23 {
        return None;
    }
    if h + 4 >= 24 {
        d += 1;
        if d > days_in(y, m) {
            (d, m) = (1, m + 1);
            if m > 12 {
                (m, y) = (1, y + 1);
            }
        }
    }
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

fn days_in(y: u32, m: u32) -> u32 {
    match m {
        2 if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A refusal from Tamara for people: its status and message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
    if why.is_empty() { format!("Tamara answered {status}") } else { format!("Tamara answered {status}: {why}") }
}

struct Api {
    host: &'static str,
    token: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let host = api_host(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let token = fiscenvo::secret("api_token")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        Ok(Api { host, token: token.ok_or_else(|| Error::msg("Set the Tamara API token on the plugin page"))? })
    }

    /// A call to Tamara's API: `Err` with Tamara's reason unless it answered 2xx.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
        match self.send(method, path, body, None)? {
            (200..=299, v) => Ok(v),
            (_, v) => Err(Error::msg(v["error"].as_str().unwrap_or("Tamara failed").to_string())),
        }
    }

    /// A call and its status: the JSON body on 2xx, else `{ "error": <Tamara's reason> }`.
    fn send(&self, method: &str, path: &str, body: Option<&Value>, key: Option<&str>) -> Result<(u16, Value), Error> {
        let auth = format!("Bearer {}", self.token);
        let mut headers = vec![
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("accept", "application/json"),
        ];
        headers.extend(key.map(|k| ("x-idempotency-key", k)));
        let body = body.map(Value::to_string);
        let r = fiscenvo::http(method, &format!("https://{}{path}", self.host), &headers, body.as_deref())?;
        if !(200..300).contains(&r.status) {
            return Ok((r.status, json!({ "error": api_error(r.status, &r.body) })));
        }
        Ok((r.status, if r.body.trim().is_empty() { Value::Null } else { r.json()? }))
    }

    fn order(&self, id: &str) -> Result<Value, Error> {
        self.call("GET", &format!("/orders/{id}"), None)
    }
}

fn reference(input: &Value) -> Result<&str, Error> {
    input["reference"].as_str().filter(|r| is_id(r)).ok_or_else(|| Error::msg("Not a Tamara order id"))
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let city = text(&fiscenvo::setting("default_city")?, 100).unwrap_or_else(|| "Dubai".into());
    let body = checkout_body(&input, &city).map_err(Error::msg)?;
    let api = Api::load()?;
    let (reference, url) = created(&api.call("POST", "/checkout", Some(&body))?).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = reference(&input)?;
    Ok(Json(order_answer(reference, &Api::load()?.order(reference)?)))
}

/// Fiscenvo asks once the order passed its checks (never above the amount due): authorise an approved
/// order, capture an authorised one, and answer with the order as it is then.
#[plugin_fn]
pub fn payment_capture(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = reference(&input)?;
    let body = capture_body(reference, &input).map_err(Error::msg)?;
    let api = Api::load()?;
    let mut status = api.order(reference)?["status"].as_str().unwrap_or_default().to_string();
    if status == "approved" {
        let done = api.call("POST", &format!("/orders/{reference}/authorise"), None)?;
        status = done["status"].as_str().unwrap_or_default().to_string(); // `fully_captured` with auto-capture
    }
    if status == "authorised" {
        // Refused (captured meanwhile elsewhere): the order as read below decides.
        if let Err(e) = api.call("POST", "/payments/capture", Some(&body)) {
            fiscenvo::log("warn", &format!("capture of {reference} refused: {e}"));
        }
    }
    Ok(Json(order_answer(reference, &api.order(reference)?)))
}

/// `order_approved` from Tamara: authorise the order now (Tamara's 72-hour limit). Nothing is recorded
/// here; Fiscenvo finds and captures the order on the invoice's next check.
#[plugin_fn]
pub fn on_webhook(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let token = fiscenvo::secret("notification_token")?.unwrap_or_default();
    if !from_tamara(input["headers"]["authorization"].as_str(), token.trim()) {
        return Err(Error::msg("A notification without a valid Tamara token was ignored").into());
    }
    let Some(order) = input["body"].as_str().and_then(approved_order) else { return Ok(Json(json!({}))) };
    let api = Api::load()?;
    // The body only names the order: what Tamara's API says about it decides.
    if api.order(&order)?["status"] == "approved" {
        api.call("POST", &format!("/orders/{order}/authorise"), None)?;
    }
    Ok(Json(json!({})))
}

/// Refunds `amount` of a captured order, once per `refund_id`.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let fail = |m: &str| Ok(Json(answer(RefundStatus::Failed, None, Some(m.to_string()))));
    let Some(total) = amount(&input.amount) else { return fail("Not a valid amount to refund") };
    if !is_id(&input.reference) || !is_uuid(&input.refund_id) {
        return fail("Not a Tamara order or refund");
    }
    let (api, id) = (Api::load()?, input.reference.as_str());
    let order = api.order(id)?;
    if let Some(a) = listed_refund(&order, &input.refund_id, input.refund_reference.as_deref()) {
        return Ok(Json(a));
    }
    if input.refund_reference.is_some() {
        return Err(Error::msg("Tamara does not list this refund yet").into());
    }
    // The plugin's checkouts are in AED (`money` writes AED).
    if input.currency != CURRENCY || order["total_amount"]["currency"].as_str() != Some(CURRENCY) {
        return fail(&format!("The Tamara order is not in {}", input.currency));
    }
    let body = refund_body(&total, &input.refund_id, input.reason.as_deref());
    let path = format!("/payments/simplified-refund/{id}");
    let (status, reply) = api.send("POST", &path, Some(&body), Some(&input.refund_id))?;
    let again = if status == 409 { Some(api.order(id)?) } else { None };
    Ok(Json(refund_reply(status, &reply, &input.refund_id, again.as_ref()).map_err(Error::msg)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Value {
        json!({ "invoice_id": "0193", "number": "INV-2026-0007", "amount": "1050.5", "currency": "AED",
                "description": "Invoice INV-2026-0007", "lang": "en",
                "return_url": "https://books.example/pay/0193a/0193b/9f86d081884c7d659a2feaa0c55ad015",
                "buyer": { "name": "Mona Lisa", "email": "customer@email.com", "phone": "+971 56 602 7755",
                           "address": { "street": "Khalifa St", "building": "Tower 2", "city": "Abu Dhabi",
                                        "emirate": "AUH", "country": "AE" },
                           "since": "2024-03-01T08:00:00Z" } })
    }

    /// "Create Checkout Session" 200 example from Tamara's API reference.
    const CREATED: &str = r#"{"order_id": "f56a3123-9e23-45e4-87a2-95366d3b0bca", "checkout_id": "5ccbe4b1-890d-40b3-8a88-0b489ba8ed01", "checkout_url": "https://checkout.tamara.co/checkout/5ccbe4b1-890d-40b3-8a88-0b489ba8ed01?locale=en_US&orderId=f56a3123-9e23-45e4-87a2-95366d3b0bca", "status": "new"}"#;

    /// "Get Order Details" 200 example from Tamara's API reference (trimmed: addresses, items, extras).
    const ORDER: &str = r#"{"order_id": "9b9e1659-9562-4328-811d-f43c936b1408", "order_reference_id": "abd12331-a123-1234-4567-fbde34ae", "order_number": "A123125", "status": "new", "payment_type": "PAY_BY_INSTALMENTS", "instalments": 4, "total_amount": {"amount": 345, "currency": "SAR"}, "shipping_amount": {"amount": 0, "currency": "SAR"}, "tax_amount": {"amount": 45, "currency": "SAR"}, "captured_amount": {"amount": 0, "currency": "SAR"}, "refunded_amount": {"amount": 0, "currency": "SAR"}, "canceled_amount": {"amount": 0, "currency": "SAR"}, "paid_amount": {"amount": 0, "currency": "SAR"}, "created_at": "2026-10-05T18:14:15+00:00", "transactions": {"cancels": [], "captures": [], "refunds": []}, "processing": false}"#;

    const ID: &str = "9b9e1659-9562-4328-811d-f43c936b1408";

    /// The HS256 example from jwt.io (RFC 7519 style), signed with "your-256-bit-secret".
    const JWT: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

    #[test]
    fn amounts_and_money() {
        assert_eq!(amount("1050.5").as_deref(), Some("1050.50"));
        for bad in ["0", "-1", "1.005", "", "1,0", "1e3"] {
            assert_eq!(amount(bad), None, "{bad}");
        }
        assert_eq!(money("1050.50"), json!({ "amount": 1050.5, "currency": "AED" }));
        assert_eq!(read_money(&json!({ "amount": 300 })).as_deref(), Some("300.00"));
        assert_eq!(read_money(&json!({ "amount": 345.5 })).as_deref(), Some("345.50"));
        assert_eq!(read_money(&json!({ "amount": 0.1 })).as_deref(), Some("0.10"));
    }

    #[test]
    fn the_checkout_carries_the_invoice_and_comes_back_to_the_pay_page() {
        let b = checkout_body(&input(), "Dubai").unwrap();
        assert_eq!(b["total_amount"], json!({ "amount": 1050.5, "currency": "AED" }));
        assert_eq!(
            (b["order_reference_id"].as_str(), b["items"][0]["sku"].as_str()),
            (Some("INV-2026-0007"), Some("INV-2026-0007"))
        );
        assert_eq!(b["items"][0]["total_amount"], b["total_amount"], "the lines add up to the total");
        assert_eq!(
            b["consumer"],
            json!({ "first_name": "Mona", "last_name": "Lisa", "phone_number": "+971566027755", "email": "customer@email.com" })
        );
        assert_eq!(
            b["shipping_address"],
            json!({ "first_name": "Mona", "last_name": "Lisa", "line1": "Khalifa St", "line2": "Tower 2", "region": "Abu Dhabi",
                    "city": "Abu Dhabi", "country_code": "AE", "phone_number": "+971566027755" })
        );
        assert_eq!(
            b["merchant_url"]["cancel"],
            "https://books.example/pay/0193a/0193b/9f86d081884c7d659a2feaa0c55ad015?result=cancel"
        );
        assert_eq!((b["country_code"].as_str(), b["locale"].as_str()), (Some("AE"), Some("en_US")));
        assert_eq!(b["risk_assessment"]["account_creation_date"], "01-03-2024");
        let mut ar = input();
        ar["lang"] = json!("ar");
        ar["buyer"]["address"] = json!({});
        let b = checkout_body(&ar, "Sharjah").unwrap();
        assert_eq!((b["locale"].as_str(), b["shipping_address"]["city"].as_str()), (Some("ar_SA"), Some("Sharjah")));
    }

    #[test]
    fn a_checkout_needs_what_tamara_requires() {
        for (path, value) in [
            ("/buyer/phone", json!("12")),
            ("/buyer/phone", Value::Null),
            ("/buyer/email", Value::Null),
            ("/buyer", Value::Null),
            ("/currency", json!("SAR")),
            ("/amount", json!("0")),
            ("/return_url", Value::Null),
            ("/return_url", json!("https://books.example/pay?x=1")),
        ] {
            let mut i = input();
            *i.pointer_mut(path).unwrap() = value.clone();
            assert!(checkout_body(&i, "Dubai").is_err(), "{path} = {value}");
        }
        assert_eq!(split_name("Oasis Retail LLC"), ("Oasis Retail".into(), "LLC".into()));
        assert_eq!(split_name("Cher"), ("Cher".into(), "Cher".into()));
    }

    #[test]
    fn a_created_checkout_gives_the_order_and_its_page() {
        let c: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&c),
            Ok((
                "f56a3123-9e23-45e4-87a2-95366d3b0bca".into(),
                "https://checkout.tamara.co/checkout/5ccbe4b1-890d-40b3-8a88-0b489ba8ed01?locale=en_US&orderId=f56a3123-9e23-45e4-87a2-95366d3b0bca".into()
            ))
        );
        assert!(created(&json!({ "order_id": "../x", "checkout_url": "https://checkout.tamara.co/" })).is_err());
    }

    #[test]
    fn statuses_map_to_fiscenvo() {
        let order: Value = serde_json::from_str(ORDER).unwrap();
        assert_eq!(order_answer(ID, &order), json!({ "status": "pending", "reference": ID }));
        let with = |status: &str| {
            let mut o = order.clone();
            o["status"] = json!(status);
            o
        };
        for status in ["approved", "authorised"] {
            assert_eq!(
                order_answer(ID, &with(status)),
                json!({ "status": "authorized", "amount": "345.00", "currency": "SAR", "date": "2026-10-05", "reference": ID })
            );
        }
        // Captured (the capture response's example amount), on the day of the capture in the UAE.
        let mut captured = with("fully_captured");
        captured["captured_amount"] = json!({ "amount": 300, "currency": "SAR" });
        captured["transactions"]["captures"] = json!([{ "capture_id": "bd10fc2c-4db8-426e-a1fd-b16388d42c01",
            "total_amount": { "amount": 300, "currency": "SAR" }, "shipping_info": { "shipped_at": "2020-03-31T19:19:52.677Z", "shipping_company": "DHL" } }]);
        assert_eq!(
            order_answer(ID, &captured),
            json!({ "status": "paid", "amount": "300.00", "currency": "SAR", "date": "2020-03-31", "reference": ID })
        );
        captured["status"] = json!("fully_refunded");
        assert_eq!(order_answer(ID, &captured)["status"], "paid", "it was paid; the refund is booked separately");
        for status in ["declined", "expired", "canceled", "partially_captured", "updated"] {
            assert_eq!(order_answer(ID, &with(status))["status"], status);
        }
        assert_eq!(order_answer(ID, &with("fully_captured"))["status"], "fully_captured", "nothing captured: not paid");
    }

    #[test]
    fn captures_confirm_the_amount_at_the_given_time() {
        let i = json!({ "reference": ID, "amount": "1000.00", "currency": "AED", "now": "2026-12-11T10:00:00Z" });
        assert_eq!(
            capture_body(ID, &i).unwrap(),
            json!({ "order_id": ID, "total_amount": { "amount": 1000.0, "currency": "AED" },
                    "shipping_info": { "shipped_at": "2026-12-11T10:00:00Z", "shipping_company": "Invoice (no shipment)" } })
        );
        let mut late = i.clone();
        late.as_object_mut().unwrap().remove("now");
        assert!(capture_body(ID, &late).is_err(), "the plugin has no clock of its own");
        assert!(api_host(Some("sandbox")) == Ok("api-sandbox.tamara.co") && api_host(None).is_err());
    }

    #[test]
    fn notifications_need_tamaras_token() {
        let secret = "your-256-bit-secret";
        assert!(from_tamara(Some(&format!("Bearer {JWT}")), secret));
        assert!(!from_tamara(Some(&format!("Bearer {JWT}")), "another-secret"));
        assert!(!from_tamara(Some(JWT), secret), "only as a bearer token");
        assert!(!from_tamara(None, secret));
        assert!(!from_tamara(Some(&format!("Bearer {JWT}")), ""), "no token set: nothing is trusted");
        let (h, rest) = JWT.split_once('.').unwrap();
        let tampered = format!("Bearer {h}.{}", rest.replacen('e', "f", 1));
        assert!(!from_tamara(Some(&tampered), secret));
        // alg "none" with the same payload and no signature.
        let none =
            format!("Bearer {}.{}.", B64URL.encode(r#"{"alg":"none","typ":"JWT"}"#), rest.split('.').next().unwrap());
        assert!(!from_tamara(Some(&none), secret));
        let _ = h;
    }

    #[test]
    fn only_an_approved_order_is_acted_on() {
        // The "Order Approved" and "Order Captured" payloads from Tamara's webhook reference.
        let approved = r#"{"order_id": "4fdb781f-5e13-4ae2-9dc6-3ee49e3878a3", "order_reference_id": "4464602579098", "order_number": "90001860", "event_type": "order_approved", "data": []}"#;
        assert_eq!(approved_order(approved).as_deref(), Some("4fdb781f-5e13-4ae2-9dc6-3ee49e3878a3"));
        let captured = r#"{"order_id": "4fdb781f-5e13-4ae2-9dc6-3ee49e3878a3", "event_type": "order_captured", "data": {"capture_id": "14c594f8-84ec-4f45-8fec-6ef1e2fde2ff", "captured_amount": {"amount": 300.00, "currency": "SAR"}}}"#;
        assert_eq!(approved_order(captured), None);
        assert_eq!(approved_order(r#"{"event_type": "order_approved", "order_id": "../x"}"#), None);
        assert_eq!(approved_order("not json"), None);
    }

    #[test]
    fn dates_and_errors() {
        assert_eq!(uae_date("2026-10-05T21:14:15+00:00").as_deref(), Some("2026-10-06"));
        assert_eq!(uae_date("2023-07-04T12:07:43.000Z").as_deref(), Some("2023-07-04"));
        assert_eq!(uae_date("2026-10-05T18:14:15+03:00"), None);
        assert_eq!(dmy("2024-03-01T08:00:00Z").as_deref(), Some("01-03-2024"));
        assert_eq!(phone("+971 56-602 7755").as_deref(), Some("+971566027755"));
        assert_eq!(phone("+971 56 602 7755 ext 12"), None, "too long for Tamara");
        let body = r#"{"message": "Unsupported country-currency combination. Please reach out to your account manager for support", "errors": [{"error_code": "not_supported_country_currency"}]}"#;
        assert!(api_error(400, body).starts_with("Tamara answered 400: Unsupported country-currency"));
        assert_eq!(api_error(500, r#"{"error_code": "internal_error"}"#), "Tamara answered 500");
    }

    const RID: &str = "0193b4f2-7c1e-7a7b-9f3e-2b1c4d5e6f70";

    /// The "Fully Refunded" order example of Tamara's "Get Order Details" (its refund only), with
    /// `merchant_refund_id` as the simplified refund stores it.
    fn refunded(merchant_refund_id: Value, refund_status: &str) -> Value {
        let mut o: Value = serde_json::from_str(ORDER).unwrap();
        o["status"] = json!("fully_refunded");
        o["transactions"]["refunds"] = json!([{ "refund_id": "d7fbad89-c557-45a5-8018-d9330f47a27c",
            "capture_id": "bd10fc2c-4db8-426e-a1fd-b16388d42c01", "merchant_refund_id": merchant_refund_id,
            "refund_status": refund_status, "total_amount": { "amount": 300, "currency": "SAR" },
            "created_at": "2026-10-05T18:13:39+00:00" }]);
        o
    }

    #[test]
    fn refunds_carry_fiscenvos_id() {
        assert!(is_uuid(RID) && !is_uuid("A123-R1"));
        assert_eq!(
            refund_body("200.00", RID, Some(" Returned ")),
            json!({ "total_amount": { "amount": 200.0, "currency": "AED" }, "comment": "Returned", "merchant_refund_id": RID })
        );
        assert_eq!(refund_body("0.10", RID, None)["comment"], "Refund", "Tamara requires a comment");
        let ours = listed_refund(&refunded(json!(RID), "success"), RID, None).unwrap();
        assert_eq!(
            (ours.status, ours.refund_reference.as_deref()),
            (RefundStatus::Refunded, Some("d7fbad89-c557-45a5-8018-d9330f47a27c"))
        );
        assert!(listed_refund(&refunded(Value::Null, "success"), RID, None).is_none(), "someone else's refund");
        let known = listed_refund(&refunded(Value::Null, "success"), RID, Some("d7fbad89-c557-45a5-8018-d9330f47a27c"));
        assert_eq!(known.map(|a| a.status), Some(RefundStatus::Refunded), "the id an earlier answer gave");
        assert_eq!(
            listed_refund(&refunded(json!(RID), "processing"), RID, None).unwrap().status,
            RefundStatus::Pending
        );
        assert_eq!(listed_refund(&refunded(json!(RID), "failed"), RID, None).unwrap().status, RefundStatus::Failed);
        let order: Value = serde_json::from_str(ORDER).unwrap();
        assert!(listed_refund(&order, RID, None).is_none(), "no refunds yet");
    }

    #[test]
    fn refund_replies_map_to_fiscenvo() {
        // Shaped as the partial refund example of Tamara's "Simplified Refund" (ids made up).
        let partial = json!({ "order_id": ID, "comment": "Refund for the order 123", "refund_id": "12f8b1a3-0ce2-47a6-9d6d-3a1b4c8f0e21",
                              "capture_id": "bd10fc2c-4db8-426e-a1fd-b16388d42c01", "status": "partially_refunded",
                              "refunded_amount": { "amount": 200, "currency": "SAR" } });
        let done = refund_reply(200, &partial, RID, None).unwrap();
        assert_eq!(
            (done.status, done.refund_reference.as_deref()),
            (RefundStatus::Refunded, Some("12f8b1a3-0ce2-47a6-9d6d-3a1b4c8f0e21"))
        );
        let mut full = partial.clone();
        full["status"] = json!("fully_refunded");
        assert_eq!(refund_reply(200, &full, RID, None).unwrap().status, RefundStatus::Refunded);
        assert_eq!(refund_reply(200, &json!({}), RID, None).unwrap().status, RefundStatus::Pending);
        let over = json!({ "error": api_error(400, r#"{"message": "The refund amount is greater than refundable amount", "errors": [{"error_code": "refund_amount_greater_than_remaining_captured_amount"}]}"#) });
        let failed = refund_reply(400, &over, RID, None).unwrap();
        assert_eq!(failed.status, RefundStatus::Failed);
        assert_eq!(
            failed.message.as_deref(),
            Some("Tamara answered 400: The refund amount is greater than refundable amount")
        );
        let conflict =
            json!({ "error": api_error(409, r#"{"message": "Different currencies: AED vs SAR (greaterThan)"}"#) });
        let order: Value = serde_json::from_str(ORDER).unwrap();
        assert_eq!(refund_reply(409, &conflict, RID, Some(&order)).unwrap().status, RefundStatus::Failed);
        assert_eq!(
            refund_reply(409, &conflict, RID, Some(&refunded(json!(RID), "success"))).unwrap().status,
            RefundStatus::Refunded,
            "made already: found on the order"
        );
        assert!(refund_reply(500, &json!({ "error": "Tamara answered 500" }), RID, None).is_err());
        assert!(refund_reply(429, &json!({}), RID, None).is_err());
    }
}
