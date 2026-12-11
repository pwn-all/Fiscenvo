//! Ziina payments for invoices (docs/plugins/ziina.md).
//!
//! `payment_create` creates a payment intent without `expiry` for the amount due; its `redirect_url` is
//! the hosted payment page (cards, Apple Pay, Google Pay). `payment_status` reads the intent back:
//! `completed` is paid. Ziina has no sandbox host: the `sandbox` mode sends `test: true`, which only
//! test cards can pay. Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

const API: &str = "https://api-v2.ziina.com/api";

/// `test` of the `environment` setting; no default, so live money is never asked for by accident.
fn test_mode(name: Option<&str>) -> Result<bool, String> {
    match name {
        Some("live") => Ok(false),
        Some("sandbox") => Ok(true),
        _ => Err("Choose the Ziina mode (sandbox or live) on the plugin page".into()),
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

/// The payment intent for `payment_create`'s input: the amount due in base units ("10 AED = 1000"),
/// the invoice's currency and its title as the message on the payment page.
fn intent_body(input: &Value, test: bool) -> Result<Value, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let message = input["description"].as_str().map(str::trim).filter(|m| !m.is_empty()).unwrap_or("Invoice");
    Ok(json!({ "amount": amount, "currency_code": currency, "message": message, "test": test }))
}

/// A payment intent id that is safe in a URL path (Ziina uses UUIDs).
fn is_segment(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The id and payment page of a created intent.
fn created(v: &Value) -> Option<(String, String)> {
    let id = v["id"].as_str().filter(|id| is_segment(id))?;
    let url = v["redirect_url"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id.to_string(), url.to_string()))
}

/// The `payment_status` answer for an intent. Ziina's intent carries only its creation time, so a paid
/// one is dated `today`: the UAE date on which Fiscenvo first sees it completed.
fn intent_status(reference: &str, v: &Value, today: Option<String>) -> Value {
    let status = v["status"].as_str().unwrap_or("pending");
    if status != "completed" {
        return json!({ "status": status, "reference": reference });
    }
    json!({ "status": "paid", "amount": v["amount"].as_u64().filter(|a| *a > 0).map(decimal),
            "currency": v["currency_code"], "date": today, "reference": reference })
}

/// The UAE date of an HTTP `Date` header (IMF-fixdate, always GMT): "Thu, 11 Dec 2026 21:31:00 GMT" →
/// "2026-12-12".
fn http_date(h: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mut w = h.split_whitespace().skip(1);
    let (d, mon, y, t, zone) = (w.next()?, w.next()?, w.next()?, w.next()?, w.next()?);
    let m = MONTHS.iter().position(|x| x.eq_ignore_ascii_case(mon))? + 1;
    if zone != "GMT" || d.len() != 2 || y.len() != 4 || t.len() != 8 {
        return None;
    }
    uae_date(&format!("{y}-{m:02}-{d}T{t}Z"))
}

/// The date in the UAE (UTC+4) of a UTC timestamp: "2025-04-15T21:25:10Z" → "2025-04-16".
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

/// A refusal from Ziina for people: its status and message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
    if why.is_empty() { format!("Ziina answered {status}") } else { format!("Ziina answered {status}: {why}") }
}

/// A call to Ziina's API with the API key; the reply and its `Date` header.
fn call(method: &str, path: &str, body: Option<&str>) -> Result<(Value, Option<String>), Error> {
    let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Ziina API key on the plugin page"))?;
    let bearer = format!("Bearer {key}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let r = fiscenvo::http(method, &format!("{API}{path}"), &headers, body)?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok((r.json()?, r.headers.get("date").cloned()))
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let test = test_mode(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let body = intent_body(&input, test).map_err(Error::msg)?;
    let (intent, _) = call("POST", "/payment_intent", Some(&body.to_string()))?;
    let (reference, url) = created(&intent).ok_or_else(|| Error::msg("Ziina returned no payment page"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_segment(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a Ziina payment intent id"))?;
    let (intent, date) = call("GET", &format!("/payment_intent/{reference}"), None)?;
    let answer = intent_status(reference, &intent, date.as_deref().and_then(http_date));
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log(
            "warn",
            &format!("Ziina payment intent {reference} is complete but its amount or date is unreadable"),
        );
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "3fa85f64-5717-4562-b3fc-2c963f66afa6";

    /// The "completed" payment intent of Ziina's webhook example (the `data` object, as `GET` returns it).
    const COMPLETED: &str = r#"{
        "id": "3fa85f64-5717-4562-b3fc-2c963f66afa6", "account_id": "3fa85f64-5717-4562-b3fc-2c963f66afa6",
        "amount": 1050, "tip_amount": 0, "vat_amount": 0, "currency_code": "AED", "created_at": "1712345678901",
        "status": "completed", "operation_id": "3fa85f64-5717-4562-b3fc-2c963f66afa6",
        "settled": { "amount": 1050, "tip_amount": 0, "vat_amount": 0, "currency_code": "AED" },
        "card_details": { "card_last_four": "6789", "card_brand": "mastercard", "card_funding_type": "credit" }
    }"#;

    #[test]
    fn modes_have_no_default() {
        assert_eq!(test_mode(Some("sandbox")), Ok(true));
        assert_eq!(test_mode(Some("live")), Ok(false));
        assert!(test_mode(None).is_err(), "never live by accident");
        assert!(test_mode(Some("test")).is_err());
    }

    #[test]
    fn the_intent_carries_the_amount_in_fils() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007", "buyer": { "name": "Oasis", "email": "a@oasis.example" } });
        assert_eq!(
            intent_body(&input, true).unwrap(),
            json!({ "amount": 105050, "currency_code": "AED", "message": "Invoice INV/2026/0007", "test": true })
        );
        // "if you wish to charge 100 AED, the amount parameter should be 10000"
        assert_eq!(intent_body(&json!({ "amount": "100", "currency": "AED" }), false).unwrap()["amount"], 10000);
        assert_eq!(intent_body(&json!({ "amount": "10.50", "currency": "USD" }), false).unwrap()["amount"], 1050);
        assert!(intent_body(&json!({ "amount": "1.005", "currency": "AED" }), false).is_err());
        assert!(intent_body(&json!({ "amount": "0", "currency": "AED" }), false).is_err());
        assert!(intent_body(&json!({ "amount": "10" }), false).is_err());
    }

    #[test]
    fn a_created_intent_gives_its_id_and_page() {
        let mut v: Value = serde_json::from_str(COMPLETED).unwrap();
        v["status"] = json!("requires_payment_instrument");
        // Ziina's docs show no example link: this one is made up on the embedded checkout's origin.
        v["redirect_url"] = json!("https://pay.ziina.com/payment_intent/3fa85f64-5717-4562-b3fc-2c963f66afa6");
        assert_eq!(
            created(&v),
            Some((ID.into(), "https://pay.ziina.com/payment_intent/3fa85f64-5717-4562-b3fc-2c963f66afa6".into()))
        );
        let mut plain = v.clone();
        plain["redirect_url"] = json!("http://pay.ziina.com/x");
        assert_eq!(created(&plain), None);
        v["id"] = json!("../refund");
        assert_eq!(created(&v), None);
    }

    #[test]
    fn only_completed_is_paid() {
        let v: Value = serde_json::from_str(COMPLETED).unwrap();
        assert_eq!(
            intent_status(ID, &v, Some("2026-12-11".into())),
            json!({ "status": "paid", "amount": "10.50", "currency": "AED", "date": "2026-12-11", "reference": ID })
        );
        for s in ["requires_payment_instrument", "requires_user_action", "pending", "failed", "canceled"] {
            let mut other = v.clone();
            other["status"] = json!(s);
            assert_eq!(intent_status(ID, &other, Some("2026-12-11".into())), json!({ "status": s, "reference": ID }));
        }
        assert_eq!(intent_status(ID, &v, None)["date"], Value::Null, "no date, nothing recorded");
    }

    #[test]
    fn http_dates_become_uae_dates() {
        assert_eq!(http_date("Thu, 11 Dec 2026 13:31:00 GMT").as_deref(), Some("2026-12-11"));
        assert_eq!(http_date("Thu, 11 Dec 2026 20:00:00 GMT").as_deref(), Some("2026-12-12"));
        assert_eq!(http_date("Wed, 31 Dec 2025 23:59:59 GMT").as_deref(), Some("2026-01-01"));
        for bad in [
            "",
            "11 Dec 2026",
            "Thu, 11 Dex 2026 13:31:00 GMT",
            "Thu, 11 Dec 2026 13:31:00 +0400",
            "Thu, 1 Dec 2026 13:31:00 GMT",
        ] {
            assert_eq!(http_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_name_the_reason_only() {
        assert_eq!(
            api_error(400, r#"{"message":"Amount is below minimum","code":"400"}"#),
            "Ziina answered 400: Amount is below minimum"
        );
        assert_eq!(api_error(500, "oops"), "Ziina answered 500");
    }
}
