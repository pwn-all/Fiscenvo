//! Checkout.com Payment Links for invoices (docs/plugins/checkoutcom.md).
//!
//! `payment_create` creates a Payment Link (`POST /payment-links`) for the amount due, captured at once and
//! valid for the longest time Checkout.com allows; `payment_status` reads the link and, once it received a
//! payment, that payment (`GET /payments/{id}`), paid once captured; `payment_refund` refunds that payment
//! (`POST /payments/{id}/refunds`, idempotent on Fiscenvo's refund id) and follows the refund action.
//! Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// `expires_in` of a link: the documented maximum, 60 days (the default is 24 hours), so a customer who
/// pays late still finds the link on the invoice working.
const EXPIRES_IN: u32 = 5_184_000;

/// The merchant's API host ("API endpoints"): `{prefix}.api.checkout.com` (live) or
/// `{prefix}.api.sandbox.checkout.com`, the prefix being the first 8 characters of the client id after
/// `cli_`. It must be the site granted at install: the host refuses any other.
fn api_host(environment: Option<&str>, prefix: Option<&str>) -> Result<String, String> {
    let suffix = match environment {
        Some("live") => "api.checkout.com",
        Some("sandbox") => "api.sandbox.checkout.com",
        _ => return Err("Choose the Checkout.com environment (sandbox or live) on the plugin page".into()),
    };
    let p = prefix.unwrap_or_default().trim().to_ascii_lowercase();
    // A pasted client id (`cli_vkuhvk4vjn2edkps7dfsq6emqm`) gives its prefix.
    let p = p.strip_prefix("cli_").and_then(|id| id.get(..8)).unwrap_or(&p);
    if p.len() != 8 || !p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        return Err(
            "Set the API prefix (the first 8 characters of your client id after cli_) on the plugin page".into()
        );
    }
    Ok(format!("{p}.{suffix}"))
}

/// A Checkout.com id with its prefix (`pl_`, `pay_`, `act_`, `pc_`), safe in a URL path.
fn is_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(|r| {
        (1..=40).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// The host's decimal amount ("950.00", "1050.5") in minor units, as Checkout.com takes AED, USD, EUR, GBP
/// and SAR ("Format the amount value": the amount times 100, at most nine digits); `None` unless it is
/// positive with at most two decimals.
fn minor_units(amount: &str) -> Option<u64> {
    let (int, frac) = amount.split_once('.').unwrap_or((amount, ""));
    let frac = frac.trim_end_matches('0');
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || frac.len() > 2 || !digits(frac) {
        return None;
    }
    let cents: u64 = format!("{frac:0<2}").parse().ok()?;
    let value = int.parse::<u64>().ok()?.checked_mul(100)?.checked_add(cents)?;
    (1..=999_999_999).contains(&value).then_some(value)
}

fn decimal(minor: u64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// Trimmed text cut at `max` characters; `None` when empty.
fn clip(v: &Value, max: usize) -> Option<String> {
    let s: String = v.as_str()?.trim().chars().take(max).collect();
    (!s.is_empty()).then_some(s)
}

/// The Payment Link for `payment_create`'s input (amount due, currency, number and payer of the invoice).
fn link_body(input: &Value, channel: Option<&str>) -> Result<Value, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let buyer = &input["buyer"];
    // Required; with the currency it decides which payment methods the page offers. Fiscenvo is for UAE
    // companies, so a customer without a country is billed in the UAE.
    let country =
        buyer["address"]["country"].as_str().filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()));
    let country = country.map_or_else(|| "AE".to_string(), str::to_ascii_uppercase);
    let mut body = json!({ "amount": amount, "currency": currency, "billing": { "address": { "country": country } },
                           "expires_in": EXPIRES_IN, "capture": true });
    if let Some(d) = clip(&input["description"], 100) {
        body["description"] = json!(d);
    }
    // 50 characters at most, 30 for American Express payments.
    if let Some(n) = clip(&input["number"], 30) {
        body["reference"] = json!(n);
    }
    let mut customer = serde_json::Map::new();
    if let Some(name) = clip(&buyer["name"], 255) {
        customer.insert("name".into(), json!(name));
    }
    if let Some(email) = clip(&buyer["email"], 255).filter(|e| e.contains('@')) {
        customer.insert("email".into(), json!(email));
    }
    if !customer.is_empty() {
        body["customer"] = Value::Object(customer);
    }
    if let Some(c) = channel {
        body["processing_channel_id"] = json!(c);
    }
    Ok(body)
}

/// The id and page of a created link.
fn created(link: &Value) -> Option<(String, String)> {
    let id = link["id"].as_str().filter(|i| is_id(i, "pl_"))?;
    let url = link["_links"]["redirect"]["href"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id.to_string(), url.to_string()))
}

/// What `GET /payment-links/{id}` tells.
#[derive(Debug, PartialEq)]
enum Link {
    /// No payment yet: the `payment_status` answer (`Active`: still payable, also after a declined try).
    Open(Value),
    /// `Payment Received`: the payment to read.
    Paid(String),
}

fn link_state(id: &str, link: &Value) -> Result<Link, String> {
    match link["status"].as_str() {
        Some("Payment Received") => link["payment_id"]
            .as_str()
            .filter(|p| is_id(p, "pay_"))
            .map(|p| Link::Paid(p.to_string()))
            .ok_or_else(|| "Checkout.com names no payment for the paid link".to_string()),
        Some("Expired") => Ok(Link::Open(json!({ "status": "expired", "reference": id }))),
        _ => Ok(Link::Open(json!({ "status": "pending", "reference": id }))),
    }
}

/// The `payment_status` answer for the payment a link received: `paid` once captured (also when since
/// refunded; `Paid` is an alternative payment method that completed), at the amount captured, dated by
/// the request in UAE time and named by the payment id, which `payment_refund` gets back.
fn payment_answer(link_id: &str, p: &Value) -> Value {
    let paid = matches!(p["status"].as_str(), Some("Captured" | "Partially Refunded" | "Refunded" | "Paid"));
    match p["id"].as_str().filter(|i| is_id(i, "pay_")) {
        Some(id) if paid => {
            let amount = p["balances"]["total_captured"].as_u64().filter(|c| *c > 0).or(p["amount"].as_u64());
            json!({ "status": "paid", "amount": amount.map(decimal), "currency": p["currency"],
                    "date": p["requested_on"].as_str().and_then(uae_date), "reference": id })
        }
        // Authorised: the link asked for `capture`, so Checkout.com captures it shortly.
        _ => json!({ "status": "pending", "reference": link_id }),
    }
}

/// The date in the UAE (UTC+4) of a Checkout.com UTC timestamp: "2021-12-15T21:15:02.38Z" → "2021-12-16".
fn uae_date(ts: &str) -> Option<String> {
    let b = ts.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || !(ts.ends_with('Z') || ts.ends_with("+00:00")) {
        return None;
    }
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<u32>().ok();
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

fn refund(status: RefundStatus, refund_reference: Option<&str>, message: Option<String>) -> RefundAnswer {
    RefundAnswer { status, refund_reference: refund_reference.map(str::to_string), message }
}

/// The refund request for `r` against the payment it refunds: the amount in minor units and Fiscenvo's
/// refund id as reference; or why it cannot be asked (another currency, not a valid amount).
fn refund_body(r: &PaymentRefund, payment: &Value) -> Result<Value, String> {
    let amount = minor_units(&r.amount).ok_or("The refund amount is not a valid amount")?;
    let currency = payment["currency"].as_str().unwrap_or_default();
    if !currency.eq_ignore_ascii_case(&r.currency) {
        return Err(format!("The payment was taken in {currency}, not in {}", r.currency));
    }
    Ok(json!({ "amount": amount, "reference": r.refund_id }))
}

/// Checkout.com's answer to a refund request: accepted (`202`, or `200` for an action it already made) is
/// `pending` until its action is processed; a refusal is `failed` (nothing was refunded); a conflict
/// (the same key being processed), the rate limit or its own error leave it unknown (`Err`: asked again).
fn refund_answer(status: u16, body: &str) -> Result<RefundAnswer, String> {
    match status {
        200 | 202 => {
            let v: Value = serde_json::from_str(body).unwrap_or_default();
            let action = v["action_id"].as_str().filter(|a| is_id(a, "act_"));
            let action = action.ok_or("Checkout.com accepted the refund without naming it")?;
            Ok(refund(RefundStatus::Pending, Some(action), None))
        }
        400..=499 if status != 409 && status != 429 => {
            Ok(refund(RefundStatus::Failed, None, Some(api_error(status, body))))
        }
        _ => Err(api_error(status, body)),
    }
}

/// The refund `action` among the payment's actions (`GET /payments/{id}/actions`): refunded once
/// approved for the amount asked, failed when declined, pending until it is listed.
fn refund_state(actions: &Value, action: &str, amount: u64) -> RefundAnswer {
    let Some(a) = actions.as_array().into_iter().flatten().find(|a| a["id"] == action) else {
        return refund(RefundStatus::Pending, Some(action), None);
    };
    match (a["type"].as_str(), a["approved"].as_bool()) {
        (Some("Refund"), Some(true)) if a["amount"].as_u64() == Some(amount) => {
            refund(RefundStatus::Refunded, Some(action), None)
        }
        (Some("Refund"), Some(false)) => {
            let why: String = a["response_summary"].as_str().unwrap_or("declined").chars().take(200).collect();
            refund(RefundStatus::Failed, Some(action), Some(format!("Checkout.com declined the refund: {why}")))
        }
        (Some("Refund"), None) => refund(RefundStatus::Pending, Some(action), None),
        // `200` names an earlier action: a refund of another amount (made in the Dashboard) is not this one.
        _ => refund(
            RefundStatus::Failed,
            Some(action),
            Some("Checkout.com reports another refund for this payment; check it in the Dashboard".into()),
        ),
    }
}

/// The refund an earlier request made for `refund_id` (its `reference`), when that answer was lost.
fn earlier_refund<'a>(actions: &'a Value, refund_id: &str) -> Option<&'a str> {
    let a = actions.as_array()?.iter().find(|a| a["type"] == "Refund" && a["reference"] == refund_id)?;
    a["id"].as_str().filter(|i| is_id(i, "act_"))
}

/// A refusal from Checkout.com for people: its status, error type and codes, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let codes: Vec<&str> =
        v["error_codes"].as_array().into_iter().flatten().filter_map(Value::as_str).take(5).collect();
    let why = match (v["error_type"].as_str(), codes.is_empty()) {
        (Some(t), false) => format!("{t} ({})", codes.join(", ")),
        (Some(t), true) => t.to_string(),
        (None, _) => codes.join(", "),
    };
    let why: String = why.chars().take(200).collect();
    if why.is_empty() {
        format!("Checkout.com answered {status}")
    } else {
        format!("Checkout.com answered {status}: {why}")
    }
}

struct Api {
    host: String,
    key: String,
    channel: Option<String>,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let env = fiscenvo::setting("environment")?;
        let host = api_host(env.as_str(), fiscenvo::setting("prefix")?.as_str()).map_err(Error::msg)?;
        let key = fiscenvo::secret("secret_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let key = key.ok_or_else(|| Error::msg("Set the Checkout.com secret key on the plugin page"))?;
        let channel = fiscenvo::setting("processing_channel_id")?;
        let channel = channel.as_str().map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
        if channel.as_deref().is_some_and(|c| !is_id(c, "pc_")) {
            return Err(Error::msg("The processing channel id starts with pc_"));
        }
        Ok(Api { host, key, channel })
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        idempotency: Option<&str>,
    ) -> Result<fiscenvo::Response, Error> {
        let url = format!("https://{}{path}", self.host);
        let auth = format!("Bearer {}", self.key);
        let mut headers = vec![("authorization", auth.as_str()), ("content-type", "application/json")];
        if let Some(k) = idempotency {
            headers.push(("cko-idempotency-key", k));
        }
        Ok(fiscenvo::http(method, &url, &headers, body)?)
    }

    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value, Error> {
        let r = self.send(method, path, body, None)?;
        if !(200..300).contains(&r.status) {
            return Err(Error::msg(api_error(r.status, &r.body)));
        }
        Ok(r.json()?)
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let api = Api::load()?;
    let body = link_body(&input, api.channel.as_deref()).map_err(Error::msg)?;
    // Not idempotent at Checkout.com: a retry after a lost answer makes a second link nobody receives.
    let link = api.call("POST", "/payment-links", Some(&body.to_string()))?;
    let (reference, url) = created(&link).ok_or_else(|| Error::msg("Checkout.com returned no payment link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let id = input["reference"].as_str().filter(|r| is_id(r, "pl_"));
    let id = id.ok_or_else(|| Error::msg("Not a Checkout.com payment link id"))?;
    let api = Api::load()?;
    let link = api.call("GET", &format!("/payment-links/{id}"), None)?;
    match link_state(id, &link).map_err(Error::msg)? {
        Link::Open(answer) => Ok(Json(answer)),
        Link::Paid(payment) => Ok(Json(payment_answer(id, &api.call("GET", &format!("/payments/{payment}"), None)?))),
    }
}

#[plugin_fn]
pub fn payment_refund(Json(r): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let payment = r.reference.as_str();
    if !is_id(payment, "pay_") {
        return Ok(Json(refund(RefundStatus::Failed, None, Some("Not a Checkout.com payment".into()))));
    }
    // The idempotency key and the refund's reference (80 characters at most): Fiscenvo's UUID.
    if !(1..=80).contains(&r.refund_id.len()) || !r.refund_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(Error::msg("Not a refund id").into());
    }
    let api = Api::load()?;
    if let Some(action) = r.refund_reference.as_deref() {
        let action =
            Some(action).filter(|a| is_id(a, "act_")).ok_or_else(|| Error::msg("Not a Checkout.com action id"))?;
        let amount = minor_units(&r.amount).ok_or_else(|| Error::msg("The refund amount is not a valid amount"))?;
        let actions = api.call("GET", &format!("/payments/{payment}/actions"), None)?;
        return Ok(Json(refund_state(&actions, action, amount)));
    }
    let body = match refund_body(&r, &api.call("GET", &format!("/payments/{payment}"), None)?) {
        Ok(body) => body,
        Err(why) => return Ok(Json(refund(RefundStatus::Failed, None, Some(why)))),
    };
    // An answer lost: the refund made then carries our refund id. Within 72 hours (before it is listed)
    // the idempotency key answers the first request again.
    let actions = api.call("GET", &format!("/payments/{payment}/actions"), None)?;
    if let Some(action) = earlier_refund(&actions, &r.refund_id) {
        return Ok(Json(refund_state(&actions, action, body["amount"].as_u64().unwrap_or_default())));
    }
    let res = api.send("POST", &format!("/payments/{payment}/refunds"), Some(&body.to_string()), Some(&r.refund_id))?;
    Ok(Json(refund_answer(res.status, &res.body).map_err(Error::msg)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create a Payment Link" response from Checkout.com's docs (Manage Payment Links).
    const CREATED: &str = r#"{
        "id": "pl_ELqQJXdXzabU",
        "reference": "ORD-123A",
        "expires_on": "2024-08-20T20:25:28+08:00",
        "_links": { "redirect": { "href": "https://pay.sandbox.checkout.com/link/pl_ELqQJXdXzabU" } }
    }"#;

    /// "Get Payment Link details", status Payment Received, from the same page (trimmed).
    const LINK_PAID: &str = r#"{
        "id": "pl_ELqQJXdXzabU",
        "status": "Payment Received",
        "payment_id": "pay_mbabizu24mvu3mela5njyhpit4",
        "amount": 200,
        "currency": "GBP",
        "reference": "ORD-123A",
        "expires_on": "2021-08-20T20:25:28+08:00",
        "_links": {
            "payment": { "href": "https://{prefix}.api.sandbox.checkout.com/payments/pay_mbabizu24mvu3mela5njyhpit4" }
        }
    }"#;

    /// "Get payment details" built from the API reference's field examples.
    const PAYMENT: &str = r#"{
        "id": "pay_mbabizu24mvu3mela5njyhpit4",
        "requested_on": "2021-12-15T09:15:02.3845763Z",
        "amount": 6540,
        "currency": "USD",
        "reference": "ORD-5023-4E89",
        "approved": true,
        "status": "Captured",
        "balances": { "total_authorized": 6540, "total_voided": 0, "available_to_void": 0, "total_captured": 6540,
                      "available_to_capture": 0, "total_refunded": 0, "available_to_refund": 6540 }
    }"#;

    /// "Get payment actions" example of the API reference (trimmed).
    const ACTIONS: &str = r#"[
        { "id": "act_fd3h6evhpn3uxdoqbuu3lqnqbm", "type": "Refund", "processed_on": "2018-01-20T10:30:48.0000000+00:00",
          "amount": 1000, "approved": true, "response_code": 10000, "response_summary": "Approved" },
        { "id": "act_gefycn3jcvuupboxfmqrhk2aym", "type": "Capture", "processed_on": "2018-01-17T10:30:48.0000000+00:00",
          "amount": 6540, "approved": true, "response_code": 10000, "response_summary": "Approved" },
        { "id": "act_y3oqhf46pyzuxjbcn2giaqnb44", "type": "Authorization", "processed_on": "2018-01-17T09:30:48.0000000+00:00",
          "amount": 6540, "approved": true, "response_code": 10000, "response_summary": "Approved", "reference": "ORD-5023-4E89" }
    ]"#;

    /// "Refund a payment" `202` of the API reference.
    const REFUND_ACCEPTED: &str = r#"{
        "action_id": "act_y3oqhf46pyzuxjbcn2giaqnb44",
        "reference": "ORD-5023-4E89",
        "_links": { "payment": { "href": "https://{prefix}.api.checkout.com/payments/pay_y3oqhf46pyzuxjbcn2giaqnb44" } }
    }"#;

    const PAY: &str = "pay_mbabizu24mvu3mela5njyhpit4";
    const LINK: &str = "pl_ELqQJXdXzabU";

    fn v(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    fn answer(a: RefundAnswer) -> Value {
        serde_json::to_value(a).unwrap()
    }

    fn refund_input(amount: &str, currency: &str) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": PAY, "amount": amount, "currency": currency, "reason": null,
                                       "refund_id": "0193a5b2-7c41-7d2e-9f10-3b4c5d6e7f80", "refund_reference": null }))
        .unwrap()
    }

    #[test]
    fn amounts_go_out_in_minor_units() {
        assert_eq!(minor_units("950.00"), Some(95000));
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("1050.500"), Some(105050), "trailing zeros of a Decimal");
        assert_eq!(minor_units("9999999.99"), Some(999_999_999), "nine digits at most");
        for bad in ["10000000.00", "1.005", "0", "0.00", "-1", "1,000.00", "", ".5", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!((decimal(6540), decimal(5), decimal(100)), ("65.40".into(), "0.05".into(), "1.00".into()));
    }

    #[test]
    fn the_prefix_names_the_granted_host() {
        assert_eq!(api_host(Some("live"), Some("vkuhvk4v")).as_deref(), Ok("vkuhvk4v.api.checkout.com"));
        assert_eq!(api_host(Some("sandbox"), Some(" VKUHVK4V ")).as_deref(), Ok("vkuhvk4v.api.sandbox.checkout.com"));
        // The docs' example client id gives the docs' example host.
        assert_eq!(
            api_host(Some("live"), Some("cli_vkuhvk4vjn2edkps7dfsq6emqm")).as_deref(),
            Ok("vkuhvk4v.api.checkout.com")
        );
        assert!(api_host(None, Some("vkuhvk4v")).is_err(), "never live by accident");
        assert!(api_host(Some("test"), Some("vkuhvk4v")).is_err());
        for bad in
            [None, Some(""), Some("vkuhvk4"), Some("vkuhvk4vj"), Some("evil.com"), Some("a-b.c/de"), Some("cli_abc")]
        {
            assert!(api_host(Some("live"), bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_link_carries_the_invoice() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007", "due_date": "2027-01-10", "today": "2026-12-11",
                            "now": "2026-12-11T08:00:00Z",
                            "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example",
                                       "address": { "street": "Sheikh Zayed Rd", "city": "Dubai", "country": "ae" } } });
        assert_eq!(
            link_body(&input, Some("pc_q4dbxom5jbgudnjzjpz7j2z6uq")).unwrap(),
            json!({ "amount": 105050, "currency": "AED", "billing": { "address": { "country": "AE" } },
                    "expires_in": 5_184_000, "capture": true, "description": "Invoice INV/2026/0007",
                    "reference": "INV/2026/0007",
                    "customer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" },
                    "processing_channel_id": "pc_q4dbxom5jbgudnjzjpz7j2z6uq" })
        );
        // No customer, a foreign one without a usable country, a long number.
        let bare =
            json!({ "number": "INV-2026-000000000000000000000007", "amount": "10", "currency": "USD", "buyer": null });
        assert_eq!(
            link_body(&bare, None).unwrap(),
            json!({ "amount": 1000, "currency": "USD", "billing": { "address": { "country": "AE" } },
                    "expires_in": 5_184_000, "capture": true, "reference": "INV-2026-000000000000000000000" })
        );
        let odd = json!({ "amount": "10", "currency": "GBP",
                          "buyer": { "name": " ", "email": "not an email", "address": { "country": "United Kingdom" } } });
        let body = link_body(&odd, None).unwrap();
        assert_eq!(body["billing"]["address"]["country"], "AE");
        assert!(body.get("customer").is_none());
        assert!(link_body(&json!({ "amount": "1.005", "currency": "AED" }), None).is_err());
        assert!(link_body(&json!({ "amount": "10", "currency": "aed" }), None).is_err());
        assert!(link_body(&json!({ "amount": "10" }), None).is_err());
    }

    #[test]
    fn a_created_link_gives_its_id_and_page() {
        assert_eq!(
            created(&v(CREATED)),
            Some((LINK.into(), "https://pay.sandbox.checkout.com/link/pl_ELqQJXdXzabU".into()))
        );
        let mut plain = v(CREATED);
        plain["_links"]["redirect"]["href"] = json!("http://pay.sandbox.checkout.com/link/pl_ELqQJXdXzabU");
        assert_eq!(created(&plain), None);
        let mut odd = v(CREATED);
        odd["id"] = json!("pl_../payments");
        assert_eq!(created(&odd), None);
    }

    #[test]
    fn a_link_is_paid_only_through_its_payment() {
        let paid = v(LINK_PAID);
        assert_eq!(link_state(LINK, &paid), Ok(Link::Paid(PAY.into())));
        let mut active = paid.clone();
        active["status"] = json!("Active");
        active["payment_id"] = json!("undefined"); // as the docs show it
        assert_eq!(link_state(LINK, &active), Ok(Link::Open(json!({ "status": "pending", "reference": LINK }))));
        let mut expired = active.clone();
        expired["status"] = json!("Expired");
        assert_eq!(link_state(LINK, &expired), Ok(Link::Open(json!({ "status": "expired", "reference": LINK }))));
        // Paid, but no payment to read: not checked (Fiscenvo waits), never unpaid.
        let mut nameless = paid;
        nameless["payment_id"] = json!("undefined");
        assert!(link_state(LINK, &nameless).is_err());
    }

    #[test]
    fn only_a_captured_payment_is_paid() {
        assert_eq!(
            payment_answer(LINK, &v(PAYMENT)),
            json!({ "status": "paid", "amount": "65.40", "currency": "USD", "date": "2021-12-15", "reference": PAY })
        );
        for status in ["Partially Refunded", "Refunded", "Paid"] {
            let mut p = v(PAYMENT);
            p["status"] = json!(status);
            assert_eq!(payment_answer(LINK, &p)["status"], "paid", "{status}");
            assert_eq!(payment_answer(LINK, &p)["reference"], PAY, "{status}: the same reference every time");
        }
        for status in ["Authorized", "Pending", "Declined", "Canceled", "Voided", "Card Verified"] {
            let mut p = v(PAYMENT);
            p["status"] = json!(status);
            assert_eq!(payment_answer(LINK, &p), json!({ "status": "pending", "reference": LINK }), "{status}");
        }
        // What was captured, dated in Dubai; no total captured falls back to the amount.
        let mut late = v(PAYMENT);
        late["balances"]["total_captured"] = json!(6000);
        late["requested_on"] = json!("2021-12-15T20:00:00.0000000+00:00");
        assert_eq!(payment_answer(LINK, &late)["amount"], "60.00");
        assert_eq!(payment_answer(LINK, &late)["date"], "2021-12-16");
        let mut apm = v(PAYMENT);
        apm["balances"] = json!({});
        apm["requested_on"] = json!("15/12/2021");
        assert_eq!(payment_answer(LINK, &apm)["amount"], "65.40");
        assert_eq!(payment_answer(LINK, &apm)["date"], Value::Null, "Fiscenvo dates it");
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2021-12-15T19:59:59Z").as_deref(), Some("2021-12-15"));
        assert_eq!(uae_date("2021-12-15T20:00:00Z").as_deref(), Some("2021-12-16"));
        assert_eq!(uae_date("2024-02-28T21:00:00.5+00:00").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2025-12-31T23:59:59Z").as_deref(), Some("2026-01-01"));
        for bad in ["2021-12-15", "2021-08-20T20:25:28+08:00", "2021-13-01T00:00:00Z", "2021-02-30T00:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_refund_needs_the_payments_currency() {
        let payment = v(PAYMENT);
        assert_eq!(
            refund_body(&refund_input("10.00", "USD"), &payment),
            Ok(json!({ "amount": 1000, "reference": "0193a5b2-7c41-7d2e-9f10-3b4c5d6e7f80" }))
        );
        assert_eq!(
            refund_body(&refund_input("10.00", "AED"), &payment),
            Err("The payment was taken in USD, not in AED".into())
        );
        assert!(refund_body(&refund_input("0.001", "USD"), &payment).is_err());
    }

    #[test]
    fn refund_answers_map_to_fiscenvo() {
        let accepted = json!({ "status": "pending", "refund_reference": "act_y3oqhf46pyzuxjbcn2giaqnb44" });
        assert_eq!(answer(refund_answer(202, REFUND_ACCEPTED).unwrap()), accepted);
        assert_eq!(answer(refund_answer(200, REFUND_ACCEPTED).unwrap()), accepted, "an action already made");
        let invalid =
            r#"{"request_id":"0HL80RJLS76I7","error_type":"request_invalid","error_codes":["amount_invalid"]}"#;
        assert_eq!(
            answer(refund_answer(422, invalid).unwrap()),
            json!({ "status": "failed", "message": "Checkout.com answered 422: request_invalid (amount_invalid)" })
        );
        assert_eq!(answer(refund_answer(403, "").unwrap())["status"], "failed", "refund not allowed");
        // Unknown whether it was refunded: asked again with the same key.
        for status in [409, 429, 500, 502] {
            assert!(refund_answer(status, "").is_err(), "{status}");
        }
        assert!(refund_answer(202, "{}").is_err());
    }

    #[test]
    fn a_refund_is_followed_by_its_action() {
        let actions = v(ACTIONS);
        let refund_act = "act_fd3h6evhpn3uxdoqbuu3lqnqbm";
        assert_eq!(
            answer(refund_state(&actions, refund_act, 1000)),
            json!({ "status": "refunded", "refund_reference": refund_act })
        );
        assert_eq!(answer(refund_state(&actions, refund_act, 999))["status"], "failed", "another amount");
        assert_eq!(
            answer(refund_state(&actions, "act_gefycn3jcvuupboxfmqrhk2aym", 6540))["status"],
            "failed",
            "a capture"
        );
        assert_eq!(
            answer(refund_state(&actions, "act_zzzzzzzzzzzzzzzzzzzzzzzzzz", 1000)),
            json!({ "status": "pending", "refund_reference": "act_zzzzzzzzzzzzzzzzzzzzzzzzzz" })
        );
        let mut declined = actions.clone();
        declined[0]["approved"] = json!(false);
        declined[0]["response_summary"] = json!("Refund Declined");
        assert_eq!(
            answer(refund_state(&declined, refund_act, 1000)),
            json!({ "status": "failed", "refund_reference": refund_act,
                    "message": "Checkout.com declined the refund: Refund Declined" })
        );
    }

    #[test]
    fn a_refund_made_before_is_found_by_our_id() {
        let mut actions = v(ACTIONS);
        let id = "0193a5b2-7c41-7d2e-9f10-3b4c5d6e7f80";
        assert_eq!(earlier_refund(&actions, id), None);
        assert_eq!(earlier_refund(&actions, "ORD-5023-4E89"), None, "not a refund");
        actions[0]["reference"] = json!(id);
        assert_eq!(earlier_refund(&actions, id), Some("act_fd3h6evhpn3uxdoqbuu3lqnqbm"));
    }

    #[test]
    fn ids_are_checked_before_urls() {
        assert!(is_id(LINK, "pl_") && is_id(PAY, "pay_") && is_id("pc_q4dbxom5jbgudnjzjpz7j2z6uq", "pc_"));
        for bad in ["", "pl_", "pay_mbabizu24mvu3mela5njyhpit4", "pl_../x", "pl_a/b", "pl_a?b", "pl_a b"] {
            assert!(!is_id(bad, "pl_"), "{bad}");
        }
        assert!(!is_id(&format!("pl_{}", "a".repeat(41)), "pl_"));
    }

    #[test]
    fn errors_name_the_reason_only() {
        let body = r#"{"request_id":"0HL80RJLS76I7","error_type":"request_invalid","error_codes":["payment_source_required"]}"#;
        assert_eq!(api_error(422, body), "Checkout.com answered 422: request_invalid (payment_source_required)");
        assert_eq!(
            api_error(403, r#"{"error_type":"base_url_invalid"}"#),
            "Checkout.com answered 403: base_url_invalid"
        );
        assert_eq!(api_error(401, ""), "Checkout.com answered 401");
        assert_eq!(api_error(500, "<html>oops</html>"), "Checkout.com answered 500");
    }
}
