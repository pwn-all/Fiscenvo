//! Tap Payments invoice links for invoices, with refunds (docs/plugins/tap.md).
//!
//! `payment_create` creates a Tap invoice (Invoices API) for the amount due, payable only in the invoice's
//! currency and not sent by Tap (Fiscenvo shares the link). Tap requires a due date and an expiry: they are
//! computed from the invoice's due date and today, as the sandbox has no clock. `payment_status` reads the
//! invoice back; `PAID` is paid, at its captured charge's amount and date. The reference stays the Tap
//! invoice id, so a payment is recorded once whatever the invoice lists. `payment_refund` refunds that
//! charge through the Refunds API with Fiscenvo's refund id as Tap's idempotent string and merchant
//! reference, and looks for a refund carrying it first, so asking again never refunds twice. Polling is
//! the source of truth: no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

const API: &str = "https://api.tap.company/v2";
/// How long a link stays payable after the invoice's due date (Tap requires an expiry).
const GRACE_DAYS: i64 = 30;
const DAY_MS: i64 = 86_400_000;
/// The UAE is UTC+4 all year.
const UAE_OFFSET_MS: i64 = 4 * 3_600_000;

/// The secret key of the chosen environment: Tap has one API host, and the key (`sk_test_…` or
/// `sk_live_…`) decides whether money moves, so a key of the other environment is refused.
fn check_key(environment: Option<&str>, key: Option<&str>) -> Result<String, String> {
    let prefix = match environment {
        Some("test") => "sk_test_",
        Some("live") => "sk_live_",
        _ => return Err("Choose the Tap environment (test or live) on the plugin page".into()),
    };
    let key = key.map(str::trim).filter(|k| !k.is_empty()).ok_or("Set the Tap secret key on the plugin page")?;
    if !key.starts_with(prefix) {
        return Err(format!("The Tap secret key must be the {prefix}… key of the chosen environment"));
    }
    Ok(key.to_string())
}

/// A Tap object id with its prefix (`inv_…`, `chg_…`, `re_…`), safe in a URL path.
fn is_id(s: &str, prefix: &str) -> bool {
    s.len() > prefix.len()
        && s.len() <= 64
        && s.starts_with(prefix)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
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

/// Tap amounts are numbers in major units (`13`, `1050.5`): as a decimal string, `None` beyond two decimals.
fn tap_amount(v: &Value) -> Option<String> {
    let text = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    minor_units(&text).map(decimal)
}

/// Days since 1970-01-01 of a civil date (H. Hinnant's algorithm) and back.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `YYYY-MM-DD` as days since the epoch; `None` unless it is a real date.
fn parse_date(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let shape = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    if !shape {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s[r].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let days = days_from_civil(y, m, d);
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

/// The UAE date of a Tap timestamp (epoch milliseconds, a number or a string).
fn uae_date(ms: &Value) -> Option<String> {
    let ms = ms.as_i64().or_else(|| ms.as_str()?.parse().ok()).filter(|ms| *ms > 0)?;
    let (y, m, d) = civil_from_days((ms + UAE_OFFSET_MS).div_euclid(DAY_MS));
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// Tap's `due` and `expiry` in epoch milliseconds (as all of Tap's examples send them): the end of the
/// invoice's due date in the UAE, or of today when it has none or is overdue, and GRACE_DAYS after that.
fn due_and_expiry(due_date: Option<&str>, today: Option<&str>) -> Result<(i64, i64), String> {
    let today = today.and_then(parse_date).ok_or("Fiscenvo gave no valid date of today")?;
    let day = due_date.and_then(parse_date).map_or(today, |d| d.max(today));
    let end = (day + 1) * DAY_MS - UAE_OFFSET_MS - 1000; // 23:59:59 in Dubai
    Ok((end, end + GRACE_DAYS * DAY_MS))
}

fn text(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect())
}

/// The Tap invoice for `payment_create`'s input: one line for the amount due, in major units as Tap's
/// examples send them (`"amount": 1050.5`), and the payer as frozen on the invoice.
fn invoice_body(input: &Value) -> Result<Value, String> {
    let minor = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let (due, expiry) = due_and_expiry(input["due_date"].as_str(), input["today"].as_str())?;
    let amount = minor as f64 / 100.0; // exact to the cent: serde_json prints the shortest form, 1050.5
    let description = text(&input["description"], 100).unwrap_or_else(|| "Invoice".into());
    // Tap wants a first name; the last word of the customer's name is the last name.
    let name = text(&input["buyer"]["name"], 100).unwrap_or_else(|| "Customer".into());
    let mut customer = match name.rsplit_once(' ') {
        Some((first, last)) => json!({ "first_name": first.trim(), "last_name": last }),
        None => json!({ "first_name": name }),
    };
    if let Some(email) = text(&input["buyer"]["email"], 100).filter(|e| e.contains('@')) {
        customer["email"] = json!(email);
    }
    let mut body = json!({
        "due": due, "expiry": expiry, "description": description,
        // Fiscenvo shares the link itself: Tap sends the customer no email or SMS about it.
        "notifications": { "dispatch": false },
        // Only the invoice's currency: an empty list lets the payer pick any currency of the account.
        "currencies": [currency],
        "customer": customer,
        "order": { "amount": amount, "currency": currency,
                   "items": [{ "name": description, "amount": amount, "currency": currency, "quantity": 1 }] },
    });
    let reference: serde_json::Map<String, Value> =
        [("invoice", text(&input["number"], 64)), ("order", text(&input["invoice_id"], 64))]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), json!(v?))))
            .collect();
    if !reference.is_empty() {
        body["reference"] = Value::Object(reference);
    }
    Ok(body)
}

/// The invoice id and link of a created invoice.
fn created(v: &Value) -> Option<(String, String)> {
    let id = v["id"].as_str().filter(|i| is_id(i, "inv_"))?;
    let url = v["url"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id.to_string(), url.to_string()))
}

/// The captured charge among an invoice's `transactions` (earlier attempts may have failed).
fn captured(inv: &Value) -> Option<&Value> {
    let transactions = inv["transactions"].as_array()?;
    transactions.iter().find(|t| t["status"] == "CAPTURED" && t["id"].as_str().is_some_and(|i| is_id(i, "chg_")))
}

/// The `payment_status` answer for a Tap invoice: `PAID` is paid, at the captured charge's amount,
/// currency and UAE date (the invoice's amount and no date, which Fiscenvo then sets, when Tap lists no
/// captured charge). `CREATED` waits; `EXPIRED`, `CANCELLED` and others record nothing.
fn invoice_status(reference: &str, inv: &Value) -> Value {
    match inv["status"].as_str() {
        Some("PAID") => {}
        Some("CREATED" | "SAVED") | None => return json!({ "status": "pending", "reference": reference }),
        Some(s) => return json!({ "status": s.to_ascii_lowercase(), "reference": reference }),
    }
    match captured(inv) {
        Some(c) => {
            let t = &c["transaction"];
            let at = if t["date"]["completed"].is_null() { &t["created"] } else { &t["date"]["completed"] };
            json!({ "status": "paid", "amount": tap_amount(&c["amount"]), "currency": c["currency"],
                    "date": uae_date(at), "reference": reference })
        }
        None => json!({ "status": "paid", "amount": tap_amount(&inv["amount"]), "currency": inv["currency"],
                        "reference": reference }),
    }
}

/// The charge to refund for a paid invoice, in the refund's currency.
fn refundable_charge<'a>(inv: &'a Value, currency: &str) -> Result<&'a str, String> {
    let c = captured(inv).ok_or("Tap lists no captured charge for this invoice: refund it in Tap's dashboard")?;
    if !c["currency"].as_str().is_some_and(|cur| cur.eq_ignore_ascii_case(currency)) {
        return Err(format!("The Tap payment was not in {currency}: refund it in Tap's dashboard"));
    }
    Ok(c["id"].as_str().unwrap_or_default())
}

/// The refund request: Fiscenvo's refund id is Tap's idempotent string (one refund for 24 hours) and the
/// merchant reference (to find it again later).
fn refund_body(charge: &str, r: &PaymentRefund) -> Result<Value, String> {
    let minor = minor_units(&r.amount).ok_or("The refund amount is not a valid amount")?;
    let mut body = json!({
        "charge_id": charge, "amount": minor as f64 / 100.0, "currency": r.currency,
        "reason": "requested_by_customer",
        "reference": { "merchant": r.refund_id, "idempotent": r.refund_id },
    });
    if let Some(why) = r.reason.as_ref().and_then(|w| text(&json!(w), 200)) {
        body["description"] = json!(why);
    }
    Ok(body)
}

/// The refund made earlier for `refund_id` among a charge's refunds (`POST /refunds/list`).
fn ours<'a>(list: &'a Value, refund_id: &str) -> Option<&'a Value> {
    list["refunds"].as_array()?.iter().find(|r| r["reference"]["merchant"] == refund_id)
}

/// Tap's refund as Fiscenvo's answer: `REFUNDED` is done; `DECLINED`, `FAILED`, `RESTRICTED` and
/// `REJECTED` (refund logic v2) made nothing; `PENDING`, `ACCEPTED`, `UNKNOWN`, `TIMED_OUT` and anything
/// else are asked again.
fn refund_answer(r: &Value) -> Result<RefundAnswer, String> {
    let id = r["id"].as_str().filter(|i| is_id(i, "re_")).ok_or("Tap returned no refund")?;
    let status = match r["status"].as_str() {
        Some("REFUNDED") => RefundStatus::Refunded,
        Some("DECLINED" | "FAILED" | "RESTRICTED" | "REJECTED") => RefundStatus::Failed,
        _ => RefundStatus::Pending,
    };
    let message = (status == RefundStatus::Failed)
        .then(|| text(&r["response"]["message"], 200).map(|m| format!("Tap: {m}")))
        .flatten();
    Ok(RefundAnswer { status, refund_reference: Some(id.to_string()), message })
}

fn failed(message: String) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message) }
}

/// A refusal from Tap for people: its status and first error description, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why = [&v["errors"][0]["description"], &v["error"]["description"], &v["message"]]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or_default();
    let why: String = why.chars().take(200).collect();
    if why.is_empty() { format!("Tap answered {status}") } else { format!("Tap answered {status}: {why}") }
}

fn key() -> Result<String, Error> {
    let environment = fiscenvo::setting("environment")?;
    check_key(environment.as_str(), fiscenvo::secret("secret_key")?.as_deref()).map_err(Error::msg)
}

fn send(key: &str, method: &str, path: &str, body: Option<&Value>) -> Result<fiscenvo::Response, Error> {
    let bearer = format!("Bearer {key}");
    let headers =
        [("authorization", bearer.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = body.map(Value::to_string);
    Ok(fiscenvo::http(method, &format!("{API}{path}"), &headers, body.as_deref())?)
}

fn call(key: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
    let r = send(key, method, path, body)?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok(r.json()?)
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let body = invoice_body(&input).map_err(Error::msg)?;
    let invoice = call(&key()?, "POST", "/invoices/", Some(&body))?;
    let (reference, url) = created(&invoice).ok_or_else(|| Error::msg("Tap returned no invoice link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_id(r, "inv_"));
    let reference = reference.ok_or_else(|| Error::msg("Not a Tap invoice id"))?;
    let invoice = call(&key()?, "GET", &format!("/invoices/{reference}"), None)?;
    Ok(Json(invoice_status(reference, &invoice)))
}

#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let key = key()?;
    if let Some(id) = input.refund_reference.as_deref() {
        if !is_id(id, "re_") {
            return Err(Error::msg("Not a Tap refund id").into());
        }
        let refund = call(&key, "GET", &format!("/refunds/{id}"), None)?;
        return Ok(Json(refund_answer(&refund).map_err(Error::msg)?));
    }
    if !is_id(&input.reference, "inv_") {
        return Ok(Json(failed("Not a Tap invoice id: refund it in Tap's dashboard".into())));
    }
    let invoice = call(&key, "GET", &format!("/invoices/{}", input.reference), None)?;
    let charge = match refundable_charge(&invoice, &input.currency) {
        Ok(c) => c,
        Err(why) => return Ok(Json(failed(why))),
    };
    // An earlier answer may have been lost: the refund made then carries our refund id.
    // shortcut: reads the first 50 refunds of the charge only, enough for one invoice's partial refunds.
    let list = call(&key, "POST", "/refunds/list", Some(&json!({ "charges": [charge], "limit": 50 })))?;
    if let Some(refund) = ours(&list, &input.refund_id) {
        return Ok(Json(refund_answer(refund).map_err(Error::msg)?));
    }
    let body = refund_body(charge, &input).map_err(Error::msg)?;
    let r = send(&key, "POST", "/refunds/", Some(&body))?;
    match r.status {
        200..=299 => Ok(Json(refund_answer(&r.json()?).map_err(Error::msg)?)),
        // Tap refused the request (amount, state of the charge, key): no refund was made.
        400..=499 if r.status != 429 => Ok(Json(failed(api_error(r.status, &r.body)))),
        _ => Err(Error::msg(api_error(r.status, &r.body)).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create an Invoice" response from Tap's API reference (trimmed).
    const CREATED: &str = r#"{
        "object": "invoice", "live_mode": false, "api_version": "V1.2",
        "id": "inv_9eaR1311012NSf3527897", "method": "CREATE", "status": "CREATED",
        "amount": 12, "currency": "KWD", "created": 1690184054897, "updated": 1690184064008,
        "url": "https://invoices.sandbox.tap.company/invoice/inv_9eaR1311012NSf3527897",
        "draft": false, "due": 1690268010000, "expiry": 1690268010000, "mode": "INVOICE"
    }"#;

    /// The paid invoice of Tap's "Invoices" overview (trimmed), with its captured KNET charge.
    const PAID: &str = r#"{
        "object": "invoice", "live_mode": false, "api_version": "V1.1",
        "id": "inv_kN0e13110124xGi527019", "method": "GET", "status": "PAID", "track": "PAYMENT_CAPTURED",
        "amount": 13, "currency": "KWD", "timezone": "UTC +3:00", "created": 1574284348019,
        "transactions": [{
            "id": "chg_Br9b3120190018n5PB2111447", "object": "charge", "status": "CAPTURED",
            "amount": 13, "currency": "KWD",
            "transaction": { "timezone": "UTC+03:00", "created": "1574295511494", "authorization_id": "B14367" },
            "reference": { "track": "tck_Pj2i3120190018Mq2y2111635", "payment": "3121190018116353001",
                           "gateway": "201932557785983", "transaction": "INV_00001", "order": "ORD_0001" },
            "response": { "code": "000", "message": "Captured" },
            "source": { "payment_method": "KNET", "id": "src_kw.knet" }
        }]
    }"#;

    /// "Create a Refund" sample response (refund logic v1) and "Retrieve a Refund" example.
    const REFUNDED: &str = r#"{
        "id": "re_xxxx", "object": "refund", "api_version": "V2", "live_mode": false, "amount": 3.0,
        "charge_id": "chg_xxxx", "created": "1723481040882", "date": "1723481042085", "currency": "AED",
        "status": "REFUNDED", "response": { "code": "000", "message": "Refunded" }
    }"#;
    const PENDING: &str = r#"{
        "id": "re_ndf8s6d7fsdfn", "object": "refund", "api_version": "V1.2", "live_mode": false, "amount": 5,
        "charge_id": "chg_dfdsg8ysfgdfdf", "created": "1323232323", "currency": "KWD", "status": "PENDING",
        "reference": { "merchant": "txn_0001" }, "response": { "code": "100", "message": "Pending" },
        "reason": "requested_by_customer"
    }"#;

    const INV: &str = "inv_kN0e13110124xGi527019";

    fn input() -> Value {
        json!({ "invoice_id": "0190a6f1-7c2e-7d1a-9b55-3f0c2e8a1d44", "number": "INV/2026/0007", "amount": "1050.5",
                "currency": "AED", "description": "Invoice INV/2026/0007",
                "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" },
                "due_date": "2027-01-31", "today": "2026-12-11", "now": "2026-12-11T08:15:00Z" })
    }

    fn refund(amount: &str, currency: &str) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": INV, "amount": amount, "currency": currency,
                                       "reason": "Returned goods", "refund_id": "6f1c0b8e-2a44-4d1e-9b3f-0c5d7e8a9b10" }))
        .unwrap()
    }

    #[test]
    fn keys_must_match_the_environment() {
        assert_eq!(
            check_key(Some("test"), Some(" sk_test_abc ")).unwrap(),
            "sk_test_abc"
        );
        assert_eq!(check_key(Some("live"), Some("sk_live_abc")).unwrap(), "sk_live_abc");
        assert!(check_key(None, Some("sk_live_abc")).is_err(), "never live by accident");
        assert!(check_key(Some("test"), Some("sk_live_abc")).is_err());
        assert!(check_key(Some("live"), Some("sk_test_abc")).is_err());
        assert!(check_key(Some("live"), Some("pk_live_abc")).is_err(), "a public key cannot call the API");
        assert!(check_key(Some("live"), None).is_err());
    }

    #[test]
    fn ids_are_safe_in_paths() {
        assert!(is_id(INV, "inv_") && is_id("re_Du4e2018121l2RN2112908", "re_"));
        for bad in ["inv_", "inv_../x", "inv_a/b", "inv_a?b", "chg_abc", &format!("inv_{}", "a".repeat(61))] {
            assert!(!is_id(bad, "inv_"), "{bad}");
        }
    }

    #[test]
    fn amounts() {
        assert_eq!(minor_units("950.00"), Some(95000));
        assert_eq!(minor_units("1050.5"), Some(105050));
        for bad in ["1.005", "0", "0.00", "-1", "1,000.00", "", ".5", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!(tap_amount(&json!(13)).as_deref(), Some("13.00"));
        assert_eq!(tap_amount(&json!(3.0)).as_deref(), Some("3.00"));
        assert_eq!(tap_amount(&json!(1050.5)).as_deref(), Some("1050.50"));
        assert_eq!(tap_amount(&json!("0.29")).as_deref(), Some("0.29"));
        assert_eq!(tap_amount(&json!(22.159)), None, "three decimals (KWD) are not taken");
        assert_eq!(tap_amount(&json!(0)), None);
        assert_eq!(tap_amount(&Value::Null), None);
    }

    #[test]
    fn dates_and_epochs() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(parse_date("2026-12-11"), Some(20798));
        assert_eq!(parse_date("2024-02-29"), Some(19782));
        for bad in ["2025-02-29", "2026-13-01", "2026-+1-01", "2026-1-01", "26-12-11", ""] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        for d in [-1000, 0, 11_016, 20_798, 50_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        // Tap's timestamps: 2019-11-21T00:18:31Z, 2024-09-26T23:44:40Z (the next day in Dubai).
        assert_eq!(uae_date(&json!("1574295511494")).as_deref(), Some("2019-11-21"));
        assert_eq!(uae_date(&json!(1727394280470_i64)).as_deref(), Some("2024-09-27"));
        assert_eq!(uae_date(&json!("x")), None);
        assert_eq!(uae_date(&Value::Null), None);
    }

    #[test]
    fn due_and_expiry_come_from_the_invoice_and_today() {
        // Due 2027-01-31: its end in Dubai (2027-01-31T19:59:59Z), payable 30 days more.
        assert_eq!(due_and_expiry(Some("2027-01-31"), Some("2026-12-11")), Ok((1801425599000, 1804017599000)));
        // No due date, or overdue: from the end of today (2026-12-11T19:59:59Z).
        assert_eq!(due_and_expiry(None, Some("2026-12-11")), Ok((1797019199000, 1799611199000)));
        assert_eq!(due_and_expiry(Some("2026-11-01"), Some("2026-12-11")), Ok((1797019199000, 1799611199000)));
        assert_eq!(due_and_expiry(Some("not a date"), Some("2026-12-11")), Ok((1797019199000, 1799611199000)));
        assert!(due_and_expiry(Some("2027-01-31"), None).is_err(), "never a guessed clock");
    }

    #[test]
    fn the_invoice_request() {
        assert_eq!(
            invoice_body(&input()).unwrap(),
            json!({
                "due": 1801425599000_i64, "expiry": 1804017599000_i64, "description": "Invoice INV/2026/0007",
                "notifications": { "dispatch": false }, "currencies": ["AED"],
                "customer": { "first_name": "Oasis Retail", "last_name": "LLC", "email": "accounts@oasis.example" },
                "order": { "amount": 1050.5, "currency": "AED",
                           "items": [{ "name": "Invoice INV/2026/0007", "amount": 1050.5, "currency": "AED", "quantity": 1 }] },
                "reference": { "invoice": "INV/2026/0007", "order": "0190a6f1-7c2e-7d1a-9b55-3f0c2e8a1d44" }
            })
        );
        let mut bare = input();
        bare["buyer"] = Value::Null;
        bare["number"] = Value::Null;
        bare["amount"] = json!("0.07");
        let v = invoice_body(&bare).unwrap();
        assert_eq!(v["customer"], json!({ "first_name": "Customer" }));
        assert_eq!(v["reference"], json!({ "order": "0190a6f1-7c2e-7d1a-9b55-3f0c2e8a1d44" }));
        assert!(v.to_string().contains("\"amount\":0.07"), "{v}");
        let mut one = input();
        one["buyer"] = json!({ "name": "Fatima", "email": "not an email" });
        assert_eq!(invoice_body(&one).unwrap()["customer"], json!({ "first_name": "Fatima" }));
        for (k, bad) in
            [("amount", json!("1.005")), ("currency", json!("aed")), ("currency", Value::Null), ("today", Value::Null)]
        {
            let mut i = input();
            i[k] = bad;
            assert!(invoice_body(&i).is_err(), "{k}");
        }
    }

    #[test]
    fn a_created_invoice_gives_its_id_and_link() {
        let v: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&v),
            Some((
                "inv_9eaR1311012NSf3527897".into(),
                "https://invoices.sandbox.tap.company/invoice/inv_9eaR1311012NSf3527897".into()
            ))
        );
        let mut plain = v.clone();
        plain["url"] = json!("http://test.gocollect.io:8082/invoice/inv_9eaR1311012NSf3527897");
        assert_eq!(created(&plain), None);
        let mut odd = v;
        odd["id"] = json!("../x");
        assert_eq!(created(&odd), None);
    }

    #[test]
    fn only_a_paid_invoice_is_paid() {
        let created: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(invoice_status(INV, &created), json!({ "status": "pending", "reference": INV }));
        for (s, out) in [("EXPIRED", "expired"), ("CANCELLED", "cancelled"), ("SAVED", "pending")] {
            assert_eq!(invoice_status(INV, &json!({ "status": s })), json!({ "status": out, "reference": INV }));
        }
        let paid: Value = serde_json::from_str(PAID).unwrap();
        assert_eq!(
            invoice_status(INV, &paid),
            json!({ "status": "paid", "amount": "13.00", "currency": "KWD", "date": "2019-11-21", "reference": INV })
        );
        // A declined attempt, then the captured charge with its completion time (the next day in Dubai).
        let mut retried = paid.clone();
        let mut ok = retried["transactions"][0].clone();
        retried["transactions"][0]["status"] = json!("DECLINED");
        ok["id"] = json!("chg_second");
        ok["amount"] = json!(1050.5);
        ok["currency"] = json!("AED");
        ok["transaction"]["date"] = json!({ "created": 1727394279301_i64, "completed": 1727394280470_i64 });
        retried["transactions"].as_array_mut().unwrap().push(ok);
        assert_eq!(
            invoice_status(INV, &retried),
            json!({ "status": "paid", "amount": "1050.50", "currency": "AED", "date": "2024-09-27", "reference": INV })
        );
        // Paid without a listed charge: Tap's invoice amount, dated by Fiscenvo; the reference stays the invoice.
        let mut bare = paid;
        bare["transactions"] = json!([]);
        assert_eq!(
            invoice_status(INV, &bare),
            json!({ "status": "paid", "amount": "13.00", "currency": "KWD", "reference": INV })
        );
    }

    #[test]
    fn refunds_go_to_the_captured_charge_in_its_currency() {
        let mut paid: Value = serde_json::from_str(PAID).unwrap();
        paid["transactions"][0]["currency"] = json!("AED");
        assert_eq!(refundable_charge(&paid, "AED"), Ok("chg_Br9b3120190018n5PB2111447"));
        assert!(refundable_charge(&paid, "USD").is_err(), "currency must match");
        assert!(refundable_charge(&json!({ "status": "PAID", "transactions": [] }), "AED").is_err());
        assert_eq!(
            refund_body("chg_Br9b3120190018n5PB2111447", &refund("250.5", "AED")).unwrap(),
            json!({ "charge_id": "chg_Br9b3120190018n5PB2111447", "amount": 250.5, "currency": "AED",
                    "reason": "requested_by_customer", "description": "Returned goods",
                    "reference": { "merchant": "6f1c0b8e-2a44-4d1e-9b3f-0c5d7e8a9b10",
                                   "idempotent": "6f1c0b8e-2a44-4d1e-9b3f-0c5d7e8a9b10" } })
        );
        assert!(refund_body("chg_x1", &refund("0", "AED")).is_err());
    }

    #[test]
    fn a_refund_made_before_is_found_by_our_id() {
        let list = json!({ "object": "list", "count": 2, "has_more": false,
                           "refunds": [serde_json::from_str::<Value>(PENDING).unwrap(),
                                       { "id": "re_other", "status": "REFUNDED", "reference": { "merchant": "x" } }] });
        assert_eq!(ours(&list, "txn_0001").unwrap()["id"], "re_ndf8s6d7fsdfn");
        assert!(ours(&list, "6f1c0b8e-2a44-4d1e-9b3f-0c5d7e8a9b10").is_none());
        assert!(ours(&json!({}), "txn_0001").is_none());
    }

    #[test]
    fn refund_statuses() {
        let done = refund_answer(&serde_json::from_str(REFUNDED).unwrap()).unwrap();
        assert_eq!(
            (done.status, done.refund_reference.as_deref(), done.message),
            (RefundStatus::Refunded, Some("re_xxxx"), None)
        );
        let wait = refund_answer(&serde_json::from_str(PENDING).unwrap()).unwrap();
        assert_eq!((wait.status, wait.refund_reference.as_deref()), (RefundStatus::Pending, Some("re_ndf8s6d7fsdfn")));
        for s in ["ACCEPTED", "UNKNOWN", "TIMED_OUT", "IN_PROGRESS"] {
            assert_eq!(
                refund_answer(&json!({ "id": "re_1", "status": s })).unwrap().status,
                RefundStatus::Pending,
                "{s}"
            );
        }
        for s in ["DECLINED", "FAILED", "RESTRICTED", "REJECTED"] {
            let a =
                refund_answer(&json!({ "id": "re_1", "status": s, "response": { "message": "Declined" } })).unwrap();
            assert_eq!((a.status, a.message.as_deref()), (RefundStatus::Failed, Some("Tap: Declined")), "{s}");
        }
        assert!(refund_answer(&json!({ "status": "REFUNDED" })).is_err(), "no refund id, no answer");
    }

    #[test]
    fn errors_name_the_reason_only() {
        assert_eq!(
            api_error(400, r#"{"error":{"code":"2100","description":"Invalid json request"}}"#),
            "Tap answered 400: Invalid json request"
        );
        assert_eq!(
            api_error(400, r#"{"errors":[{"code":"3100","description":"Invoice not found"}],"http_code":"400"}"#),
            "Tap answered 400: Invoice not found"
        );
        assert_eq!(api_error(502, "<html>oops</html>"), "Tap answered 502");
    }
}
