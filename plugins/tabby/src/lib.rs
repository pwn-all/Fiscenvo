//! Tabby (buy now, pay later) for Fiscenvo invoices. Private: see README.md.
//!
//! Tabby's checkout session expires 20 minutes after it is made, so this is an on-demand provider
//! (`provides.payment.on_demand`): the invoice carries Fiscenvo's own pay link, and each click on it calls
//! `payment_create` for a fresh session for the amount due then. A finished checkout leaves the payment
//! `AUTHORIZED`: `payment_status` reports it `authorized`, Fiscenvo checks it against the amount due and
//! only then calls `payment_capture`, and records it once Tabby says `CLOSED` with the capture.
//!
//! Polling is the source of truth (Tabby's own advice: verify server-side, never trust the redirect).
//! Webhooks are not used: they would only tell the plugin, which cannot record the payment itself, and
//! Tabby leaves an authorised payment untouched for 21 days.
//!
//! `payment_refund` refunds a closed payment (`POST /api/v2/payments/{id}/refunds`) with Fiscenvo's refund
//! id as Tabby's `reference_id`, its idempotency key, after looking for a refund carrying it.
//!
//! Pure functions (request building, response parsing, status mapping) are split from the host calls
//! so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

const API: &str = "https://api.tabby.ai";
/// The only currency of the UAE merchant account this plugin is for (`api.tabby.ai`).
const CURRENCY: &str = "AED";

/// A decimal amount with at most two decimals, positive, as Tabby writes it: "1050.5" → "1050.50".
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

/// Sum of decimal amounts in cents (Tabby sends strings, "100" or "100.00").
fn cents(s: &str) -> Option<u64> {
    let a = amount(s)?;
    let (i, f) = a.split_once('.')?;
    Some(i.parse::<u64>().ok()? * 100 + f.parse::<u64>().ok()?)
}

/// A payment id that is safe in a URL path (Tabby uses UUIDs).
fn is_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// What the plugin page holds.
struct Settings {
    key: String,
    merchant_code: String,
    category: String,
    city: String,
}

/// The secret key must belong to the chosen environment: never live by accident (Tabby tells test from
/// live by the key alone, on the same host).
fn check_key(key: &str, environment: Option<&str>) -> Result<(), String> {
    match environment {
        Some("test") if key.starts_with("sk_test_") => Ok(()),
        Some("live") if key.starts_with("sk_") && !key.starts_with("sk_test_") => Ok(()),
        Some("test" | "live") => {
            Err("The Tabby secret key does not match the environment chosen on the plugin page".into())
        }
        _ => Err("Choose the Tabby environment (test or live) on the plugin page".into()),
    }
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect())
}

/// The checkout session for `payment_create`'s input: the amount due on the invoice, its number, the
/// payer as frozen on it, and the pay page to come back to (`return_url`, Fiscenvo's stable link).
fn session_body(input: &Value, s: &Settings) -> Result<Value, String> {
    let total = input["amount"].as_str().and_then(amount).ok_or("The amount due is not a valid amount")?;
    if input["currency"].as_str() != Some(CURRENCY) {
        return Err("Tabby takes invoices in AED only".into());
    }
    let back = input["return_url"].as_str().filter(|u| u.starts_with("https://") && !u.contains(['?', '#', '_']));
    let back = back.ok_or("Tabby is offered through the invoice's pay link only")?;
    let number = text(&input["number"], 100).ok_or("The invoice has no number")?;
    let buyer = &input["buyer"];
    let name = text(&buyer["name"], 255).ok_or("Tabby needs the customer's name on the invoice")?;
    let email = text(&buyer["email"], 255).ok_or("Tabby needs the customer's email on the invoice")?;
    let phone = text(&buyer["phone"], 30).ok_or("Tabby needs the customer's mobile number on the invoice")?;
    let addr = &buyer["address"];
    let city = text(&addr["city"], 255).unwrap_or_else(|| s.city.clone());
    let street: Vec<String> =
        ["building", "street", "additional"].iter().filter_map(|k| text(&addr[*k], 120)).collect();
    let street = if street.is_empty() { city.clone() } else { street.join(", ") };
    let zip = text(&addr["postal_code"], 20).unwrap_or_else(|| "00000".into());
    // When the customer was added to the books: Tabby asks since when the buyer is known.
    let since = buyer["since"].as_str().and_then(|t| t.get(..19)).filter(|t| uae_date(&format!("{t}Z")).is_some());
    let since = since.map(|t| format!("{t}Z")).ok_or("The invoice has no customer")?;
    let lang = if input["lang"] == "ar" { "ar" } else { "en" };
    let description = text(&input["description"], 255).unwrap_or_else(|| format!("Invoice {number}"));
    Ok(json!({
        "payment": {
            "amount": total, "currency": CURRENCY, "description": description,
            "buyer": { "name": name, "email": email, "phone": phone },
            "shipping_address": { "city": city, "address": street, "zip": zip },
            "order": {
                "reference_id": number, "tax_amount": "0.00", "shipping_amount": "0.00", "discount_amount": "0.00",
                // One line for the whole amount due (VAT included): Tabby wants the lines to add up to it.
                "items": [{ "reference_id": number, "title": description, "quantity": 1, "unit_price": total,
                            "discount_amount": "0.00", "category": s.category }]
            },
            "buyer_history": { "registered_since": since, "loyalty_level": 0 },
            "order_history": [],
            "meta": { "order_id": number }
        },
        "lang": lang,
        "merchant_code": s.merchant_code,
        "merchant_urls": {
            "success": format!("{back}?result=success"),
            "cancel": format!("{back}?result=cancel"),
            "failure": format!("{back}?result=failure")
        }
    }))
}

/// The payment id and checkout page of a created session; a rejection with Tabby's reason.
fn created(session: &Value) -> Result<(String, String), String> {
    if session["status"] != "created" {
        let why = session["configuration"]["products"]["installments"]["rejection_reason"].as_str();
        return Err(match why {
            Some("order_amount_too_high") => "Tabby: the amount is above this customer's limit".into(),
            Some("order_amount_too_low") => "Tabby: the amount is below Tabby's minimum".into(),
            _ => "Tabby is unable to approve this purchase".into(),
        });
    }
    let id = session["payment"]["id"].as_str().filter(|i| is_id(i)).ok_or("Tabby returned no payment")?;
    let url = session["configuration"]["available_products"]["installments"][0]["web_url"].as_str();
    let url = url.filter(|u| u.starts_with("https://")).ok_or("Tabby returned no checkout page")?;
    Ok((id.to_string(), url.to_string()))
}

/// The `payment_status` answer for a Tabby payment object (API statuses are uppercase, webhooks'
/// lowercase: compared without case). `CLOSED` with captures is paid (what was captured); `AUTHORIZED`
/// without any capture waits for one; a partial capture made elsewhere is left until Tabby closes it.
fn payment_answer(reference: &str, p: &Value) -> Value {
    let status = p["status"].as_str().unwrap_or("pending").to_ascii_lowercase();
    let captures = p["captures"].as_array().map(Vec::as_slice).unwrap_or_default();
    let captured: Option<u64> = captures.iter().map(|c| c["amount"].as_str().and_then(cents)).sum();
    let currency = p["currency"].as_str().unwrap_or_default();
    let money = |c: u64| format!("{}.{:02}", c / 100, c % 100);
    match (status.as_str(), captured) {
        ("closed", Some(c)) if c > 0 => {
            let at = captures.iter().filter_map(|c| c["created_at"].as_str()).max().or(p["closed_at"].as_str());
            json!({ "status": "paid", "amount": money(c), "currency": currency, "date": at.and_then(uae_date),
                    "reference": reference })
        }
        ("closed", _) => json!({ "status": "closed", "reference": reference }),
        ("authorized", Some(0)) => {
            let total = p["amount"].as_str().and_then(amount);
            json!({ "status": "authorized", "amount": total, "currency": currency,
                    "date": p["created_at"].as_str().and_then(uae_date), "reference": reference })
        }
        ("authorized", _) => json!({ "status": "partially_captured", "reference": reference }),
        ("created", _) => json!({ "status": "pending", "reference": reference }),
        (other, _) => json!({ "status": other, "reference": reference }),
    }
}

/// The capture of the whole authorised amount. The idempotency key comes from the payment, not the
/// clock: a retry (or a second Fiscenvo instance) never captures twice.
fn capture_body(reference: &str, input: &Value) -> Result<Value, String> {
    let total = input["amount"].as_str().and_then(amount).ok_or("Not a valid amount to capture")?;
    if input["currency"].as_str() != Some(CURRENCY) {
        return Err("Tabby takes AED only".into());
    }
    Ok(json!({ "amount": total, "reference_id": format!("capture-{reference}"), "tax_amount": "0.00",
               "shipping_amount": "0.00", "discount_amount": "0.00" }))
}

/// Fiscenvo's refund id (a UUID).
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The refund of `refund_id` on a payment, if Tabby lists it: Fiscenvo's id is the refund's
/// `reference_id`; an id from an earlier answer (`known`) matches too.
fn our_refund(payment: &Value, refund_id: &str, known: Option<&str>) -> Option<String> {
    let refunds = payment["refunds"].as_array().map(Vec::as_slice).unwrap_or_default();
    let ours =
        refunds.iter().find(|r| r["reference_id"] == refund_id || (known.is_some() && r["id"].as_str() == known));
    ours.map(|r| r["id"].as_str().unwrap_or(refund_id).to_string())
}

/// The refund request: the amount as Tabby writes it, Fiscenvo's refund id as the idempotency key.
fn refund_body(amount: &str, refund_id: &str, reason: Option<&str>) -> Value {
    let mut body = json!({ "amount": amount, "reference_id": refund_id });
    if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        body["reason"] = json!(r.chars().take(255).collect::<String>());
    }
    body
}

fn answer(status: RefundStatus, reference: Option<&str>, message: Option<String>) -> RefundAnswer {
    RefundAnswer { status, refund_reference: reference.map(str::to_string), message }
}

/// The answer to Tabby's reply to a refund request (`payment` read again after a 409, which Tabby gives
/// when the refund is unavailable: disputed, or perhaps made already). Refunds are made at once: one
/// listed is `refunded`. `Err` when it is unknown whether Tabby refunded (asked again later).
fn refund_reply(status: u16, reply: &Value, refund_id: &str, payment: Option<&Value>) -> Result<RefundAnswer, String> {
    let listed = if (200..300).contains(&status) { Some(reply) } else { payment };
    if let Some(id) = listed.and_then(|p| our_refund(p, refund_id, None)) {
        return Ok(answer(RefundStatus::Refunded, Some(&id), None));
    }
    let why = reply["error"].as_str().unwrap_or("Tabby failed").to_string();
    match status {
        200..=299 => Ok(answer(RefundStatus::Pending, None, None)),
        400 | 401 | 403 | 404 | 409 => Ok(answer(RefundStatus::Failed, None, Some(why))),
        _ => Err(why),
    }
}

/// The date in the UAE (UTC+4) of a UTC timestamp: "2021-09-14T21:08:54Z" → "2021-09-15". Also takes
/// fractions of a second and "+00:00".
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

/// A refusal from Tabby for people: its status and error text, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why: String = v["error"].as_str().or(v["errorType"].as_str()).unwrap_or_default().chars().take(200).collect();
    if why.is_empty() { format!("Tabby answered {status}") } else { format!("Tabby answered {status}: {why}") }
}

fn settings() -> Result<Settings, Error> {
    let key = fiscenvo::secret("secret_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Tabby secret key on the plugin page"))?;
    check_key(&key, fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let merchant_code = fiscenvo::setting("merchant_code")?.as_str().map(str::trim).unwrap_or_default().to_string();
    if merchant_code.is_empty() {
        return Err(Error::msg("Set the Tabby merchant code on the plugin page"));
    }
    let or = |v: Value, default: &str| text(&v, 100).unwrap_or_else(|| default.to_string());
    Ok(Settings {
        key,
        merchant_code,
        category: or(fiscenvo::setting("category")?, "Services"),
        city: or(fiscenvo::setting("default_city")?, "Dubai"),
    })
}

/// A call to Tabby's API: the status and the JSON body.
fn call(key: &str, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), Error> {
    let auth = format!("Bearer {key}");
    let headers =
        [("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = body.map(Value::to_string);
    let r = fiscenvo::http(method, &format!("{API}{path}"), &headers, body.as_deref())?;
    if !(200..300).contains(&r.status) {
        return Ok((r.status, json!({ "error": api_error(r.status, &r.body) })));
    }
    Ok((r.status, r.json()?))
}

fn ok((status, v): (u16, Value)) -> Result<Value, Error> {
    if (200..300).contains(&status) {
        Ok(v)
    } else {
        Err(Error::msg(v["error"].as_str().unwrap_or("Tabby failed").to_string()))
    }
}

fn reference(input: &Value) -> Result<&str, Error> {
    input["reference"].as_str().filter(|r| is_id(r)).ok_or_else(|| Error::msg("Not a Tabby payment id"))
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let s = settings()?;
    let body = session_body(&input, &s).map_err(Error::msg)?;
    let session = ok(call(&s.key, "POST", "/api/v2/checkout", Some(&body))?)?;
    let (reference, url) = created(&session).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = reference(&input)?;
    let s = settings()?;
    let payment = ok(call(&s.key, "GET", &format!("/api/v2/payments/{reference}"), None)?)?;
    Ok(Json(payment_answer(reference, &payment)))
}

/// Fiscenvo asks once the authorised payment passed its checks (never above the amount due).
#[plugin_fn]
pub fn payment_capture(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = reference(&input)?;
    let body = capture_body(reference, &input).map_err(Error::msg)?;
    let s = settings()?;
    let path = format!("/api/v2/payments/{reference}");
    let (status, captured) = call(&s.key, "POST", &format!("{path}/captures"), Some(&body))?;
    // Refused (already closed by a capture elsewhere, or locked): what the payment says now decides.
    let payment = if (200..300).contains(&status) { captured } else { ok(call(&s.key, "GET", &path, None)?)? };
    Ok(Json(payment_answer(reference, &payment)))
}

/// Refunds `amount` of a closed (captured) payment, once per `refund_id`.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let fail = |m: &str| Ok(Json(answer(RefundStatus::Failed, None, Some(m.to_string()))));
    let Some(total) = amount(&input.amount) else { return fail("Not a valid amount to refund") };
    if !is_id(&input.reference) || !is_uuid(&input.refund_id) {
        return fail("Not a Tabby payment or refund");
    }
    let (s, path) = (settings()?, format!("/api/v2/payments/{}", input.reference));
    let payment = ok(call(&s.key, "GET", &path, None)?)?;
    if let Some(id) = our_refund(&payment, &input.refund_id, input.refund_reference.as_deref()) {
        return Ok(Json(answer(RefundStatus::Refunded, Some(&id), None)));
    }
    if input.refund_reference.is_some() {
        return Err(Error::msg("Tabby does not list this refund yet").into());
    }
    if payment["currency"].as_str() != Some(input.currency.as_str()) {
        return fail(&format!("The Tabby payment is not in {}", input.currency));
    }
    let body = refund_body(&total, &input.refund_id, input.reason.as_deref());
    let (status, reply) = call(&s.key, "POST", &format!("{path}/refunds"), Some(&body))?;
    let again = if status == 409 { Some(ok(call(&s.key, "GET", &path, None)?)?) } else { None };
    Ok(Json(refund_reply(status, &reply, &input.refund_id, again.as_ref()).map_err(Error::msg)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            key: "sk_test_x".into(),
            merchant_code: "ae_store".into(),
            category: "Services".into(),
            city: "Dubai".into(),
        }
    }

    fn input() -> Value {
        json!({ "invoice_id": "0193", "number": "INV-2026-0007", "amount": "1050.5", "currency": "AED",
                "description": "Invoice INV-2026-0007", "lang": "ar",
                "return_url": "https://books.example/pay/0193a/0193b/9f86d081884c7d659a2feaa0c55ad015",
                "buyer": { "name": "Oasis Retail LLC", "email": "otp.success@tabby.ai", "phone": "+971500000001",
                           "address": { "street": "Sheikh Zayed Rd", "building": "Tower 2", "city": "Dubai", "country": "AE" },
                           "since": "2024-03-01T00:00:00.123456Z" } })
    }

    /// The session response from Tabby's "Session creation payload model" (trimmed).
    const CREATED: &str = r#"{
        "id": "e5f9d6c8-1a2b-4c3d-9e8f-0a1b2c3d4e5f",
        "status": "created",
        "payment": { "id": "01a04380-64b8-8432-a20f-904a48584390", "created_at": "2026-01-20T09:12:00Z",
                     "status": "CREATED", "is_test": true, "amount": "100.00", "currency": "AED" },
        "configuration": {
            "available_products": { "installments": [{
                "web_url": "https://checkout.tabby.ai/?sessionId=e5f9d6c8&apiKey=pk_test_1&product=installments",
                "qr_code": "https://api.tabby.ai/api/v2/checkout/e5f9d6c8/hpp_link_qr?product_type=installments" }] },
            "products": { "installments": { "type": "installments", "is_available": true, "rejection_reason": null } }
        },
        "merchant": { "name": "Your store name" }
    }"#;

    /// The webhook payload example from Tabby's "Payment webhooks" page, as the payment object reads.
    const CLOSED: &str = r#"{
        "id": "string", "created_at": "2021-09-14T13:08:54Z", "expires_at": "2022-09-14T13:08:54Z",
        "closed_at": "2021-09-14T13:09:45Z", "status": "closed", "is_test": false, "is_expired": false,
        "amount": "100", "currency": "SAR", "order": { "reference_id": "string" },
        "captures": [{ "id": "string", "amount": "100", "created_at": "2021-09-14T13:09:45Z", "reference_id": "string" }],
        "refunds": [{ "id": "string", "amount": "100", "created_at": "2021-09-14T14:14:02Z", "reference_id": "string", "reason": "string" }],
        "meta": { "order_id": null, "customer": null }, "token": "string"
    }"#;

    const ID: &str = "01a04380-64b8-8432-a20f-904a48584390";

    #[test]
    fn amounts_are_decimal_strings() {
        assert_eq!(amount("1050.5").as_deref(), Some("1050.50"));
        assert_eq!(amount("100").as_deref(), Some("100.00"));
        assert_eq!(amount("950.500").as_deref(), Some("950.50"), "trailing zeros of a Decimal");
        for bad in ["0", "0.00", "-1", "1.005", "", ".5", "1,000.00", "1e3", "1234567890123"] {
            assert_eq!(amount(bad), None, "{bad}");
        }
        assert_eq!(cents("100"), Some(10000));
    }

    #[test]
    fn keys_match_their_environment() {
        assert!(check_key("sk_test_abc", Some("test")).is_ok());
        assert!(check_key("sk_abc", Some("live")).is_ok());
        assert!(check_key("sk_test_abc", Some("live")).is_err(), "a test key never runs as live");
        assert!(check_key("sk_abc", Some("test")).is_err());
        assert!(check_key("pk_test_abc", Some("test")).is_err(), "the public key is not the secret one");
        assert!(check_key("sk_test_abc", None).is_err());
    }

    #[test]
    fn the_session_carries_the_invoice_and_comes_back_to_the_pay_page() {
        let body = session_body(&input(), &settings()).unwrap();
        let p = &body["payment"];
        assert_eq!((p["amount"].as_str(), p["currency"].as_str()), (Some("1050.50"), Some("AED")));
        assert_eq!(
            p["buyer"],
            json!({ "name": "Oasis Retail LLC", "email": "otp.success@tabby.ai", "phone": "+971500000001" })
        );
        assert_eq!(
            p["shipping_address"],
            json!({ "city": "Dubai", "address": "Tower 2, Sheikh Zayed Rd", "zip": "00000" })
        );
        assert_eq!(p["order"]["reference_id"], "INV-2026-0007");
        assert_eq!(p["order"]["items"][0]["unit_price"], "1050.50", "the lines add up to the amount");
        assert_eq!(p["order"]["items"][0]["category"], "Services");
        assert_eq!(p["buyer_history"]["registered_since"], "2024-03-01T00:00:00Z");
        assert_eq!((body["lang"].as_str(), body["merchant_code"].as_str()), (Some("ar"), Some("ae_store")));
        assert_eq!(
            body["merchant_urls"]["success"],
            "https://books.example/pay/0193a/0193b/9f86d081884c7d659a2feaa0c55ad015?result=success"
        );
        // No address on the invoice: the default city.
        let mut bare = input();
        bare["buyer"]["address"] = json!({ "country": "AE" });
        let p = session_body(&bare, &settings()).unwrap();
        assert_eq!(p["payment"]["shipping_address"], json!({ "city": "Dubai", "address": "Dubai", "zip": "00000" }));
    }

    #[test]
    fn a_session_needs_what_tabby_requires() {
        for (path, value) in [
            ("/buyer/phone", Value::Null),
            ("/buyer/email", json!("")),
            ("/buyer", Value::Null),
            ("/currency", json!("USD")),
            ("/amount", json!("1.005")),
            ("/return_url", Value::Null),
            ("/return_url", json!("http://books.example/pay/x")),
            ("/return_url", json!("https://books.example/pay/x_y")),
        ] {
            let mut i = input();
            *i.pointer_mut(path).unwrap() = value.clone();
            assert!(session_body(&i, &settings()).is_err(), "{path} = {value}");
        }
    }

    #[test]
    fn a_created_session_gives_the_payment_and_its_page() {
        let s: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&s),
            Ok((
                ID.into(),
                "https://checkout.tabby.ai/?sessionId=e5f9d6c8&apiKey=pk_test_1&product=installments".into()
            ))
        );
        let rejected = json!({ "status": "rejected", "configuration": { "available_products": {},
                               "products": { "installments": { "rejection_reason": "order_amount_too_high" } } } });
        assert_eq!(created(&rejected), Err("Tabby: the amount is above this customer's limit".into()));
        let mut odd = s.clone();
        odd["payment"]["id"] = json!("../x");
        assert!(created(&odd).is_err());
    }

    #[test]
    fn statuses_map_to_fiscenvo() {
        let closed: Value = serde_json::from_str(CLOSED).unwrap();
        assert_eq!(
            payment_answer(ID, &closed),
            json!({ "status": "paid", "amount": "100.00", "currency": "SAR", "date": "2021-09-14", "reference": ID }),
            "captured, then refunded: it was paid (the refund is booked separately)"
        );
        let mut authorized = closed.clone();
        authorized["status"] = json!("AUTHORIZED");
        authorized["captures"] = json!([]);
        authorized["created_at"] = json!("2021-09-14T20:08:54Z");
        assert_eq!(
            payment_answer(ID, &authorized),
            json!({ "status": "authorized", "amount": "100.00", "currency": "SAR", "date": "2021-09-15", "reference": ID })
        );
        let mut partial = closed.clone();
        partial["status"] = json!("AUTHORIZED");
        assert_eq!(payment_answer(ID, &partial)["status"], "partially_captured");
        let mut cancelled = closed.clone();
        cancelled["captures"] = json!([]);
        assert_eq!(payment_answer(ID, &cancelled)["status"], "closed", "closed without a capture: cancelled");
        for (tabby, ours) in [("CREATED", "pending"), ("REJECTED", "rejected"), ("EXPIRED", "expired")] {
            assert_eq!(payment_answer(ID, &json!({ "status": tabby }))["status"], ours);
        }
    }

    #[test]
    fn captures_are_whole_and_idempotent() {
        let i = json!({ "reference": ID, "amount": "1000.00", "currency": "AED", "now": "2026-12-11T10:00:00Z" });
        assert_eq!(
            capture_body(ID, &i).unwrap(),
            json!({ "amount": "1000.00", "reference_id": format!("capture-{ID}"), "tax_amount": "0.00",
                    "shipping_amount": "0.00", "discount_amount": "0.00" })
        );
        assert!(capture_body(ID, &json!({ "amount": "1000", "currency": "SAR" })).is_err());
        assert!(is_id(ID) && !is_id("../payments") && !is_id(""));
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2021-09-14T13:09:45Z").as_deref(), Some("2021-09-14"));
        assert_eq!(uae_date("2021-09-14T20:00:00.123Z").as_deref(), Some("2021-09-15"));
        assert_eq!(uae_date("2025-12-31T23:59:59+00:00").as_deref(), Some("2026-01-01"));
        for bad in ["2021-09-14", "2021-09-14T13:09:45+04:00", "2021-02-30T00:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_name_the_reason_only() {
        let body = r#"{"status":"error","errorType":"bad_data","error":"could not capture not authorized payments"}"#;
        assert_eq!(api_error(400, body), "Tabby answered 400: could not capture not authorized payments");
        assert_eq!(
            api_error(401, r#"{"status":"error","errorType":"not_authorized"}"#),
            "Tabby answered 401: not_authorized"
        );
        assert_eq!(api_error(500, "<html>"), "Tabby answered 500");
    }

    const RID: &str = "0193b4f2-7c1e-7a7b-9f3e-2b1c4d5e6f70";

    /// The payment object a refund returns (Tabby's "Refund a payment": the payment with its `refunds`).
    fn refunded(reference_id: &str) -> Value {
        let mut p: Value = serde_json::from_str(CLOSED).unwrap();
        p["refunds"] = json!([{ "id": "8d7c1f30-5b2a-4c1e-9f0d-3a2b1c0d9e8f", "amount": "250.00",
                                "created_at": "2021-09-14T14:14:02Z", "reference_id": reference_id, "reason": "Returned" }]);
        p
    }

    #[test]
    fn refunds_carry_fiscenvos_id_as_the_idempotency_key() {
        assert!(is_uuid(RID) && !is_uuid("refund idempotency key"));
        assert_eq!(
            refund_body("250.00", RID, Some("  Returned goods ")),
            json!({ "amount": "250.00", "reference_id": RID, "reason": "Returned goods" })
        );
        assert_eq!(refund_body("0.50", RID, None), json!({ "amount": "0.50", "reference_id": RID }));
        let p = refunded(RID);
        assert_eq!(our_refund(&p, RID, None).as_deref(), Some("8d7c1f30-5b2a-4c1e-9f0d-3a2b1c0d9e8f"));
        assert_eq!(our_refund(&refunded("another"), RID, None), None, "someone else's refund");
        assert_eq!(
            our_refund(&refunded("another"), RID, Some("8d7c1f30-5b2a-4c1e-9f0d-3a2b1c0d9e8f")).as_deref(),
            Some("8d7c1f30-5b2a-4c1e-9f0d-3a2b1c0d9e8f"),
            "the id an earlier answer gave"
        );
        assert_eq!(our_refund(&json!({ "refunds": [{ "id": "x" }] }), RID, None), None);
    }

    #[test]
    fn refund_replies_map_to_fiscenvo() {
        let done = refund_reply(200, &refunded(RID), RID, None).unwrap();
        assert_eq!(
            (done.status, done.refund_reference.as_deref()),
            (RefundStatus::Refunded, Some("8d7c1f30-5b2a-4c1e-9f0d-3a2b1c0d9e8f"))
        );
        assert_eq!(refund_reply(200, &refunded("other"), RID, None).unwrap().status, RefundStatus::Pending);
        // Tabby's documented refusals, as `call` hands them on.
        let bad = json!({ "error": api_error(400, r#"{"status":"error","errorType":"bad_data","error":"can not refund payment that has no captures and not closed"}"#) });
        let failed = refund_reply(400, &bad, RID, None).unwrap();
        assert_eq!(failed.status, RefundStatus::Failed);
        assert_eq!(
            failed.message.as_deref(),
            Some("Tabby answered 400: can not refund payment that has no captures and not closed")
        );
        let disputed = json!({ "error": api_error(409, r#"{"status":"error","errorType":"conflict","error":"payment is disputed"}"#) });
        let closed: Value = serde_json::from_str(CLOSED).unwrap();
        assert_eq!(refund_reply(409, &disputed, RID, Some(&closed)).unwrap().status, RefundStatus::Failed);
        assert_eq!(
            refund_reply(409, &disputed, RID, Some(&refunded(RID))).unwrap().status,
            RefundStatus::Refunded,
            "made already: found on the payment"
        );
        assert!(refund_reply(500, &json!({ "error": "Tabby answered 500" }), RID, None).is_err());
        assert!(refund_reply(429, &json!({}), RID, None).is_err());
    }
}
