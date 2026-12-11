//! N-Genius Online (Network International) card payments for invoices (docs/plugins/ngenius.md).
//!
//! `payment_create` opens a hosted-payment-page order (`PURCHASE`: captured at once) for the amount due;
//! `payment_status` reads the order back. Polling is the source of truth: N-Genius webhooks are not
//! signed and are sent once without retries, so the plugin has none.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

const PAYMENT_TYPE: &str = "application/vnd.ni-payment.v2+json";
const IDENTITY_TYPE: &str = "application/vnd.ni-identity.v1+json";

/// API host and identity realm of the `environment` setting ("Creating orders" in the N-Genius docs).
fn environment(name: Option<&str>) -> Result<(&'static str, &'static str), String> {
    match name {
        Some("live") => Ok(("api-gateway.ngenius-payments.com", "networkinternational")),
        Some("sandbox") => Ok(("api-gateway.sandbox.ngenius-payments.com", "ni")),
        _ => Err("Choose the N-Genius environment (sandbox or live) on the plugin page".into()),
    }
}

/// An outlet or order reference that is safe in a URL path (N-Genius uses UUIDs).
fn is_segment(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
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

/// `merchantOrderReference` accepts letters, digits and hyphens only: "INV/2026/7" → "INV-2026-7".
fn order_reference(number: &str) -> String {
    number.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect()
}

/// The order for `payment_create`'s input (amount due, currency and number of the invoice, its payer).
fn order_body(input: &Value) -> Result<Value, String> {
    let value = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3).ok_or("The invoice has no currency")?;
    // Five tries: a declined card must not make the link on the invoice useless.
    let mut body = json!({ "action": "PURCHASE", "amount": { "currencyCode": currency, "value": value },
                           "paymentAttempts": 5 });
    if let Some(n) =
        input["number"].as_str().map(order_reference).filter(|n| n.bytes().any(|b| b.is_ascii_alphanumeric()))
    {
        body["merchantOrderReference"] = json!(n);
    }
    if let Some(email) = input["buyer"]["email"].as_str().filter(|e| !e.is_empty()) {
        body["emailAddress"] = json!(email);
    }
    Ok(body)
}

/// The order reference and payment page link of a created order.
fn created(order: &Value) -> Option<(String, String)> {
    let reference = order["reference"].as_str().filter(|r| is_segment(r))?;
    let url = order["_links"]["payment"]["href"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((reference.to_string(), url.to_string()))
}

/// The `payment_status` answer for an order: `paid` once one of its payments is purchased or captured.
fn order_status(reference: &str, order: &Value) -> Value {
    let payments = order["_embedded"]["payment"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(p) = payments.iter().find(|p| matches!(p["state"].as_str(), Some("PURCHASED" | "CAPTURED"))) else {
        let state = payments.last().and_then(|p| p["state"].as_str()).unwrap_or("pending");
        return json!({ "status": state.to_ascii_lowercase(), "reference": reference });
    };
    let amount = if p["amount"].is_object() { &p["amount"] } else { &order["amount"] };
    let at = p["updateDateTime"].as_str().or(order["createDateTime"].as_str());
    json!({ "status": "paid", "amount": amount["value"].as_u64().map(decimal), "currency": amount["currencyCode"],
            "date": at.and_then(uae_date), "reference": reference })
}

/// The date in the UAE (UTC+4) of an N-Genius UTC timestamp: "2025-04-15T21:25:10.75Z" → "2025-04-16".
fn uae_date(ts: &str) -> Option<String> {
    let b = ts.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || !ts.ends_with('Z') {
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

/// A refusal from N-Genius for people: its status and first error message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why = v["errors"][0]["message"].as_str().or(v["message"].as_str()).unwrap_or_default();
    let why: String = why.chars().take(200).collect();
    if why.is_empty() { format!("N-Genius answered {status}") } else { format!("N-Genius answered {status}: {why}") }
}

/// A refund id as Fiscenvo sends it: a UUID.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The refund amount in minor units, or why the request cannot be sent at all.
fn refund_value(input: &fiscenvo::PaymentRefund) -> Result<u64, &'static str> {
    if !is_segment(&input.reference) {
        return Err("Not an N-Genius order reference");
    }
    if !is_uuid(&input.refund_id) {
        return Err("Not a Fiscenvo refund id");
    }
    minor_units(&input.amount).ok_or("The refund amount is not a valid amount")
}

/// A refund as N-Genius lists it on its payment: id (the last segment of its link, or its creation time
/// when it has none), amount in minor units, state.
type Listed = (String, u64, String);

/// The order's payment that took the money: the one a refund goes against.
fn paid_payment(order: &Value) -> Option<&Value> {
    let payments = order["_embedded"]["payment"].as_array()?;
    payments.iter().find(|p| {
        matches!(p["state"].as_str(), Some("PURCHASED" | "CAPTURED" | "PARTIALLY_REFUNDED" | "REFUNDED"))
            || !refunds(p).is_empty()
    })
}

fn refunds(payment: &Value) -> Vec<Listed> {
    let list = payment["_embedded"]["cnp:refund"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|r| {
            let link =
                r["_links"]["self"]["href"].as_str().and_then(|h| h.rsplit('/').next()).filter(|i| is_segment(i));
            let id = link.or(r["createdTime"].as_str())?;
            Some((id.to_string(), r["amount"]["value"].as_u64()?, r["state"].as_str().unwrap_or_default().to_string()))
        })
        .collect()
}

/// Ours among `listed`: a refund of `value` that the payment did not have before the request (`before`).
fn new_refund<'a>(listed: &'a [Listed], before: &[Value], value: u64) -> Option<&'a Listed> {
    listed.iter().find(|(id, v, _)| *v == value && !before.iter().any(|b| b == id))
}

/// Where to post a refund of `payment`: its `cnp:refund` link (a purchase) or its capture's, and only on
/// this API host, outlet and order.
fn refund_path(payment: &Value, host: &str, outlet: &str, order: &str) -> Option<String> {
    let captures = payment["_embedded"]["cnp:capture"].as_array().map(Vec::as_slice).unwrap_or_default();
    let href = payment["_links"]["cnp:refund"]["href"]
        .as_str()
        .or_else(|| captures.iter().find_map(|c| c["_links"]["cnp:refund"]["href"].as_str()))?;
    let path = href.strip_prefix("https://")?.strip_prefix(host)?;
    let ours = path.starts_with(&format!("/transactions/outlets/{outlet}/orders/{order}/payments/"))
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/');
    ours.then(|| path.to_string())
}

/// The `payment_refund` answer for a listed refund: `SUCCESS` is refunded, a voided or failed one is not.
fn refund_answer((id, _, state): &Listed) -> fiscenvo::RefundAnswer {
    use fiscenvo::RefundStatus::*;
    let status = match state.as_str() {
        "SUCCESS" => Refunded,
        "FAILED" | "VOID" | "DECLINED" | "REJECTED" | "CANCELLED" => Failed,
        _ => Pending,
    };
    let message = (status == Failed).then(|| format!("N-Genius marked the refund {}", state.to_ascii_lowercase()));
    fiscenvo::RefundAnswer { status, refund_reference: Some(id.clone()), message }
}

fn refund_note(status: fiscenvo::RefundStatus, message: impl Into<String>) -> fiscenvo::RefundAnswer {
    fiscenvo::RefundAnswer { status, refund_reference: None, message: Some(message.into()) }
}

/// What an earlier ask about this refund left in storage: N-Genius' answer, or, sent with the answer lost
/// (also a 1.1.0 marker), `pending` for an admin to check: a refund of the same amount listed since could
/// be another one (another credit note's, or made in the portal), so none is ever taken for this one.
/// `None`: never sent.
fn earlier(marker: &Value, order: &str) -> Option<fiscenvo::RefundAnswer> {
    if marker.is_null() {
        return None;
    }
    Some(serde_json::from_value(marker["answer"].clone()).unwrap_or_else(|_| {
        let why = format!(
            "N-Genius' answer to this refund was lost, so it is not known whether it was made: check order {order} in the N-Genius portal"
        );
        refund_note(fiscenvo::RefundStatus::Pending, why)
    }))
}

struct Api {
    host: &'static str,
    realm: &'static str,
    key: String,
    outlet: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let (host, realm) = environment(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let key = key.ok_or_else(|| Error::msg("Set the N-Genius API key on the plugin page"))?;
        let outlet = fiscenvo::setting("outlet")?.as_str().map(str::trim).filter(|o| is_segment(o)).map(str::to_string);
        let outlet = outlet.ok_or_else(|| Error::msg("Set the N-Genius outlet reference on the plugin page"))?;
        Ok(Api { host, realm, key, outlet })
    }

    /// An access token (they last 5 minutes), kept in the plugin's storage until N-Genius refuses it. The slot
    /// is per API key, so a replaced key never reuses the old key's token.
    fn token(&self, fresh: bool) -> Result<String, Error> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.key.hash(&mut h);
        let slot = format!("token_{}_{:x}", self.realm, h.finish());
        if !fresh && let Some(t) = fiscenvo::storage_get(&slot)?.as_str() {
            return Ok(t.to_string());
        }
        let url = format!("https://{}/identity/auth/access-token", self.host);
        let auth = format!("Basic {}", self.key);
        let body = json!({ "realmName": self.realm }).to_string();
        let headers = [("authorization", auth.as_str()), ("content-type", IDENTITY_TYPE), ("accept", IDENTITY_TYPE)];
        let r = fiscenvo::http("POST", &url, &headers, Some(&body))?;
        if r.status != 200 {
            return Err(Error::msg(format!(
                "{} (check the API key and the environment)",
                api_error(r.status, &r.body)
            )));
        }
        let token = r.json()?["access_token"].as_str().map(str::to_string);
        let token = token.ok_or_else(|| Error::msg("N-Genius returned no access token"))?;
        fiscenvo::storage_set(&slot, json!(token))?;
        Ok(token)
    }

    /// A request to the payment API, whatever its answer; a refused (expired) token is replaced once.
    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<fiscenvo::Response, Error> {
        let url = format!("https://{}{path}", self.host);
        let send = |token: String| {
            let bearer = format!("Bearer {token}");
            let headers =
                [("authorization", bearer.as_str()), ("content-type", PAYMENT_TYPE), ("accept", PAYMENT_TYPE)];
            fiscenvo::http(method, &url, &headers, body)
        };
        let r = send(self.token(false)?)?;
        if matches!(r.status, 401 | 403) { Ok(send(self.token(true)?)?) } else { Ok(r) }
    }

    /// A call to the payment API that must succeed.
    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value, Error> {
        let r = self.send(method, path, body)?;
        if !(200..300).contains(&r.status) {
            return Err(Error::msg(api_error(r.status, &r.body)));
        }
        Ok(r.json()?)
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let body = order_body(&input).map_err(Error::msg)?;
    let api = Api::load()?;
    let order = api.call("POST", &format!("/transactions/outlets/{}/orders", api.outlet), Some(&body.to_string()))?;
    let (reference, url) = created(&order).ok_or_else(|| Error::msg("N-Genius returned no payment page"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_segment(r));
    let reference = reference.ok_or_else(|| Error::msg("Not an N-Genius order reference"))?;
    let api = Api::load()?;
    let order = api.call("GET", &format!("/transactions/outlets/{}/orders/{reference}", api.outlet), None)?;
    Ok(Json(order_status(reference, &order)))
}

/// Refunds `amount` of a paid order. N-Genius takes no idempotency key and its refunds carry no reference
/// of ours, so the refunds the payment already had are noted in storage before the request: asked again
/// without the refund's id, a refund of that amount that was not there before is this one, and none means
/// it never reached N-Genius.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<fiscenvo::PaymentRefund>) -> FnResult<Json<fiscenvo::RefundAnswer>> {
    use fiscenvo::RefundStatus::{Failed, Pending};
    let value = match refund_value(&input) {
        Ok(v) => v,
        Err(why) => return Ok(Json(refund_note(Failed, why))),
    };
    let slot = format!("refund_{}", input.refund_id);
    let kept = earlier(&fiscenvo::storage_get(&slot)?, &input.reference);
    // The refund's id (from Fiscenvo, or kept from an answer that never reached it) is read for its state.
    let known = input.refund_reference.clone().or_else(|| kept.as_ref()?.refund_reference.clone());
    if let (None, Some(kept)) = (&known, kept) {
        return Ok(Json(kept));
    }
    let api = Api::load()?;
    let order = api.call("GET", &format!("/transactions/outlets/{}/orders/{}", api.outlet, input.reference), None)?;
    let Some(payment) = paid_payment(&order) else {
        return Ok(Json(refund_note(Failed, "N-Genius shows no paid payment on this order")));
    };
    let listed = refunds(payment);
    if let Some(known) = &known {
        let r = listed.iter().find(|(id, ..)| id == known);
        return Ok(Json(refund_answer(r.ok_or_else(|| Error::msg(format!("N-Genius does not list refund {known}")))?)));
    }
    if payment["amount"]["currencyCode"] != input.currency.as_str() {
        return Ok(Json(refund_note(Failed, "The payment at N-Genius is in another currency")));
    }
    let Some(path) = refund_path(payment, api.host, &api.outlet, &input.reference) else {
        return Ok(Json(refund_note(Failed, "N-Genius offers no refund of this payment")));
    };
    // shortcut: markers are never pruned (about 100 bytes each of the 256 KiB storage), prune old ones when a
    // company nears the cap.
    // Written first: asked again, it is never sent twice.
    fiscenvo::storage_set(&slot, json!({ "sent": true }))?;
    let body = json!({ "amount": { "currencyCode": input.currency, "value": value } }).to_string();
    let r = api.send("POST", &path, Some(&body))?;
    let answer = match r.status {
        200..=299 => {
            // Ours is the new refund in N-Genius' answer to this very request (one refund of an invoice at a time).
            let before: Vec<Value> = listed.iter().map(|(id, ..)| json!(id)).collect();
            let after = r.json().map(|p| refunds(&p)).unwrap_or_default();
            match new_refund(&after, &before, value) {
                Some(x) => refund_answer(x),
                None => refund_note(
                    Pending,
                    format!(
                        "N-Genius accepted the refund without showing it: check order {} in the N-Genius portal",
                        input.reference
                    ),
                ),
            }
        }
        409 | 429 => return Err(Error::msg(api_error(r.status, &r.body)).into()),
        400..=499 => refund_note(Failed, api_error(r.status, &r.body)),
        _ => return Err(Error::msg(api_error(r.status, &r.body)).into()),
    };
    fiscenvo::storage_set(&slot, json!({ "answer": answer }))?;
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create an order" response from the N-Genius docs (trimmed).
    const CREATED: &str = r#"{
        "_id": "urn:order:76fb9d52-a3ef-42d3-8b4e-90092f57534c",
        "_links": {
            "cancel": { "href": "https://api-gateway.sandbox.ngenius-payments.com/transactions/outlets/5edab6d7-5946-43f4-b8c7-06b29c272bdd/orders/76fb9d52-a3ef-42d3-8b4e-90092f57534c/cancel" },
            "payment": { "href": "https://paypage.sandbox.ngenius-payments.com/?code=8ad2daf8bc86d0a9" }
        },
        "action": "PURCHASE",
        "amount": { "currencyCode": "AED", "value": 1000 },
        "emailAddress": "",
        "reference": "76fb9d52-a3ef-42d3-8b4e-90092f57534c",
        "outletId": "5edab6d7-5946-43f4-b8c7-06b29c272bdd",
        "createDateTime": "2019-04-17T08:15:18.912Z",
        "_embedded": { "payment": [{ "state": "STARTED", "amount": { "currencyCode": "AED", "value": 1000 } }] }
    }"#;

    /// "Retrieve an order status" response from the N-Genius docs (trimmed; card details as given there).
    const STATUS: &str = r#"{
        "_id": "urn:order:cac88045-bec0-432a-8fdd-06902da874d2",
        "type": "SINGLE",
        "action": "AUTH",
        "amount": { "currencyCode": "AED", "value": 12345 },
        "reference": "cac88045-bec0-432a-8fdd-06902da874d2",
        "createDateTime": "2025-04-15T08:25:08.171027365Z",
        "_embedded": { "payment": [{
            "_id": "urn:payment:b0d21130-f683-442a-b7b3-397461374cdf",
            "reference": "b0d21130-f683-442a-b7b3-397461374cdf",
            "paymentMethod": { "expiry": "2029-04", "cardholderName": "John Brown", "name": "VISA", "pan": "411111******1111" },
            "state": "AWAIT_3DS",
            "amount": { "currencyCode": "AED", "value": 12345 },
            "updateDateTime": "2025-04-15T08:25:10.757199051Z",
            "orderReference": "cac88045-bec0-432a-8fdd-06902da874d2"
        }] }
    }"#;

    const REF: &str = "cac88045-bec0-432a-8fdd-06902da874d2";

    fn status_with(state: &str, update: &str) -> Value {
        let mut order: Value = serde_json::from_str(STATUS).unwrap();
        order["_embedded"]["payment"][0]["state"] = json!(state);
        order["_embedded"]["payment"][0]["updateDateTime"] = json!(update);
        order
    }

    #[test]
    fn amounts_go_out_in_minor_units() {
        assert_eq!(minor_units("950.00"), Some(95000));
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("1050.500"), Some(105050), "trailing zeros of a Decimal");
        assert_eq!(minor_units("7"), Some(700));
        for bad in ["1.005", "0", "0.00", "-1", "1,000.00", "", ".5", "1e3", "12.3a"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!((decimal(12345), decimal(5), decimal(100)), ("123.45".into(), "0.05".into(), "1.00".into()));
    }

    #[test]
    fn the_order_carries_the_invoice() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007",
                            "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" } });
        assert_eq!(
            order_body(&input).unwrap(),
            json!({ "action": "PURCHASE", "amount": { "currencyCode": "AED", "value": 105050 }, "paymentAttempts": 5,
                    "merchantOrderReference": "INV-2026-0007", "emailAddress": "accounts@oasis.example" })
        );
        let bare = json!({ "number": "٧", "amount": "10", "currency": "USD", "buyer": null });
        assert_eq!(
            order_body(&bare).unwrap(),
            json!({ "action": "PURCHASE", "amount": { "currencyCode": "USD", "value": 1000 }, "paymentAttempts": 5 })
        );
        assert!(order_body(&json!({ "amount": "1.005", "currency": "AED" })).is_err());
        assert!(order_body(&json!({ "amount": "10" })).is_err());
    }

    #[test]
    fn environments_and_references() {
        assert_eq!(environment(Some("live")), Ok(("api-gateway.ngenius-payments.com", "networkinternational")));
        assert_eq!(environment(Some("sandbox")), Ok(("api-gateway.sandbox.ngenius-payments.com", "ni")));
        assert!(environment(None).is_err(), "never live by accident");
        assert!(is_segment(REF));
        for bad in ["", "../orders", "a/b", "a?b", "a b", &"a".repeat(65)] {
            assert!(!is_segment(bad), "{bad}");
        }
    }

    #[test]
    fn a_created_order_gives_its_reference_and_page() {
        let order: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&order),
            Some((
                "76fb9d52-a3ef-42d3-8b4e-90092f57534c".into(),
                "https://paypage.sandbox.ngenius-payments.com/?code=8ad2daf8bc86d0a9".into()
            ))
        );
        let mut plain = order.clone();
        plain["_links"]["payment"]["href"] = json!("http://paypage.sandbox.ngenius-payments.com/?code=1");
        assert_eq!(created(&plain), None);
        let mut odd = order;
        odd["reference"] = json!("../x");
        assert_eq!(created(&odd), None);
    }

    #[test]
    fn only_purchased_or_captured_is_paid() {
        let order: Value = serde_json::from_str(STATUS).unwrap();
        assert_eq!(order_status(REF, &order), json!({ "status": "await_3ds", "reference": REF }));
        for state in ["STARTED", "AUTHORISED", "FAILED", "REVERSED", "REFUNDED"] {
            assert_ne!(order_status(REF, &status_with(state, "2025-04-15T08:25:10Z"))["status"], "paid", "{state}");
        }
        for state in ["PURCHASED", "CAPTURED"] {
            assert_eq!(
                order_status(REF, &status_with(state, "2025-04-15T08:25:10.757199051Z")),
                json!({ "status": "paid", "amount": "123.45", "currency": "AED", "date": "2025-04-15", "reference": REF })
            );
        }
        // A declined try, then a successful one.
        let mut retried = status_with("FAILED", "2025-04-15T08:25:10Z");
        let mut ok = retried["_embedded"]["payment"][0].clone();
        ok["state"] = json!("PURCHASED");
        ok["updateDateTime"] = json!("2025-04-15T20:30:00Z");
        retried["_embedded"]["payment"].as_array_mut().unwrap().push(ok);
        assert_eq!(order_status(REF, &retried)["date"], "2025-04-16", "paid after midnight in Dubai");
        assert_eq!(order_status(REF, &json!({})), json!({ "status": "pending", "reference": REF }));
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2025-04-15T19:59:59Z").as_deref(), Some("2025-04-15"));
        assert_eq!(uae_date("2025-04-15T20:00:00Z").as_deref(), Some("2025-04-16"));
        assert_eq!(uae_date("2024-02-28T21:00:00.5Z").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2025-02-28T21:00:00Z").as_deref(), Some("2025-03-01"));
        assert_eq!(uae_date("2025-12-31T23:59:59Z").as_deref(), Some("2026-01-01"));
        for bad in ["2025-04-15", "2025-04-15T08:25:10+04:00", "2025-13-01T00:00:00Z", "2025-02-30T00:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_name_the_reason_only() {
        let body = r#"{"message":"Bad Request","code":400,"errors":[{"message":"Invalid outlet","errorCode":"x"}]}"#;
        assert_eq!(api_error(400, body), "N-Genius answered 400: Invalid outlet");
        assert_eq!(api_error(500, "<html>oops</html>"), "N-Genius answered 500");
    }

    /// "Refund a capture" response from the N-Genius docs (trimmed; card details as given there).
    const REFUNDED: &str = r#"{
        "_id": "urn:payment:ee0c8237-b3a6-42d3-a78a-92b6d4610136",
        "reference": "ee0c8237-b3a6-42d3-a78a-92b6d4610136",
        "paymentMethod": { "expiry": "2029-04", "cardholderName": "Bruce Wayne", "name": "VISA", "pan": "411111******1111" },
        "state": "REFUNDED",
        "amount": { "currencyCode": "AED", "value": 7654321 },
        "orderReference": "90679d17-7600-4527-91cf-e20ecf8baddd",
        "_embedded": {
            "cnp:capture": [{ "amount": { "currencyCode": "AED", "value": 7654321 }, "createdTime": "2025-04-24T07:46:57.584579280Z", "state": "SUCCESS" }],
            "cnp:refund": [{
                "_links": { "self": { "href": "https://api-gateway.sandbox.ngenius-payments.com/transactions/outlets/670bfc06-63d6-472b-af75-ad0207ac44f5/orders/90679d17-7600-4527-91cf-e20ecf8baddd/payments/ee0c8237-b3a6-42d3-a78a-92b6d4610136/refund/56515e58-1f91-4f50-91bf-2061e87767e0" } },
                "amount": { "currencyCode": "AED", "value": 7654321 },
                "createdTime": "2025-04-24T10:31:41.782298878Z",
                "state": "SUCCESS"
            }]
        }
    }"#;

    /// "Cancel a refund request" response from the N-Genius docs (trimmed): a captured payment whose refund
    /// was voided.
    const VOIDED: &str = r#"{
        "reference": "8a126558-daef-4681-84c4-680307bec24f",
        "state": "CAPTURED",
        "amount": { "currencyCode": "AED", "value": 9876543 },
        "orderReference": "b65ad2c0-19d0-420d-addf-76f379d66fa2",
        "_embedded": {
            "cnp:capture": [{
                "_links": { "cnp:refund": { "href": "https://api-gateway.sandbox.ngenius-payments.com/transactions/outlets/670bfc06-63d6-472b-af75-ad0207ac44f5/orders/b65ad2c0-19d0-420d-addf-76f379d66fa2/payments/8a126558-daef-4681-84c4-680307bec24f/captures/71d099d4-6f53-4b3c-9119-e85a847d4a0f/refund" } },
                "amount": { "currencyCode": "AED", "value": 9876543 },
                "createdTime": "2025-04-25T11:06:07.974842259Z",
                "state": "SUCCESS"
            }],
            "cnp:refund": [{ "amount": { "currencyCode": "AED", "value": 9876543 }, "createdTime": "2025-04-25T11:07:37.547964622Z", "state": "VOID" }]
        }
    }"#;

    const SANDBOX: &str = "api-gateway.sandbox.ngenius-payments.com";
    const OUTLET: &str = "670bfc06-63d6-472b-af75-ad0207ac44f5";
    const REFUND_ID: &str = "0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6b";

    fn refund_input(reference: &str, amount: &str, refund_id: &str) -> fiscenvo::PaymentRefund {
        serde_json::from_value(json!({ "reference": reference, "amount": amount, "currency": "AED", "reason": null,
                                       "refund_id": refund_id, "refund_reference": null }))
        .unwrap()
    }

    #[test]
    fn refund_requests_are_checked_before_sending() {
        assert_eq!(refund_value(&refund_input(REF, "76543.21", REFUND_ID)), Ok(7654321));
        assert!(refund_value(&refund_input("../orders", "1", REFUND_ID)).is_err());
        assert!(refund_value(&refund_input(REF, "1.005", REFUND_ID)).is_err());
        assert!(refund_value(&refund_input(REF, "0", REFUND_ID)).is_err());
        for bad in ["", "0193b6a4", "0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6g", "0193b6a47c1e-7d2a-9f00-1c2d3e4f5a6b-"] {
            assert!(refund_value(&refund_input(REF, "1", bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_refund_is_read_from_its_payment() {
        let payment: Value = serde_json::from_str(REFUNDED).unwrap();
        let listed = refunds(&payment);
        assert_eq!(listed, vec![("56515e58-1f91-4f50-91bf-2061e87767e0".into(), 7654321, "SUCCESS".into())]);
        let answer = refund_answer(&listed[0]);
        assert_eq!(answer.status, fiscenvo::RefundStatus::Refunded);
        assert_eq!(answer.refund_reference.as_deref(), Some("56515e58-1f91-4f50-91bf-2061e87767e0"));
        assert_eq!(answer.message, None);
        // A voided refund has no link: its creation time names it, and it refunded nothing.
        let voided: Value = serde_json::from_str(VOIDED).unwrap();
        let listed = refunds(&voided);
        assert_eq!(listed, vec![("2025-04-25T11:07:37.547964622Z".into(), 9876543, "VOID".into())]);
        assert_eq!(refund_answer(&listed[0]).status, fiscenvo::RefundStatus::Failed);
        let requested = ("x".to_string(), 1, "REQUESTED".to_string());
        assert_eq!(refund_answer(&requested).status, fiscenvo::RefundStatus::Pending, "anything unknown waits");
    }

    #[test]
    fn only_a_refund_that_was_not_there_before_is_ours() {
        let payment: Value = serde_json::from_str(REFUNDED).unwrap();
        let listed = refunds(&payment);
        let id = "56515e58-1f91-4f50-91bf-2061e87767e0";
        assert_eq!(new_refund(&listed, &[], 7654321).map(|r| r.0.as_str()), Some(id));
        assert_eq!(new_refund(&listed, &[json!(id)], 7654321), None, "it was there before: not ours");
        assert_eq!(new_refund(&listed, &[], 100), None, "another amount");
    }

    #[test]
    fn asked_again_a_refund_is_never_sent_twice_nor_guessed() {
        use fiscenvo::RefundStatus::*;
        assert!(earlier(&Value::Null, REF).is_none(), "never sent: send it");
        // N-Genius' answer was kept: its refund id is read again, a refusal repeated.
        let payment: Value = serde_json::from_str(REFUNDED).unwrap();
        let done = refund_answer(&refunds(&payment)[0]);
        let kept = earlier(&json!({ "answer": done }), REF).unwrap();
        assert_eq!(kept.refund_reference.as_deref(), Some("56515e58-1f91-4f50-91bf-2061e87767e0"));
        let no = refund_note(Failed, "N-Genius answered 400: Invalid amount");
        assert_eq!(earlier(&json!({ "answer": no }), REF).unwrap().status, Failed);
        // Sent with its answer lost (and 1.1.0's list of earlier refunds): pending for an admin, even with a
        // new refund of the same amount listed now, which could be another credit note's.
        for lost in [json!({ "sent": true }), json!([]), json!(["56515e58-1f91-4f50-91bf-2061e87767e0"])] {
            let a = earlier(&lost, REF).unwrap();
            assert_eq!((a.status, a.refund_reference), (Pending, None), "{lost}");
            assert!(a.message.unwrap().contains(&format!("check order {REF} in the N-Genius portal")));
        }
    }

    #[test]
    fn refunds_go_to_the_payments_own_link_on_the_same_order() {
        let order_ref = "b65ad2c0-19d0-420d-addf-76f379d66fa2";
        let captured: Value = serde_json::from_str(VOIDED).unwrap();
        assert_eq!(
            refund_path(&captured, SANDBOX, OUTLET, order_ref).as_deref(),
            Some(
                "/transactions/outlets/670bfc06-63d6-472b-af75-ad0207ac44f5/orders/b65ad2c0-19d0-420d-addf-76f379d66fa2/payments/8a126558-daef-4681-84c4-680307bec24f/captures/71d099d4-6f53-4b3c-9119-e85a847d4a0f/refund"
            )
        );
        assert_eq!(refund_path(&captured, "api-gateway.ngenius-payments.com", OUTLET, order_ref), None, "other host");
        assert_eq!(refund_path(&captured, SANDBOX, OUTLET, REF), None, "another order");
        let mut purchased = status_with("PURCHASED", "2025-04-15T08:25:10Z")["_embedded"]["payment"][0].clone();
        let link = format!("https://{SANDBOX}/transactions/outlets/{OUTLET}/orders/{REF}/payments/b0d21130/refund");
        purchased["_links"] = json!({ "cnp:refund": { "href": link } });
        assert_eq!(
            refund_path(&purchased, SANDBOX, OUTLET, REF),
            Some(format!("/transactions/outlets/{OUTLET}/orders/{REF}/payments/b0d21130/refund"))
        );
        purchased["_links"]["cnp:refund"]["href"] = json!(format!("{link}?x=../y"));
        assert_eq!(refund_path(&purchased, SANDBOX, OUTLET, REF), None);
        assert_eq!(refund_path(&json!({}), SANDBOX, OUTLET, REF), None);
    }

    #[test]
    fn the_refunded_payment_is_the_paid_one() {
        let order: Value = serde_json::from_str(STATUS).unwrap();
        assert!(paid_payment(&order).is_none(), "awaiting 3-D Secure");
        let mut retried = status_with("FAILED", "2025-04-15T08:25:10Z");
        let mut ok = retried["_embedded"]["payment"][0].clone();
        ok["state"] = json!("PURCHASED");
        retried["_embedded"]["payment"].as_array_mut().unwrap().push(ok);
        assert_eq!(paid_payment(&retried).unwrap()["state"], "PURCHASED");
        let refunded = json!({ "_embedded": { "payment": [serde_json::from_str::<Value>(REFUNDED).unwrap()] } });
        assert_eq!(paid_payment(&refunded).unwrap()["state"], "REFUNDED", "asked again after a full refund");
    }
}
