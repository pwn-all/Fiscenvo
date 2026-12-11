//! Mamo Pay payment links for invoices (docs/plugins/mamo.md).
//!
//! `payment_create` creates a Mamo payment link for the amount due that takes one payment (`capacity: 1`)
//! and has no expiry date, so it stays payable until it is paid; `payment_status` reads the link back and
//! reports its captured payment. Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// API base of the `environment` setting (Mamo's "Authentication" and "Sandbox testing" pages).
fn api_base(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("https://business.mamopay.com/manage_api/v1"),
        Some("sandbox") => Ok("https://sandbox.dev.business.mamopay.com/manage_api/v1"),
        _ => Err("Choose the Mamo environment (sandbox or live) on the plugin page".into()),
    }
}

/// A link id that is safe in a URL path (Mamo's are `MB-LINK-…`).
fn is_link_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A decimal amount ("950.00", "1050.5") in minor units; `None` unless it is positive with at most two
/// decimals.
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

/// The link for `payment_create`'s input: one payment of the amount due, in the invoice's currency.
/// Mamo takes amounts as decimal numbers in major units, at least 2.
fn link_body(input: &Value) -> Result<Value, String> {
    let minor = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    if minor < 200 {
        return Err("Mamo takes payments of 2.00 or more".into());
    }
    // A JSON number is exact up to 15 significant digits.
    if minor >= 1_000_000_000_000_000 {
        return Err("The amount due is too large".into());
    }
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let title = input["description"].as_str().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Invoice");
    let title: String = title.chars().take(50).collect();
    // Within 15 digits, the shortest decimal that round-trips (what serde_json prints) is the amount itself.
    let mut body =
        json!({ "title": title, "amount": minor as f64 / 100.0, "amount_currency": currency, "capacity": 1 });
    if let Some(n) = input["number"].as_str().filter(|n| !n.is_empty()) {
        body["external_id"] = json!(n);
    }
    if let Some(e) = input["buyer"]["email"].as_str().filter(|e| e.contains('@')) {
        body["email"] = json!(e);
    }
    Ok(body)
}

/// The id and payment page of a created link.
fn created(link: &Value) -> Option<(String, String)> {
    let id = link["id"].as_str().filter(|r| is_link_id(r))?;
    let url = link["payment_url"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id.to_string(), url.to_string()))
}

/// The `payment_status` answer for a link: `paid` once one of its payments is captured (a refund leaves
/// a payment `captured`, so a refunded payment still counts as received).
fn link_status(reference: &str, link: &Value) -> Value {
    let charges = link["charges"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(c) = charges.iter().find(|c| c["status"] == "captured") else {
        let status = link["status"].as_str().unwrap_or("pending");
        return json!({ "status": status, "reference": reference });
    };
    let amount = match &c["amount"] {
        Value::Number(n) => minor_units(&n.to_string()),
        Value::String(s) => minor_units(s),
        _ => None,
    };
    let currency = c["amount_currency"].as_str().or(link["amount_currency"].as_str());
    json!({ "status": "paid", "amount": amount.map(decimal), "currency": currency,
            "date": c["created_date"].as_str().and_then(mamo_date), "reference": reference })
}

/// Mamo's payment time "2023-05-31-11-18-57" (UAE time) → "2023-05-31".
fn mamo_date(s: &str) -> Option<String> {
    let shape = |i: usize, c: u8| if i == 4 || i == 7 { c == b'-' } else { c.is_ascii_digit() };
    let d = s.get(..10).filter(|d| d.bytes().enumerate().all(|(i, c)| shape(i, c)))?;
    let (m, day): (u32, u32) = (d[5..7].parse().ok()?, d[8..10].parse().ok()?);
    ((1..=12).contains(&m) && (1..=31).contains(&day)).then(|| d.to_string())
}

/// A refusal from Mamo for people: its status and first message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why = v["errors"][0].as_str().or(v["messages"][0].as_str()).or(v["message"].as_str()).unwrap_or_default();
    let why: String = why.chars().take(200).collect();
    if why.is_empty() { format!("Mamo answered {status}") } else { format!("Mamo answered {status}: {why}") }
}

/// A call to Mamo's API with the key of the chosen environment.
fn call(method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
    let base = api_base(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Mamo API key on the plugin page"))?;
    let auth = format!("Bearer {key}");
    let headers =
        [("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = body.map(Value::to_string);
    let r = fiscenvo::http(method, &format!("{base}{path}"), &headers, body.as_deref())?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok(r.json()?)
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let body = link_body(&input).map_err(Error::msg)?;
    let link = call("POST", "/links", Some(&body))?;
    let (reference, url) = created(&link).ok_or_else(|| Error::msg("Mamo returned no payment link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_link_id(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a Mamo payment link id"))?;
    let link = call("GET", &format!("/links/{reference}"), None)?;
    let answer = link_status(reference, &link);
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("Mamo link {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create payment link" 201 response from Mamo's docs (trimmed).
    const CREATED: &str = r#"{
        "id": "MB-LINK-7A8B9C0D1E", "title": "Test Payment Link", "description": "Test description",
        "capacity": 1, "active": true, "status": "active", "amount": 10, "amount_currency": "AED",
        "external_id": null, "expiration_date": null, "link_type": "standalone",
        "payment_methods": ["card", "wallet"],
        "payment_url": "https://sandbox.dev.business.mamopay.com/pay/acme-chocolates-6f7a8b"
    }"#;

    /// "Fetch payment link info" 200 response from Mamo's docs (trimmed; card details as given there).
    const FETCHED: &str = r#"{
        "id": "MB-LINK-6F7A8B9C0D", "capacity": 1, "active": true, "status": "active",
        "amount": 100, "amount_currency": "AED",
        "payment_url": "https://sandbox.dev.business.mamopay.com/pay/acme-chocolates-6f7a8b",
        "charges": [{
            "status": "captured", "id": "PAY-6F7A8B9C0D", "amount": 100, "refund_amount": 0,
            "refund_status": "No refund", "created_date": "2023-05-31-11-18-57",
            "settlement_amount": "356.42", "settlement_currency": "AED", "settlement_date": "2023-06-05",
            "payment_method": { "type": "CREDIT VISA", "card_holder_name": "Mamo User", "card_last4": "4242", "origin": "UAE card" }
        }]
    }"#;

    const REF: &str = "MB-LINK-6F7A8B9C0D";

    fn with_charge(status: &str, amount: Value) -> Value {
        let mut link: Value = serde_json::from_str(FETCHED).unwrap();
        link["charges"][0]["status"] = json!(status);
        link["charges"][0]["amount"] = amount;
        link
    }

    #[test]
    fn amounts_go_out_as_decimal_numbers() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007",
                            "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" } });
        let body = link_body(&input).unwrap();
        assert_eq!(
            body,
            json!({ "title": "Invoice INV/2026/0007", "amount": 1050.5, "amount_currency": "AED", "capacity": 1,
                    "external_id": "INV/2026/0007", "email": "accounts@oasis.example" })
        );
        assert!(body.to_string().contains(r#""amount":1050.5,"#), "{body}");
        for (due, sent) in [("119.99", "119.99"), ("2", "2.0"), ("9999999999999.99", "9999999999999.99")] {
            let b = link_body(&json!({ "amount": due, "currency": "USD" })).unwrap();
            assert_eq!(b["amount"].to_string(), sent, "{due}");
        }
    }

    #[test]
    fn a_link_needs_a_valid_amount_of_two_or_more_and_a_currency() {
        assert_eq!(
            link_body(&json!({ "amount": "1.99", "currency": "AED" })),
            Err("Mamo takes payments of 2.00 or more".into())
        );
        for bad in ["1.005", "0", "-5", "1,000.00", "", "1e3"] {
            assert!(link_body(&json!({ "amount": bad, "currency": "AED" })).is_err(), "{bad}");
        }
        assert!(link_body(&json!({ "amount": "10000000000000", "currency": "AED" })).is_err(), "16 digits");
        assert!(link_body(&json!({ "amount": "10" })).is_err());
        assert!(link_body(&json!({ "amount": "10", "currency": "aed" })).is_err());
        let bare =
            link_body(&json!({ "amount": "10", "currency": "AED", "description": "  ", "buyer": null })).unwrap();
        assert_eq!(bare, json!({ "title": "Invoice", "amount": 10.0, "amount_currency": "AED", "capacity": 1 }));
        let long = link_body(&json!({ "amount": "10", "currency": "AED", "description": "ف".repeat(80) })).unwrap();
        assert_eq!(long["title"].as_str().unwrap().chars().count(), 50, "Mamo's title is at most 50 characters");
    }

    #[test]
    fn environments_and_link_ids() {
        assert_eq!(api_base(Some("live")), Ok("https://business.mamopay.com/manage_api/v1"));
        assert_eq!(api_base(Some("sandbox")), Ok("https://sandbox.dev.business.mamopay.com/manage_api/v1"));
        assert!(api_base(None).is_err(), "never live by accident");
        assert!(api_base(Some("production")).is_err());
        assert!(is_link_id(REF));
        for bad in ["", "../links", "MB-LINK/1", "a?b", "a b", &"a".repeat(65)] {
            assert!(!is_link_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_created_link_gives_its_id_and_page() {
        let link: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&link),
            Some((
                "MB-LINK-7A8B9C0D1E".into(),
                "https://sandbox.dev.business.mamopay.com/pay/acme-chocolates-6f7a8b".into()
            ))
        );
        let mut plain = link.clone();
        plain["payment_url"] = json!("http://business.mamopay.com/pay/x");
        assert_eq!(created(&plain), None);
        let mut odd = link;
        odd["id"] = json!("../x");
        assert_eq!(created(&odd), None);
    }

    #[test]
    fn only_a_captured_payment_is_paid() {
        let link: Value = serde_json::from_str(FETCHED).unwrap();
        assert_eq!(
            link_status(REF, &link),
            json!({ "status": "paid", "amount": "100.00", "currency": "AED", "date": "2023-05-31", "reference": REF })
        );
        assert_eq!(link_status(REF, &with_charge("captured", json!(33.99)))["amount"], "33.99");
        assert_eq!(link_status(REF, &with_charge("captured", json!("1050.5")))["amount"], "1050.50");
        for status in ["confirmation_required", "processing", "authorized", "card_verified", "failed", "voided"] {
            assert_eq!(
                link_status(REF, &with_charge(status, json!(100))),
                json!({ "status": "active", "reference": REF })
            );
        }
        // A declined card, then a successful payment.
        let mut retried = with_charge("failed", json!(100));
        let mut ok = retried["charges"][0].clone();
        ok["status"] = json!("captured");
        ok["created_date"] = json!("2023-06-01-00-05-00");
        retried["charges"].as_array_mut().unwrap().push(ok);
        assert_eq!(link_status(REF, &retried)["date"], "2023-06-01");
        let expired = json!({ "id": REF, "status": "expired", "charges": [] });
        assert_eq!(link_status(REF, &expired), json!({ "status": "expired", "reference": REF }));
        assert_eq!(link_status(REF, &json!({})), json!({ "status": "pending", "reference": REF }));
    }

    #[test]
    fn mamo_dates_are_uae_dates() {
        assert_eq!(mamo_date("2023-12-25-14-38-53").as_deref(), Some("2023-12-25"));
        for bad in ["", "2023-12", "25/12/2023-14-38", "2023-13-01-00-00-00", "2023-1a-01-00-00-00", "-"] {
            assert_eq!(mamo_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_name_the_reason_only() {
        let validation =
            r#"{"messages":["See errors"],"error_code":"VALIDATION_ERROR","errors":["amount must be greater than 0"]}"#;
        assert_eq!(api_error(422, validation), "Mamo answered 422: amount must be greater than 0");
        let auth = r#"{"messages":["Unauthorized"],"error_code":"UNAUTHORIZED"}"#;
        assert_eq!(api_error(403, auth), "Mamo answered 403: Unauthorized");
        assert_eq!(api_error(429, ""), "Mamo answered 429");
    }
}
