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

    /// A call to the payment API; a refused (expired) token is replaced once.
    fn call(&self, method: &str, path: &str, body: Option<&str>) -> Result<Value, Error> {
        let url = format!("https://{}{path}", self.host);
        let send = |token: String| {
            let bearer = format!("Bearer {token}");
            let headers =
                [("authorization", bearer.as_str()), ("content-type", PAYMENT_TYPE), ("accept", PAYMENT_TYPE)];
            fiscenvo::http(method, &url, &headers, body)
        };
        let mut r = send(self.token(false)?)?;
        if matches!(r.status, 401 | 403) {
            r = send(self.token(true)?)?;
        }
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
}
