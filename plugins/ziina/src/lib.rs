//! Ziina payments for invoices (docs/plugins/ziina.md).
//!
//! `payment_create` creates a payment intent without `expiry` for the amount due; its `redirect_url` is
//! the hosted payment page (cards, Apple Pay, Google Pay). `payment_status` reads the intent back:
//! `completed` is paid. Ziina has no sandbox host: the `sandbox` mode sends `test: true`, which only
//! test cards can pay. Polling is the source of truth, so there is no webhook. `payment_refund` refunds
//! a completed intent under Fiscenvo's refund id, which Ziina takes as the refund's own id: asked again,
//! the plugin finds that refund instead of making another.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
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

/// Fiscenvo's refund id: a UUID, which Ziina takes as the id of the refund ("client generated UUID").
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The refund for `payment_refund`'s input, in base units, with Fiscenvo's refund id as Ziina's.
fn refund_body(input: &PaymentRefund, test: bool) -> Result<Value, String> {
    if !is_segment(&input.reference) {
        return Err("Not a Ziina payment intent id".into());
    }
    if !is_uuid(&input.refund_id) {
        return Err("Not a refund id".into());
    }
    let amount = minor_units(&input.amount).ok_or("The refund amount is not a valid amount")?;
    if input.currency.len() != 3 || !input.currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err("The refund has no currency".into());
    }
    Ok(json!({ "id": input.refund_id, "payment_intent_id": input.reference, "amount": amount,
               "currency_code": input.currency, "test": test }))
}

/// Whether `intent` can take a refund of `body`: completed, in the same currency, for at least as much.
fn refundable(intent: &Value, body: &Value) -> Result<(), String> {
    if intent["status"] != "completed" {
        return Err("The Ziina payment is not complete, so there is nothing to refund".into());
    }
    if intent["currency_code"] != body["currency_code"] {
        return Err("The Ziina payment is in another currency".into());
    }
    match (intent["amount"].as_u64(), body["amount"].as_u64()) {
        (Some(paid), Some(asked)) if asked <= paid => Ok(()),
        _ => Err("The refund is more than the Ziina payment".into()),
    }
}

/// The `payment_refund` answer for a Ziina refund: `completed` is refunded, `failed` failed (with Ziina's
/// reason), anything else is still pending.
fn refund_answer(v: &Value) -> RefundAnswer {
    let refund_reference = v["id"].as_str().filter(|id| is_segment(id)).map(str::to_string);
    let (status, message) = match v["status"].as_str() {
        Some("completed") => (RefundStatus::Refunded, None),
        Some("failed") => {
            let why: String = v["error"]["message"].as_str().unwrap_or_default().chars().take(200).collect();
            (RefundStatus::Failed, Some(if why.is_empty() { "Ziina could not make the refund".into() } else { why }))
        }
        _ => (RefundStatus::Pending, None),
    };
    RefundAnswer { status, refund_reference, message }
}

fn failed(message: String) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message) }
}

/// A request to Ziina's API with the API key, answered whatever its status.
fn send(method: &str, path: &str, body: Option<&str>) -> Result<fiscenvo::Response, Error> {
    let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Ziina API key on the plugin page"))?;
    let bearer = format!("Bearer {key}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    Ok(fiscenvo::http(method, &format!("{API}{path}"), &headers, body)?)
}

/// A call to Ziina's API; the reply and its `Date` header.
fn call(method: &str, path: &str, body: Option<&str>) -> Result<(Value, Option<String>), Error> {
    let r = send(method, path, body)?;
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

/// Refunds a completed intent under Fiscenvo's refund id. That id is the refund's id at Ziina, so the
/// plugin first reads it back: a refund made by an earlier ask (whose answer was lost) is reported, never
/// made again. Only a refund Ziina does not know is created.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let test = test_mode(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let body = match refund_body(&input, test) {
        Ok(body) => body,
        Err(why) => return Ok(Json(failed(why))),
    };
    let r = send("GET", &format!("/refund/{}", input.refund_id), None)?;
    match r.status {
        200..=299 => return Ok(Json(refund_answer(&r.json()?))),
        // Unknown to Ziina: never made, unless an earlier answer named it (then it waits to show).
        404 if input.refund_reference.is_none() => {}
        _ => return Err(Error::msg(api_error(r.status, &r.body)).into()),
    }
    let (intent, _) = call("GET", &format!("/payment_intent/{}", input.reference), None)?;
    if let Err(why) = refundable(&intent, &body) {
        return Ok(Json(failed(why)));
    }
    let r = send("POST", "/refund", Some(&body.to_string()))?;
    match r.status {
        200..=299 => Ok(Json(refund_answer(&r.json()?))),
        400 | 401 | 403 | 404 | 422 => Ok(Json(failed(api_error(r.status, &r.body)))),
        // Not known whether Ziina made it: asked again, the read above tells.
        _ => Err(Error::msg(api_error(r.status, &r.body)).into()),
    }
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

    const RID: &str = "0193b2c4-7d1e-7a00-8f00-1234567890ab";

    fn refund(amount: &str, refund_reference: Option<&str>) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": ID, "amount": amount, "currency": "AED", "reason": "Returned",
                                       "refund_id": RID, "refund_reference": refund_reference }))
        .unwrap()
    }

    #[test]
    fn the_refund_carries_our_id_and_base_units() {
        // `InitiateRefundDto` of Ziina's "Create refund": client UUID, intent id, base units ($10.50 → 1050).
        assert_eq!(
            refund_body(&refund("10.5", None), true).unwrap(),
            json!({ "id": RID, "payment_intent_id": ID, "amount": 1050, "currency_code": "AED", "test": true })
        );
        assert_eq!(refund_body(&refund("1050.50", None), false).unwrap()["amount"], 105050);
        for bad in ["0", "1.005", "-1", ""] {
            assert!(refund_body(&refund(bad, None), false).is_err(), "{bad}");
        }
        let mut odd = refund("10", None);
        odd.refund_id = "not-a-uuid".into();
        assert!(refund_body(&odd, false).is_err());
        let mut path = refund("10", None);
        path.reference = "../refund".into();
        assert!(refund_body(&path, false).is_err());
        let mut lower = refund("10", None);
        lower.currency = "aed".into();
        assert!(refund_body(&lower, false).is_err());
        assert!(is_uuid(RID) && !is_uuid(&RID.replace('-', "x")) && !is_uuid(&RID[1..]));
    }

    #[test]
    fn only_a_completed_intent_in_its_currency_is_refunded_up_to_its_amount() {
        let intent: Value = serde_json::from_str(COMPLETED).unwrap(); // AED 10.50
        assert_eq!(refundable(&intent, &refund_body(&refund("10.50", None), false).unwrap()), Ok(()));
        assert_eq!(refundable(&intent, &refund_body(&refund("4", None), false).unwrap()), Ok(()), "partial");
        assert!(refundable(&intent, &refund_body(&refund("10.51", None), false).unwrap()).is_err());
        let mut usd = refund("1", None);
        usd.currency = "USD".into();
        assert!(refundable(&intent, &refund_body(&usd, false).unwrap()).is_err());
        let mut open = intent.clone();
        open["status"] = json!("requires_payment_instrument");
        assert!(refundable(&open, &refund_body(&refund("1", None), false).unwrap()).is_err());
    }

    #[test]
    fn refund_statuses() {
        // `RefundDto` of Ziina's "Create refund" and "Get refund by Id".
        let mut v = json!({ "id": RID, "payment_intent_id": ID, "amount": 1050, "currency_code": "AED",
                            "status": "pending", "created_at": "1712345678901", "error": null });
        let pending = refund_answer(&v);
        assert_eq!((pending.status, pending.refund_reference.as_deref()), (RefundStatus::Pending, Some(RID)));
        v["status"] = json!("completed");
        assert_eq!(refund_answer(&v).status, RefundStatus::Refunded);
        v["status"] = json!("failed");
        v["error"] = json!({ "message": "Insufficient balance", "code": "400" });
        let failed = refund_answer(&v);
        assert_eq!((failed.status, failed.message.as_deref()), (RefundStatus::Failed, Some("Insufficient balance")));
        v["error"] = Value::Null;
        assert_eq!(refund_answer(&v).message.as_deref(), Some("Ziina could not make the refund"));
        assert_eq!(refund_answer(&json!({})).status, RefundStatus::Pending, "unknown is never failed");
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
