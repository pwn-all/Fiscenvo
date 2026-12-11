//! noon payments pay-by-link for invoices (docs/plugins/noonpay.md).
//!
//! `payment_create` initiates a `PayLink` order (`POST /payment/v1/order`, `apiOperation: INITIATE`) for the
//! amount due and returns noon's checkout page; an initiated order stays payable for 7 days (noon's default).
//! A declined card may be retried four times, and each retry is a new noon order with the same merchant
//! reference, so the reference (unique per link) is what `payment_status` reads back
//! (`GET /payment/v1/order/getbyreference/…`, the newest order of that reference). Polling is the source
//! of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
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
    Ok(json!({
        "apiOperation": "INITIATE",
        "order": { "amount": amount as f64 / 100.0, "currency": currency, "name": name.trim_end(), "reference": reference,
                   "category": category, "channel": "web", "context": "PayLink" },
        "configuration": { "paymentAction": "SALE", "allowedRetries": 4, "locale": "en" }
    }))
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
}
