//! Paymob UAE payment links for invoices (docs/plugins/paymob.md).
//!
//! `payment_create` creates a QuickLink (`POST /api/ecommerce/payment-links`) for the amount due, without an
//! expiry date, so it stays payable until it is paid or cancelled; its Paymob order id is the reference.
//! `payment_status` asks the transaction inquiry (`POST /api/ecommerce/orders/transaction_inquiry`) for the
//! last transaction of that order. `payment_refund` refunds the order's payment
//! (`POST /api/acceptance/void_refund/refund`, with the secret key). Polling is the source of truth, so there
//! is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// Paymob's UAE region; test and live use the same host (the mode follows the integration id and `is_live`).
const API: &str = "https://uae.paymob.com";
const BOUNDARY: &str = "fiscenvo-paymob-7Hn2c9Qx4LmW";

/// `is_live` for the `environment` setting; there is no default, so a live account is never used by accident.
fn is_live(environment: Option<&str>) -> Result<bool, String> {
    match environment {
        Some("live") => Ok(true),
        Some("test") => Ok(false),
        _ => Err("Choose the Paymob environment (test or live) on the plugin page".into()),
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

/// A Paymob order id: digits only, so it is safe in a request.
fn is_order_id(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// The QuickLink form for `payment_create`'s input. Paymob takes no currency: the integration's currency
/// (AED) applies, so any other is refused. No email or phone is sent: Paymob would message the customer,
/// and Fiscenvo already sends the invoice with the link.
fn link_fields(input: &Value, integration: &str, live: bool) -> Result<Vec<(&'static str, String)>, String> {
    let cents = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    if input["currency"] != "AED" {
        return Err("Paymob UAE links are in AED; this invoice is in another currency".into());
    }
    let mut fields = vec![
        ("amount_cents", cents.to_string()),
        ("payment_methods", integration.to_string()),
        ("is_live", live.to_string()),
    ];
    if let Some(d) = input["description"].as_str().map(str::trim).filter(|d| !d.is_empty()) {
        fields.push(("description", d.to_string()));
    }
    if let Some(n) = input["buyer"]["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
        fields.push(("full_name", n.to_string()));
    }
    Ok(fields)
}

/// `multipart/form-data` with text fields only; line breaks are dropped so no value can end its part.
fn multipart(fields: &[(&str, String)]) -> String {
    let mut body = String::new();
    for (name, value) in fields {
        let value: String = value.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        body.push_str(&format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"));
    }
    body.push_str(&format!("--{BOUNDARY}--\r\n"));
    body
}

/// The order id (the reference to check) and the payment link of a created QuickLink.
fn created(link: &Value) -> Option<(String, String)> {
    let order = match &link["order"] {
        Value::Number(n) => n.as_u64()?.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let url = link["client_url"].as_str().filter(|u| u.starts_with("https://"))?;
    is_order_id(&order).then(|| (order, url.to_string()))
}

/// The `payment_status` answer for the order's last transaction: `paid` once it succeeded and was neither
/// voided nor refunded. In the live environment a test transaction never counts.
fn transaction_status(reference: &str, t: &Value, live: bool) -> Result<Value, String> {
    let order = &t["order"]["id"];
    if !order.is_null() && order.as_u64().map(|o| o.to_string()) != Some(reference.to_string()) {
        return Err("Paymob answered for another order".into());
    }
    let flag = |k: &str| t[k].as_bool() == Some(true);
    let status = if flag("is_voided") || flag("is_void") {
        "voided"
    } else if flag("is_refunded") || flag("is_refund") {
        "refunded"
    } else if flag("pending") || !flag("success") {
        if t["success"] == false && t["pending"] == false { "failed" } else { "pending" }
    } else if flag("is_auth") {
        "authorized" // an authorisation still to be captured in Paymob's dashboard
    } else if live && t["is_live"] == false {
        "test"
    } else {
        "paid"
    };
    if status != "paid" {
        return Ok(json!({ "status": status, "reference": reference }));
    }
    let at = t["paid_at"].as_str().or(t["created_at"].as_str());
    Ok(json!({ "status": "paid", "amount": t["amount_cents"].as_u64().map(decimal), "currency": t["currency"],
               "date": at.and_then(uae_date), "reference": reference }))
}

/// The UAE date (UTC+4) of a timestamp "YYYY-MM-DDTHH:MM[:SS[.f]]" with "Z", "±HH:MM" or "±HHMM", or
/// without a zone: Paymob then gives the region's local time, which for `uae.paymob.com` is UAE time.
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

/// A refusal from Paymob for people: its status and message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why = v["detail"].as_str().or(v["message"].as_str()).unwrap_or_default();
    let why: String = why.chars().take(200).collect();
    if why.is_empty() { format!("Paymob answered {status}") } else { format!("Paymob answered {status}: {why}") }
}

/// Fiscenvo's refund id: a UUID.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

fn failed(message: impl Into<String>) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message.into()) }
}

/// A transaction id (a number, or digits in a string).
fn txn_id(v: &Value) -> Option<String> {
    let id = match v {
        Value::Number(n) => n.as_u64()?.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    is_order_id(&id).then_some(id)
}

/// The id of the transaction to refund, given the order's last transaction: after a refund that is the
/// refund itself, whose `parent_transaction` is the payment.
fn payment_of(last: &Value) -> Option<String> {
    if last["is_refund"] == true { txn_id(&last["parent_transaction"]) } else { txn_id(&last["id"]) }
}

/// Checks that `t` is a settled payment in `currency` that Paymob can refund.
fn refundable(t: &Value, currency: &str, live: bool) -> Result<(), String> {
    let flag = |k: &str| t[k] == true;
    if !flag("success")
        || flag("pending")
        || flag("is_auth")
        || flag("is_voided")
        || flag("is_void")
        || flag("is_refund")
    {
        return Err("Paymob shows no settled payment to refund on this order".into());
    }
    if live && t["is_live"] == false {
        return Err("This Paymob order was a test payment".into());
    }
    if t["currency"] != currency {
        return Err(format!("The Paymob payment is not in {currency}"));
    }
    Ok(())
}

/// A refund transaction (the refund call's answer or `GET /api/acceptance/transactions/{id}`) as
/// Fiscenvo's answer.
fn refund_answer(t: &Value) -> Option<RefundAnswer> {
    let id = txn_id(&t["id"])?;
    let (status, message) = if t["pending"] == true {
        (RefundStatus::Pending, None)
    } else if t["success"] == true {
        (RefundStatus::Refunded, None)
    } else {
        let why: String = t["data"]["message"].as_str().unwrap_or("declined").chars().take(200).collect();
        (RefundStatus::Failed, Some(format!("Paymob refused the refund: {why}")))
    };
    Some(RefundAnswer { status, refund_reference: Some(id), message })
}

/// What Paymob had before our refund was asked for (stored first, as Paymob has no idempotency key and
/// no merchant reference on refunds): the payment's refunded total and the order's last transaction.
fn marker(payment: &Value, last: &Value) -> Value {
    json!({ "refunded": payment["refunded_amount_cents"].as_u64().unwrap_or(0), "last": txn_id(&last["id"]) })
}

/// Whether our refund already happened, against the marker written before it was first asked for: a new
/// refund of the same payment and amount as the order's last transaction (any state), or the payment's
/// refunded total grown by at least our amount (refunded, its id unknown).
fn earlier_refund(m: &Value, payment_id: &str, payment: &Value, last: &Value, cents: u64) -> Option<RefundAnswer> {
    let new_last = txn_id(&last["id"]) != m["last"].as_str().map(str::to_string);
    if new_last
        && last["is_refund"] == true
        && txn_id(&last["parent_transaction"]).as_deref() == Some(payment_id)
        && last["amount_cents"].as_u64() == Some(cents)
    {
        return refund_answer(last);
    }
    let before = m["refunded"].as_u64()?;
    (payment["refunded_amount_cents"].as_u64()? >= before + cents).then_some(RefundAnswer {
        status: RefundStatus::Refunded,
        refund_reference: None,
        message: None,
    })
}

/// The answer to the refund call: the refund transaction; a 4xx refusal is `failed` (nothing was made),
/// anything else unknown (`Err`: asked again).
fn created_refund(status: u16, body: &str) -> Result<RefundAnswer, String> {
    if (200..300).contains(&status) {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        return refund_answer(&v).ok_or_else(|| "Paymob returned no refund transaction".into());
    }
    if (400..500).contains(&status) && status != 409 && status != 429 {
        return Ok(failed(api_error(status, body)));
    }
    Err(api_error(status, body))
}

/// An auth token for the API key (they last an hour; one per call is enough at Fiscenvo's pace).
fn token() -> Result<String, Error> {
    let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Paymob API key on the plugin page"))?;
    let headers = [("content-type", "application/json"), ("accept", "application/json")];
    let body = json!({ "api_key": key }).to_string();
    let r = fiscenvo::http("POST", &format!("{API}/api/auth/tokens"), &headers, Some(&body))?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(format!("{} (check the API key)", api_error(r.status, &r.body))));
    }
    let token = r.json()?["token"].as_str().map(str::to_string);
    token.ok_or_else(|| Error::msg("Paymob returned no auth token"))
}

/// A Paymob API call with the auth token; `Err` unless it answers 200 with JSON.
fn get_json(method: &str, path: &str, token: &str, body: Option<&str>) -> Result<Value, Error> {
    let bearer = format!("Bearer {token}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let r = fiscenvo::http(method, &format!("{API}{path}"), &headers, body)?;
    if r.status != 200 {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok(r.json()?)
}

fn live() -> Result<bool, Error> {
    is_live(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let live = live()?;
    let integration =
        fiscenvo::setting("integration_id")?.as_str().map(str::trim).filter(|i| is_order_id(i)).map(str::to_string);
    let integration =
        integration.ok_or_else(|| Error::msg("Set the Paymob integration ID (digits only) on the plugin page"))?;
    let body = multipart(&link_fields(&input, &integration, live).map_err(Error::msg)?);
    let bearer = format!("Bearer {}", token()?);
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", content_type.as_str()), ("accept", "application/json")];
    let r = fiscenvo::http("POST", &format!("{API}/api/ecommerce/payment-links"), &headers, Some(&body))?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)).into());
    }
    let (reference, url) = created(&r.json()?).ok_or_else(|| Error::msg("Paymob returned no payment link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_order_id(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a Paymob order id"))?;
    let live = live()?;
    let token = token()?;
    let bearer = format!("Bearer {token}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = json!({ "auth_token": token, "order_id": reference }).to_string();
    let r = fiscenvo::http("POST", &format!("{API}/api/ecommerce/orders/transaction_inquiry"), &headers, Some(&body))?;
    // shortcut: an order nobody has tried to pay yet is assumed to answer 404 (not documented by Paymob).
    if r.status == 404 {
        return Ok(Json(json!({ "status": "pending", "reference": reference })));
    }
    if r.status != 200 {
        return Err(Error::msg(api_error(r.status, &r.body)).into());
    }
    let answer = transaction_status(reference, &r.json()?, live).map_err(Error::msg)?;
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("Paymob order {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let Some(cents) = minor_units(&input.amount) else {
        return Ok(Json(failed("The refund amount is not a valid amount")));
    };
    if !is_order_id(&input.reference) || !is_uuid(&input.refund_id) {
        return Ok(Json(failed("Not a Paymob order or refund")));
    }
    let token = token()?;
    // Asked again about a refund Paymob already gave an id for: read it, never create another.
    if let Some(id) = input.refund_reference.as_deref() {
        let id = Some(id).filter(|i| is_order_id(i)).ok_or_else(|| Error::msg("Not a Paymob refund id"))?;
        let t = get_json("GET", &format!("/api/acceptance/transactions/{id}"), &token, None)?;
        return Ok(Json(refund_answer(&t).ok_or_else(|| Error::msg("Paymob returned no transaction"))?));
    }
    let ask = json!({ "auth_token": token, "order_id": input.reference }).to_string();
    let last = get_json("POST", "/api/ecommerce/orders/transaction_inquiry", &token, Some(&ask))?;
    let payment_id = payment_of(&last).ok_or_else(|| Error::msg("Paymob returned no payment for this order"))?;
    let payment = if txn_id(&last["id"]).as_deref() == Some(payment_id.as_str()) {
        last.clone()
    } else {
        get_json("GET", &format!("/api/acceptance/transactions/{payment_id}"), &token, None)?
    };
    // A refund asked for earlier may have reached Paymob with its answer lost: compare with what it had then.
    // shortcut: markers are never pruned (about 80 bytes each in the 256 KiB storage), prune by age when a
    // company refunds thousands of payments.
    let key = format!("refund_{}", input.refund_id);
    let before = fiscenvo::storage_get(&key)?;
    if !before.is_null()
        && let Some(found) = earlier_refund(&before, &payment_id, &payment, &last, cents)
    {
        return Ok(Json(found));
    }
    if let Err(why) = refundable(&payment, &input.currency, live()?) {
        return Ok(Json(failed(why)));
    }
    let secret = fiscenvo::secret("secret_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let Some(secret) = secret else {
        return Ok(Json(failed("Set the Paymob secret key on the plugin page to refund through Paymob")));
    };
    fiscenvo::storage_set(&key, marker(&payment, &last))?;
    let auth = format!("Token {secret}");
    let headers =
        [("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = json!({ "transaction_id": payment_id.parse::<u64>()?, "amount_cents": cents }).to_string();
    let r = fiscenvo::http("POST", &format!("{API}/api/acceptance/void_refund/refund"), &headers, Some(&body))?;
    Ok(Json(created_refund(r.status, &r.body).map_err(Error::msg)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create QuickLink" response from Paymob's docs (Postman collection "V2 QuickLink API").
    const CREATED: &str = r#"{
        "id": 47116,
        "client_info": { "full_name": "test", "email": "test@test.com", "phone_number": "+01234567891" },
        "reference_id": "3583783ABZXB",
        "amount_cents": 1400,
        "state": "created",
        "description": null,
        "created_at": "2024-02-27T15:43:39.110295+04:00",
        "expires_at": "2024-07-25T18:58:57+04:00",
        "paid_at": null,
        "client_url": "https://accept.paymob.com/flash/?type=new&token=LRR2c214N0NOalpYbkI0Y05wODFueSttUT09X28xcWhLM2FZNGlWdWpiWlp0WUlFeVE9PQ",
        "origin": 2,
        "merchant_staff_tag": null,
        "payment_link_image": null,
        "order": 193111
    }"#;

    /// "Retrieve Transaction With Order ID" response from Paymob's docs (trimmed; card details as given there).
    const INQUIRY: &str = r#"{
        "id": 477136036, "pending": false, "amount_cents": 10000, "success": true, "is_auth": false,
        "is_capture": false, "is_standalone_payment": true, "is_voided": false, "is_refunded": false,
        "is_3d_secure": true, "integration_id": 4723313,
        "order": { "id": 544056382, "created_at": "2026-06-11T15:00:45.757820", "amount_cents": 10000,
                   "currency": "EGP", "paid_amount_cents": 10000, "payment_status": "PAID" },
        "created_at": "2026-06-11T15:01:10.019751",
        "paid_at": "2026-06-11T15:01:29.735745",
        "currency": "EGP",
        "source_data": { "pan": "2346", "type": "card", "sub_type": "MasterCard" },
        "is_void": false, "is_refund": false, "error_occured": false, "is_live": false,
        "refunded_amount_cents": 0, "is_captured": false
    }"#;

    const REF: &str = "544056382";

    fn inquiry(changes: Value) -> Value {
        let mut v: Value = serde_json::from_str(INQUIRY).unwrap();
        for (k, x) in changes.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }

    #[test]
    fn amounts_go_out_in_cents() {
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("950.000"), Some(95000));
        assert_eq!(minor_units("0.07"), Some(7));
        for bad in ["1.005", "0", "-1", "1,000.00", "", ".5", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!((decimal(10000), decimal(5)), ("100.00".into(), "0.05".into()));
    }

    #[test]
    fn the_link_form_carries_the_amount_due_only() {
        let input = json!({ "number": "INV-7", "amount": "1050.5", "currency": "AED", "description": "Invoice INV-7",
                            "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" } });
        let fields = link_fields(&input, "4723313", false).unwrap();
        assert_eq!(
            fields,
            vec![
                ("amount_cents", "105050".to_string()),
                ("payment_methods", "4723313".to_string()),
                ("is_live", "false".to_string()),
                ("description", "Invoice INV-7".to_string()),
                ("full_name", "Oasis Retail LLC".to_string()),
            ],
            "no email or phone: Paymob would message the customer"
        );
        let bare = json!({ "amount": "10", "currency": "AED", "buyer": null });
        assert_eq!(link_fields(&bare, "1", true).unwrap().len(), 3);
        assert_eq!(link_fields(&bare, "1", true).unwrap()[2], ("is_live", "true".to_string()));
        assert!(
            link_fields(&json!({ "amount": "10", "currency": "USD" }), "1", true).is_err(),
            "the integration is AED"
        );
        assert!(link_fields(&json!({ "amount": "1.001", "currency": "AED" }), "1", true).is_err());
    }

    #[test]
    fn multipart_parts_cannot_be_broken_out_of() {
        let body = multipart(&[("amount_cents", "100".into()), ("full_name", format!("A\r\n--{BOUNDARY}--\r\nB"))]);
        assert_eq!(
            body,
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"amount_cents\"\r\n\r\n100\r\n\
                 --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"full_name\"\r\n\r\nA--{BOUNDARY}--B\r\n\
                 --{BOUNDARY}--\r\n"
            )
        );
        assert_eq!(body.matches("\r\n--").count(), 2, "two part boundaries and the closing one only");
    }

    #[test]
    fn a_created_link_gives_its_order_and_url() {
        let link: Value = serde_json::from_str(CREATED).unwrap();
        let (order, url) = created(&link).unwrap();
        assert_eq!(order, "193111");
        assert!(url.starts_with("https://accept.paymob.com/flash/"));
        let mut plain = link.clone();
        plain["client_url"] = json!("http://uae.paymob.com/x");
        assert_eq!(created(&plain), None);
        let mut no_order = link;
        no_order["order"] = Value::Null;
        assert_eq!(created(&no_order), None);
    }

    #[test]
    fn only_a_settled_success_is_paid() {
        let paid = inquiry(json!({ "currency": "AED", "order": { "id": 544056382 } }));
        assert_eq!(
            transaction_status(REF, &paid, false),
            Ok(
                json!({ "status": "paid", "amount": "100.00", "currency": "AED", "date": "2026-06-11", "reference": REF })
            )
        );
        for (change, status) in [
            (json!({ "pending": true }), "pending"),
            (json!({ "success": false }), "failed"),
            (json!({ "is_voided": true }), "voided"),
            (json!({ "is_refunded": true }), "refunded"),
            (json!({ "is_auth": true }), "authorized"),
        ] {
            assert_eq!(transaction_status(REF, &inquiry(change), false).unwrap()["status"], status);
        }
        assert_eq!(
            transaction_status(REF, &inquiry(json!({})), true).unwrap()["status"],
            "test",
            "live never counts a test"
        );
        assert_eq!(transaction_status(REF, &inquiry(json!({ "is_live": true })), true).unwrap()["status"], "paid");
        assert!(transaction_status("1", &paid, false).is_err(), "another order's transaction");
        assert_eq!(transaction_status(REF, &json!({}), false).unwrap()["status"], "pending");
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2026-06-11T15:01:29.735745").as_deref(), Some("2026-06-11"), "already local");
        assert_eq!(uae_date("2024-10-02T16:33:32.502448+04:00").as_deref(), Some("2024-10-02"));
        assert_eq!(uae_date("2024-10-02T20:00:00Z").as_deref(), Some("2024-10-03"));
        assert_eq!(uae_date("2024-12-31T19:59:59.1Z").as_deref(), Some("2024-12-31"));
        assert_eq!(uae_date("2024-12-31T20:00:00Z").as_deref(), Some("2025-01-01"));
        assert_eq!(uae_date("2024-03-01T01:00:00+0800").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2025-01-01T03:00:00+08:00").as_deref(), Some("2024-12-31"));
        for bad in ["", "2026-06-11", "2026-13-01T00:00:00", "2026-02-30T00:00:00", "2026-06-11T15:01:29 GST", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_and_environments() {
        assert_eq!(
            api_error(400, r#"{ "message": "Reference ID already exists." }"#),
            "Paymob answered 400: Reference ID already exists."
        );
        assert_eq!(
            api_error(401, r#"{ "detail": "incorrect credentials" }"#),
            "Paymob answered 401: incorrect credentials"
        );
        assert_eq!(api_error(502, "<html>"), "Paymob answered 502");
        assert_eq!((is_live(Some("live")), is_live(Some("test"))), (Ok(true), Ok(false)));
        assert!(is_live(None).is_err(), "never live by accident");
        assert!(is_order_id(REF) && !is_order_id("12a") && !is_order_id("") && !is_order_id(&"1".repeat(21)));
    }

    /// "Refund Transaction" response of Paymob's docs (trimmed; `parent_transaction` is the refunded payment).
    const REFUND: &str = r#"{
        "id": 579305, "pending": false, "amount_cents": 1000, "success": true, "is_auth": false, "is_capture": false,
        "is_standalone_payment": true, "is_voided": false, "is_refunded": false, "is_3d_secure": false,
        "integration_id": 158, "profile_id": 106, "has_parent_transaction": true,
        "created_at": "2024-10-03T21:03:33.057183+04:00", "currency": "EGP", "api_source": "OTHER", "source_id": -1,
        "is_void": false, "is_refund": true, "error_occured": false, "is_live": false, "is_captured": false,
        "updated_at": "2024-10-03T21:03:34.541820+04:00", "owner": 211, "parent_transaction": 574588
    }"#;

    const RID: &str = "0193b6e2-6c1f-7a3e-9d4b-2f1e8c7a5b10";

    fn parts(a: &RefundAnswer) -> (RefundStatus, Option<&str>) {
        (a.status, a.refund_reference.as_deref())
    }

    #[test]
    fn the_payment_to_refund() {
        let paid = inquiry(json!({ "currency": "AED" }));
        assert_eq!(payment_of(&paid).as_deref(), Some("477136036"));
        let refund: Value = serde_json::from_str(REFUND).unwrap();
        assert_eq!(payment_of(&refund).as_deref(), Some("574588"), "after a refund, its parent");
        let mut as_text = refund.clone();
        as_text["parent_transaction"] = json!("574588");
        assert_eq!(payment_of(&as_text).as_deref(), Some("574588"));
        assert_eq!(refundable(&paid, "AED", false), Ok(()));
        assert!(refundable(&paid, "USD", false).is_err(), "another currency");
        assert!(refundable(&paid, "AED", true).is_err(), "a test payment in live");
        assert_eq!(refundable(&inquiry(json!({ "currency": "AED", "is_live": true })), "AED", true), Ok(()));
        for change in [
            json!({ "pending": true }),
            json!({ "success": false }),
            json!({ "is_auth": true }),
            json!({ "is_voided": true }),
            json!({ "is_refund": true }),
        ] {
            let mut t = inquiry(change.clone());
            t["currency"] = json!("AED");
            assert!(refundable(&t, "AED", false).is_err(), "{change}");
        }
        assert!(is_uuid(RID) && !is_uuid("579305") && !is_uuid(&RID.replace('-', "0")));
    }

    #[test]
    fn refund_answers() {
        let refund: Value = serde_json::from_str(REFUND).unwrap();
        assert_eq!(parts(&refund_answer(&refund).unwrap()), (RefundStatus::Refunded, Some("579305")));
        let mut pending = refund.clone();
        pending["pending"] = json!(true);
        assert_eq!(parts(&refund_answer(&pending).unwrap()), (RefundStatus::Pending, Some("579305")));
        let mut declined = refund.clone();
        declined["success"] = json!(false);
        declined["data"] = json!({ "message": "Do not honour" });
        let d = refund_answer(&declined).unwrap();
        assert_eq!(
            (d.status, d.message.as_deref()),
            (RefundStatus::Failed, Some("Paymob refused the refund: Do not honour"))
        );

        assert_eq!(parts(&created_refund(200, REFUND).unwrap()), (RefundStatus::Refunded, Some("579305")));
        let too_much = r#"{ "message": "Requested Refund Amount is greater than the maximum refund amount permissible. Maximum Refund Amount is EGP 100.0" }"#;
        let no = created_refund(400, too_much).unwrap();
        assert_eq!(no.status, RefundStatus::Failed);
        assert!(no.message.unwrap().starts_with("Paymob answered 400: Requested Refund Amount is greater"));
        assert_eq!(created_refund(401, r#"{ "detail": "Invalid token." }"#).unwrap().status, RefundStatus::Failed);
        for unknown in [500, 502, 409, 429] {
            assert!(created_refund(unknown, "<html>").is_err(), "{unknown}: asked again");
        }
        assert!(created_refund(200, "{}").is_err(), "no refund transaction: asked again");
    }

    #[test]
    fn an_earlier_refund_is_found_against_the_marker() {
        let mut payment = inquiry(json!({ "currency": "AED", "refunded_amount_cents": 2000 }));
        payment["id"] = json!(574588);
        let m = marker(&payment, &payment);
        assert_eq!(m, json!({ "refunded": 2000, "last": "574588" }));
        // Nothing happened since: create (again).
        assert!(earlier_refund(&m, "574588", &payment, &payment, 1000).is_none());
        // Our refund is the order's last transaction now, still pending.
        let mut ours: Value = serde_json::from_str(REFUND).unwrap();
        ours["pending"] = json!(true);
        assert_eq!(
            parts(&earlier_refund(&m, "574588", &payment, &ours, 1000).unwrap()),
            (RefundStatus::Pending, Some("579305"))
        );
        // A refund of another amount is not ours; the refunded total did not grow by ours either.
        assert!(earlier_refund(&m, "574588", &payment, &ours, 1500).is_none());
        // The refunded total grew by our amount: refunded, its id unknown.
        let mut grown = payment.clone();
        grown["refunded_amount_cents"] = json!(3000);
        assert_eq!(parts(&earlier_refund(&m, "574588", &grown, &grown, 1000).unwrap()), (RefundStatus::Refunded, None));
        // The last transaction already was that refund when the marker was written: not new.
        let m2 = marker(&payment, &ours);
        assert!(earlier_refund(&m2, "574588", &payment, &ours, 1000).is_none());
    }
}
