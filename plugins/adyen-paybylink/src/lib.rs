//! Adyen Pay by Link payments and refunds for invoices (docs/plugins/adyen-paybylink.md).
//!
//! `payment_create` creates a single-use payment link (Checkout API `POST /paymentLinks`) for the amount
//! due; `payment_status` reads it back (`GET /paymentLinks/{linkId}`): `completed` is paid. Polling is
//! the source of truth for payments.
//!
//! A refund (`POST /payments/{paymentPspReference}/refunds`) needs the PSP reference of the payment, which
//! the payment link does not give. The optional webhook stores it from Adyen's HMAC-signed AUTHORISATION
//! notification (`additionalData.paymentLinkId`), after checking the link's amount; the REFUND
//! notification tells how a refund ended (Adyen has no API to read a refund).
//!
//! The pure functions (request building, response parsing, status mapping, the signature check) are
//! split from the host calls so `cargo test` checks them without the host.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// Checkout API version (the latest documented).
const VERSION: &str = "v72";
/// Two-decimal currencies only: amounts go out in minor units (× 100).
const CURRENCIES: [&str; 5] = ["AED", "USD", "EUR", "GBP", "SAR"];

/// The Checkout API base of the `environment` setting. Live is the merchant's own host
/// `<prefix>-checkout-live.adyenpayments.com`, granted at install through `net:*.adyenpayments.com`.
fn api_base(environment: Option<&str>, prefix: Option<&str>) -> Result<String, String> {
    match environment {
        Some("test") => Ok(format!("https://checkout-test.adyen.com/{VERSION}")),
        Some("live") => {
            let host = prefix.and_then(live_host).ok_or(
                "Set the live URL prefix from Adyen's live Customer Area (Developers → API URLs) on the plugin page",
            )?;
            Ok(format!("https://{host}/checkout/{VERSION}"))
        }
        _ => Err("Choose the Adyen environment (test or live) on the plugin page".into()),
    }
}

/// `1797a841fbb37ca7-AdyenDemo` → `1797a841fbb37ca7-adyendemo-checkout-live.adyenpayments.com`: one DNS
/// label, in lowercase as the host grants it.
fn live_host(prefix: &str) -> Option<String> {
    let p = prefix.trim().to_ascii_lowercase();
    let label = format!("{p}-checkout-live");
    let ok = !p.is_empty()
        && label.len() <= 63
        && !p.starts_with('-')
        && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then(|| format!("{label}.adyenpayments.com"))
}

/// A link id, PSP reference or refund id that is safe in a URL path and a storage key.
fn is_id(s: &str) -> bool {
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

fn currency(c: Option<&str>) -> Result<&str, String> {
    c.filter(|c| CURRENCIES.contains(c)).ok_or_else(|| "This plugin takes AED, USD, EUR, GBP and SAR only".into())
}

fn days_in(y: i64, m: i64) -> i64 {
    match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a `YYYY-MM-DD` date (Hinnant's days_from_civil).
fn day_number(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r).filter(|x| x.bytes().all(|c| c.is_ascii_digit()))?.parse().ok();
    let (y, m, d): (i64, i64, i64) = (n(0..4)?, n(5..7)?, n(8..10)?);
    if !(1..=12).contains(&m) || d < 1 || d > days_in(y, m) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

/// The `YYYY-MM-DD` date of a day number (Hinnant's civil_from_days).
fn civil(z: i64) -> String {
    let z = z + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

/// The link's expiry: the end of the invoice's due date in UAE time, but at least 30 days and at most
/// 68 days from today. Adyen allows 70 days from creation; the spare day absorbs clock differences.
fn expires_at(today: &str, due: Option<&str>) -> Option<String> {
    let t = day_number(today)?;
    let day = due.and_then(day_number).unwrap_or(t).clamp(t + 30, t + 68);
    Some(format!("{}T23:59:59+04:00", civil(day)))
}

/// The date in the UAE (UTC+4) of an ISO 8601 time with a zone ("2020-12-18T10:15:30+01:00",
/// "2025-04-15T21:25:10.75Z").
fn uae_date(ts: &str) -> Option<String> {
    let (date, time) = ts.split_once('T')?;
    let day = day_number(date)?;
    let two =
        |s: Option<&str>| s.filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))?.parse::<i64>().ok();
    let (h, mi) = (two(time.get(0..2))?, two(time.get(3..5))?);
    if time.as_bytes().get(2) != Some(&b':') || h > 23 || mi > 59 {
        return None;
    }
    let offset = if time.ends_with('Z') {
        0
    } else {
        let i = time.rfind(['+', '-'])?;
        let (oh, om) = time[i + 1..].split_once(':')?;
        let minutes = two(Some(oh))? * 60 + two(Some(om))?;
        if time[i..].starts_with('-') { -minutes } else { minutes }
    };
    Some(civil(day + (h * 60 + mi - offset + 240).div_euclid(1440)))
}

/// The payment link for `payment_create`'s input: the amount due, single use, until `expires_at`.
fn link_body(input: &Value, merchant: &str) -> Result<Value, String> {
    let value = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = currency(input["currency"].as_str())?;
    let expires = input["today"].as_str().and_then(|t| expires_at(t, input["due_date"].as_str()));
    let expires = expires.ok_or("Fiscenvo gave no valid date for the link's expiry")?;
    let number = input["number"].as_str().filter(|n| !n.trim().is_empty());
    let reference = number.or(input["invoice_id"].as_str()).ok_or("The invoice has no number")?;
    let mut body = json!({
        "merchantAccount": merchant,
        "reference": reference.chars().take(80).collect::<String>(),
        "amount": { "currency": currency, "value": value },
        "expiresAt": expires,
        "reusable": false,
        "applicationInfo": { "externalPlatform": { "name": "Fiscenvo" },
                             "merchantApplication": { "name": "Fiscenvo Adyen Pay by Link",
                                                      "version": env!("CARGO_PKG_VERSION") } },
    });
    if let Some(d) = input["description"].as_str().filter(|d| !d.is_empty()) {
        body["description"] = json!(d.chars().take(280).collect::<String>());
    }
    if let Some(email) = input["buyer"]["email"].as_str().filter(|e| !e.is_empty()) {
        body["shopperEmail"] = json!(email);
    }
    Ok(body)
}

/// The `Idempotency-Key` of a link: the same invoice, amount and day gets the same link back, so a retry
/// after a lost answer never makes two (the body is the same within a day). Adyen allows 64 characters.
fn link_key(input: &Value) -> Option<String> {
    let id = input["invoice_id"].as_str().filter(|i| is_id(i))?;
    let value = input["amount"].as_str().and_then(minor_units)?;
    let key = format!("{id}-{value}-{}", input["today"].as_str()?);
    (key.len() <= 64).then_some(key)
}

/// The link id and its page of a created link.
fn created(link: &Value) -> Option<(String, String)> {
    let id = link["id"].as_str().filter(|i| is_id(i))?;
    let url = link["url"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id.to_string(), url.to_string()))
}

/// The `payment_status` answer for a link: `completed` is paid, at the link's amount (single use), dated
/// by when its status last changed; without that date Fiscenvo dates it with the day of the check.
fn link_status(id: &str, link: &Value) -> Value {
    match link["status"].as_str() {
        Some("completed") => json!({
            "status": "paid",
            "amount": link["amount"]["value"].as_u64().filter(|v| *v > 0).map(decimal),
            "currency": link["amount"]["currency"],
            "date": link["updatedAt"].as_str().and_then(uae_date),
            "reference": id,
        }),
        Some("active" | "paymentPending") | None => json!({ "status": "pending", "reference": id }),
        Some(other) => json!({ "status": other.to_ascii_lowercase(), "reference": id }),
    }
}

/// The refund request: `reference` is Fiscenvo's refund id (also the `Idempotency-Key`).
fn refund_body(input: &PaymentRefund, merchant: &str) -> Result<Value, String> {
    let value = minor_units(&input.amount).ok_or("The refund amount is not a valid amount")?;
    let currency = currency(Some(&input.currency))?;
    Ok(json!({ "merchantAccount": merchant, "amount": { "currency": currency, "value": value },
               "reference": input.refund_id }))
}

fn pending(reference: &str) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Pending, refund_reference: Some(reference.into()), message: None }
}

fn failed(message: String) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message) }
}

/// Adyen's answer to a refund request. `Ok` is certain (`received` → pending until the REFUND notification;
/// a refusal → failed: nothing was made); `Err` leaves it unknown, so Fiscenvo keeps it pending and asks
/// again with the same idempotency key: a duplicate in progress (error 704), a transient error, 5xx.
fn refund_sent(status: u16, transient: bool, body: &str) -> Result<RefundAnswer, String> {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    if (200..300).contains(&status) {
        let psp = v["pspReference"].as_str().filter(|p| is_id(p) && v["status"] == "received");
        return psp.map(pending).ok_or_else(|| "Adyen's answer named no refund".into());
    }
    let unknown = transient || v["errorCode"] == "704" || matches!(status, 408 | 409 | 429) || status >= 500;
    if unknown { Err(api_error(status, body)) } else { Ok(failed(api_error(status, body))) }
}

/// The answer for a refund whose REFUND (or REFUND_FAILED) notification was stored, if any.
fn refund_outcome(psp: &str, stored: &Value) -> RefundAnswer {
    match stored["success"].as_bool() {
        Some(true) => {
            RefundAnswer { status: RefundStatus::Refunded, refund_reference: Some(psp.into()), message: None }
        }
        Some(false) => {
            let why = stored["reason"].as_str().filter(|r| !r.is_empty()).unwrap_or("no reason given");
            RefundAnswer {
                status: RefundStatus::Failed,
                refund_reference: Some(psp.into()),
                message: Some(format!("Adyen refused the refund: {why}")),
            }
        }
        None => pending(psp),
    }
}

/// What a verified notification tells the plugin.
#[derive(Debug, PartialEq)]
enum Notice {
    /// A link was paid by the payment `psp` (amount in minor units, currency and merchant reference, as signed).
    Paid { link: String, psp: String, value: u64, currency: String, reference: String },
    /// The refund `psp` of the payment `original` ended: `success`, and Adyen's reason when it did not.
    Refund { psp: String, original: String, success: bool, reason: String },
}

/// Hex HMAC key from the Customer Area → bytes.
fn hex(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Whether a NotificationRequestItem carries Adyen's HMAC signature (`additionalData.hmacSignature`):
/// HMAC-SHA256 over pspReference:originalReference:merchantAccountCode:merchantReference:value:currency:
/// eventCode:success, base64, compared in constant time.
fn signed(item: &Value, key: &[u8]) -> bool {
    let s = |k: &str| item[k].as_str().unwrap_or_default().to_string();
    // Joined raw: Adyen escapes `\` and `:` only in the key-value (HPP) signature, not in notifications.
    let value = item["amount"]["value"].as_u64().map(|v| v.to_string()).unwrap_or_default();
    let data = [
        s("pspReference"),
        s("originalReference"),
        s("merchantAccountCode"),
        s("merchantReference"),
        value,
        item["amount"]["currency"].as_str().unwrap_or_default().to_string(),
        s("eventCode"),
        s("success"),
    ]
    .join(":");
    let Some(sig) = item["additionalData"]["hmacSignature"].as_str().and_then(|s| B64.decode(s).ok()) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(key) else { return false };
    mac.update(data.as_bytes());
    mac.verify_slice(&sig).is_ok()
}

/// The notices of a webhook body for `merchant`. Any item without a valid signature refuses the whole
/// body; other merchant accounts and other events are skipped.
fn notices(body: &str, key: &[u8], merchant: &str) -> Result<Vec<Notice>, String> {
    let v: Value = serde_json::from_str(body).map_err(|_| "Not an Adyen notification")?;
    let items = v["notificationItems"].as_array().ok_or("Not an Adyen notification")?;
    let mut out = Vec::new();
    for item in items.iter().map(|i| &i["NotificationRequestItem"]) {
        if !signed(item, key) {
            return Err("A notification without a valid Adyen HMAC signature was ignored".into());
        }
        let psp = item["pspReference"].as_str().filter(|p| is_id(p));
        let (Some(psp), true) = (psp, item["merchantAccountCode"] == merchant) else { continue };
        let success = item["success"] == "true";
        match item["eventCode"].as_str() {
            Some("AUTHORISATION") if success => {
                let link = item["additionalData"]["paymentLinkId"].as_str().filter(|l| is_id(l));
                let value = item["amount"]["value"].as_u64();
                let currency = item["amount"]["currency"].as_str();
                let reference = item["merchantReference"].as_str().unwrap_or_default().into();
                if let (Some(link), Some(value), Some(currency)) = (link, value, currency) {
                    let (link, psp, currency) = (link.into(), psp.into(), currency.into());
                    out.push(Notice::Paid { link, psp, value, currency, reference });
                }
            }
            // `pspReference` is the refund's, `originalReference` the payment's. REFUND_FAILED: a refund
            // the card scheme rejected later (rare).
            Some(event @ ("REFUND" | "REFUND_FAILED")) => {
                let Some(original) = item["originalReference"].as_str().filter(|o| is_id(o)) else { continue };
                let success = success && event == "REFUND";
                let fallback = if success { "" } else { "refund failed" };
                let reason = item["reason"].as_str().filter(|r| !r.is_empty()).unwrap_or(fallback);
                out.push(Notice::Refund {
                    psp: psp.into(),
                    original: original.into(),
                    success,
                    reason: reason.chars().take(200).collect(),
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Whether a paid notice is about this link: its amount, currency and merchant reference (signed) are the
/// link's own (a link's payment carries the link's `reference`). The link id itself is not signed by Adyen.
fn same_link(value: u64, currency: &str, reference: &str, link: &Value) -> bool {
    link["amount"]["value"].as_u64() == Some(value)
        && link["amount"]["currency"] == currency
        && link["reference"] == reference
}

/// A refusal from Adyen for people: its status, message and error code, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
    match (why.is_empty(), v["errorCode"].as_str()) {
        (true, _) => format!("Adyen answered {status}"),
        (false, Some(code)) => format!("Adyen answered {status}: {why} ({code})"),
        (false, None) => format!("Adyen answered {status}: {why}"),
    }
}

struct Api {
    base: String,
    key: String,
    merchant: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let prefix = fiscenvo::setting("live_prefix")?;
        let base = api_base(fiscenvo::setting("environment")?.as_str(), prefix.as_str()).map_err(Error::msg)?;
        let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let key = key.ok_or_else(|| Error::msg("Set the Adyen API key on the plugin page"))?;
        let merchant = fiscenvo::setting("merchant_account")?.as_str().map(str::trim).unwrap_or_default().to_string();
        if merchant.is_empty() {
            return Err(Error::msg("Set the Adyen merchant account on the plugin page"));
        }
        Ok(Api { base, key, merchant })
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        key: Option<&str>,
    ) -> Result<fiscenvo::Response, Error> {
        let mut headers = vec![("x-api-key", self.key.as_str()), ("content-type", "application/json")];
        headers.extend(key.map(|k| ("idempotency-key", k)));
        let body = body.map(Value::to_string);
        Ok(fiscenvo::http(method, &format!("{}{path}", self.base), &headers, body.as_deref())?)
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>, key: Option<&str>) -> Result<Value, Error> {
        let r = self.send(method, path, body, key)?;
        if !(200..300).contains(&r.status) {
            return Err(Error::msg(api_error(r.status, &r.body)));
        }
        Ok(r.json()?)
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let api = Api::load()?;
    let body = link_body(&input, &api.merchant).map_err(Error::msg)?;
    let link = api.call("POST", "/paymentLinks", Some(&body), link_key(&input).as_deref())?;
    let (reference, url) = created(&link).ok_or_else(|| Error::msg("Adyen returned no payment link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let id = input["reference"].as_str().filter(|r| is_id(r));
    let id = id.ok_or_else(|| Error::msg("Not an Adyen payment link id"))?;
    let link = Api::load()?.call("GET", &format!("/paymentLinks/{id}"), None, None)?;
    Ok(Json(link_status(id, &link)))
}

/// Refunds the payment a link took. Asked again with the same `refund_id` until it is refunded or failed:
/// once Adyen named the refund (`refund_reference`) nothing is sent again; before that, a retry carries
/// the same `Idempotency-Key`, so Adyen answers the first request again instead of refunding twice.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    if !is_id(&input.refund_id) || !is_id(&input.reference) {
        return Err(Error::msg("Not an Adyen payment link or refund id").into());
    }
    if let Some(psp) = input.refund_reference.as_deref().filter(|p| is_id(p)) {
        return Ok(Json(refund_outcome(psp, &fiscenvo::storage_get(&format!("r:{psp}"))?)));
    }
    let Some(payment) = fiscenvo::storage_get(&format!("p:{}", input.reference))?.as_str().map(str::to_string) else {
        return Ok(Json(failed(
            "Adyen has not told the plugin which payment this link took (set up the webhook on the plugin page); \
             refund it in Adyen's Customer Area and record the refund"
                .into(),
        )));
    };
    let api = Api::load()?;
    let body = refund_body(&input, &api.merchant).map_err(Error::msg)?;
    // shortcut: Adyen keeps idempotency keys 7 to 14 days; a refund whose answer was lost and that nobody
    // reopens for that long could be sent twice. Upgrade if Adyen documents a way to read a refund.
    let r = api.send("POST", &format!("/payments/{payment}/refunds"), Some(&body), Some(&input.refund_id))?;
    let transient = r.headers.get("transient-error").is_some_and(|t| t == "true");
    let answer = refund_sent(r.status, transient, &r.body).map_err(Error::msg)?;
    // The REFUND notification may have come before this answer (a retry).
    Ok(Json(match answer.refund_reference.as_deref() {
        Some(psp) if answer.status == RefundStatus::Pending => {
            refund_outcome(psp, &fiscenvo::storage_get(&format!("r:{psp}"))?)
        }
        _ => answer,
    }))
}

/// Adyen's standard webhook: notes which payment paid a link (for refunds) and how refunds ended.
/// Nothing is recorded in the books from here.
#[plugin_fn]
pub fn on_webhook(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let key = fiscenvo::secret("hmac_key")?.and_then(|k| hex(k.trim()));
    let key = key.ok_or_else(|| Error::msg("Set the webhook HMAC key (hex) on the plugin page"))?;
    let merchant = fiscenvo::setting("merchant_account")?.as_str().map(str::trim).unwrap_or_default().to_string();
    let notices = notices(input["body"].as_str().unwrap_or_default(), &key, &merchant).map_err(Error::msg)?;
    let api = Api::load()?;
    for notice in notices {
        match notice {
            Notice::Paid { link, psp, value, currency, reference } => {
                let kept = fiscenvo::storage_get(&format!("p:{link}"))?;
                // A link pays once: a replayed notice of another payment never redirects its refunds.
                if !kept.is_null() && kept != psp.as_str() {
                    fiscenvo::log("warn", &format!("link {link} already paid by {kept}: payment {psp} not kept"));
                    continue;
                }
                let found = api.call("GET", &format!("/paymentLinks/{link}"), None, None)?;
                if same_link(value, &currency, &reference, &found) {
                    // shortcut: two small entries per paid link, so the 256 KiB storage holds about 4,000;
                    // past that new payments cannot be refunded here. Upgrade with a pruning rule if needed.
                    fiscenvo::storage_set(&format!("p:{link}"), json!(psp))?;
                    fiscenvo::storage_set(&format!("o:{psp}"), json!(true))?;
                } else {
                    fiscenvo::log("warn", &format!("payment {psp} does not match link {link}: not kept for refunds"));
                }
            }
            // Only refunds of payments taken through this plugin's links: other channels of the same
            // merchant account would fill the storage.
            Notice::Refund { psp, original, success, reason } => {
                if fiscenvo::storage_get(&format!("o:{original}"))?.is_null() {
                    continue;
                }
                fiscenvo::storage_set(&format!("r:{psp}"), json!({ "success": success, "reason": reason }))?;
            }
        }
    }
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create a payment link" 201 response from Adyen's API Explorer (Checkout v72, trimmed).
    const CREATED: &str = r#"{
        "amount": { "currency": "BRL", "value": 1250 },
        "countryCode": "BR",
        "expiresAt": "2022-10-28T09:16:22Z",
        "merchantAccount": "YOUR_MERCHANT_ACCOUNT",
        "reference": "YOUR_ORDER_NUMBER",
        "reusable": false,
        "shopperLocale": "pt-BR",
        "id": "PLE83C39B0A0DE0C1E",
        "status": "active",
        "url": "https://test.adyen.link/PLE83C39B0A0DE0C1E"
    }"#;

    /// "Get a payment link" 200 response from Adyen's API Explorer (trimmed).
    const LINK: &str = r#"{
        "amount": { "currency": "EUR", "value": 8700 },
        "countryCode": "NL",
        "expiresAt": "2021-04-08T14:06:39Z",
        "merchantAccount": "YOUR_MERCHANT_ACCOUNT",
        "reference": "shopper-reference-ekvL83",
        "shopperLocale": "hu-HU",
        "shopperReference": "shopper-reference-LZfdWZ",
        "status": "active",
        "url": "https://test.adyen.link/PL61C53A8B97E6915A",
        "id": "PL61C53A8B97E6915A"
    }"#;

    /// The HMAC example of Adyen's "Verify HMAC signatures" page.
    const HMAC_KEY: &str = "44782DEF547AAA06C910C43932B1EB0C71FC68D9D0C057550C48EC2ACF6BA056";
    const NOTIFICATION: &str = r#"{
        "live": "false",
        "notificationItems": [{ "NotificationRequestItem": {
            "additionalData": { "hmacSignature": "coqCmt/IZ4E3CzPvMY8zTjQVL5hYJUiBRg8UU+iCWo0=" },
            "amount": { "currency": "EUR", "value": 1130 },
            "pspReference": "7914073381342284",
            "eventCode": "AUTHORISATION",
            "eventDate": "2019-05-06T17:15:34.121+02:00",
            "merchantAccountCode": "TestMerchant",
            "operations": ["CANCEL", "CAPTURE", "REFUND"],
            "merchantReference": "TestPayment-1407325143704",
            "paymentMethod": "visa",
            "success": "true"
        } }]
    }"#;

    fn key() -> Vec<u8> {
        hex(HMAC_KEY).unwrap()
    }

    /// A notification item signed with the docs' key, as Adyen would send it.
    fn signed_item(mut item: Value) -> Value {
        item["additionalData"]["hmacSignature"] = json!("");
        let data = [
            item["pspReference"].as_str().unwrap_or_default().to_string(),
            item["originalReference"].as_str().unwrap_or_default().to_string(),
            item["merchantAccountCode"].as_str().unwrap_or_default().to_string(),
            item["merchantReference"].as_str().unwrap_or_default().to_string(),
            item["amount"]["value"].to_string(),
            item["amount"]["currency"].as_str().unwrap_or_default().to_string(),
            item["eventCode"].as_str().unwrap_or_default().to_string(),
            item["success"].as_str().unwrap_or_default().to_string(),
        ]
        .join(":");
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key()).unwrap();
        mac.update(data.as_bytes());
        item["additionalData"]["hmacSignature"] = json!(B64.encode(mac.finalize().into_bytes()));
        item
    }

    fn body_of(items: &[Value]) -> String {
        let items: Vec<Value> = items.iter().map(|i| json!({ "NotificationRequestItem": i })).collect();
        json!({ "live": "false", "notificationItems": items }).to_string()
    }

    fn input() -> Value {
        json!({ "invoice_id": "0190a3c4-5b6d-7e8f-9a0b-1c2d3e4f5a6b", "number": "INV/2026/0007", "amount": "1050.5",
                "currency": "AED", "description": "Invoice INV/2026/0007",
                "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" },
                "due_date": "2026-12-31", "today": "2026-12-11", "now": "2026-12-11T08:00:00Z" })
    }

    fn refund(amount: &str, currency: &str) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": "PL61C53A8B97E6915A", "amount": amount, "currency": currency,
                                       "reason": null, "refund_id": "6f1c2a9e-0b7d-4c1e-9a55-2f3b4c5d6e7f",
                                       "refund_reference": null }))
        .unwrap()
    }

    #[test]
    fn environments_and_the_live_prefix() {
        assert_eq!(api_base(Some("test"), None).unwrap(), "https://checkout-test.adyen.com/v72");
        assert_eq!(
            api_base(Some("live"), Some(" 1797a841fbb37ca7-AdyenDemo ")).unwrap(),
            "https://1797a841fbb37ca7-adyendemo-checkout-live.adyenpayments.com/checkout/v72"
        );
        assert!(api_base(Some("live"), None).is_err(), "live needs the prefix");
        assert!(api_base(None, Some("abc")).is_err(), "never live by accident");
        for bad in ["", "a.b", "evil.com/x", "-abc", "a b", "x_y", &"a".repeat(50)] {
            assert_eq!(live_host(bad), None, "{bad}");
        }
    }

    #[test]
    fn amounts_go_out_in_minor_units() {
        assert_eq!(minor_units("950.00"), Some(95000));
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("7"), Some(700));
        for bad in ["1.005", "0", "0.00", "-1", "1,000.00", "", ".5", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!((decimal(8700), decimal(5)), ("87.00".into(), "0.05".into()));
    }

    #[test]
    fn dates() {
        assert_eq!(day_number("1970-01-01"), Some(0));
        assert_eq!(day_number("2000-03-01"), Some(11_017));
        for n in [-1, 0, 59, 11_016, 11_017, 20_433, 20_798] {
            assert_eq!(day_number(&civil(n)), Some(n), "{n}");
        }
        for bad in ["2026-02-29", "2026-13-01", "2026-1-01", "x", "2026-12-1a"] {
            assert_eq!(day_number(bad), None, "{bad}");
        }
        assert_eq!(uae_date("2025-04-15T19:59:59Z").as_deref(), Some("2025-04-15"));
        assert_eq!(uae_date("2025-04-15T20:00:00.5Z").as_deref(), Some("2025-04-16"));
        assert_eq!(uae_date("2020-12-18T10:15:30+01:00").as_deref(), Some("2020-12-18"));
        assert_eq!(uae_date("2020-12-31T22:30:00+01:00").as_deref(), Some("2021-01-01"));
        assert_eq!(uae_date("2024-02-28T17:00:00-05:00").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2026-03-01T02:00:00+04:00").as_deref(), Some("2026-03-01"));
        for bad in ["2025-04-15", "2025-04-15T08:25:10", "2025-04-15T25:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_link_lives_until_the_due_date_within_adyens_limits() {
        assert_eq!(expires_at("2026-12-11", Some("2027-01-31")).unwrap(), "2027-01-31T23:59:59+04:00");
        // At least 30 days: an overdue or soon-due invoice still gets a usable link.
        assert_eq!(expires_at("2026-12-11", Some("2026-12-15")).unwrap(), "2027-01-10T23:59:59+04:00");
        assert_eq!(expires_at("2026-12-11", Some("2026-01-01")).unwrap(), "2027-01-10T23:59:59+04:00");
        assert_eq!(expires_at("2026-12-11", None).unwrap(), "2027-01-10T23:59:59+04:00");
        assert_eq!(expires_at("2026-12-11", Some("garbage")).unwrap(), "2027-01-10T23:59:59+04:00");
        // At most 68 days (Adyen: 70 from creation).
        assert_eq!(expires_at("2026-12-11", Some("2027-06-30")).unwrap(), "2027-02-17T23:59:59+04:00");
        assert_eq!(expires_at("2028-01-01", Some("2028-02-29")).unwrap(), "2028-02-29T23:59:59+04:00");
        assert_eq!(expires_at("not a date", None), None);
    }

    #[test]
    fn the_link_carries_the_invoice() {
        assert_eq!(
            link_body(&input(), "FiscenvoAE").unwrap(),
            json!({ "merchantAccount": "FiscenvoAE", "reference": "INV/2026/0007",
                    "amount": { "currency": "AED", "value": 105050 }, "expiresAt": "2027-01-10T23:59:59+04:00",
                    "reusable": false, "description": "Invoice INV/2026/0007", "shopperEmail": "accounts@oasis.example",
                    "applicationInfo": { "externalPlatform": { "name": "Fiscenvo" },
                                         "merchantApplication": { "name": "Fiscenvo Adyen Pay by Link", "version": "1.0.1" } } })
        );
        let mut bare = input();
        bare["buyer"] = Value::Null;
        bare["number"] = Value::Null;
        let body = link_body(&bare, "M").unwrap();
        assert_eq!(
            (body["reference"].as_str(), body.get("shopperEmail")),
            (Some("0190a3c4-5b6d-7e8f-9a0b-1c2d3e4f5a6b"), None)
        );
        for (k, v) in [("amount", "1.005"), ("currency", "KWD"), ("currency", "aed"), ("today", "")] {
            let mut bad = input();
            bad[k] = json!(v);
            assert!(link_body(&bad, "M").is_err(), "{k}={v}");
        }
    }

    #[test]
    fn a_retry_on_the_same_day_gets_the_same_link() {
        assert_eq!(link_key(&input()).as_deref(), Some("0190a3c4-5b6d-7e8f-9a0b-1c2d3e4f5a6b-105050-2026-12-11"));
        let mut later = input();
        later["today"] = json!("2026-12-12");
        assert_ne!(link_key(&later), link_key(&input()), "a new day makes a new link");
        let mut odd = input();
        odd["invoice_id"] = json!("../x");
        assert_eq!(link_key(&odd), None);
    }

    #[test]
    fn a_created_link_gives_its_id_and_page() {
        let link: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(&link),
            Some(("PLE83C39B0A0DE0C1E".into(), "https://test.adyen.link/PLE83C39B0A0DE0C1E".into()))
        );
        let mut plain = link.clone();
        plain["url"] = json!("http://test.adyen.link/PLE83C39B0A0DE0C1E");
        assert_eq!(created(&plain), None);
        let mut odd = link;
        odd["id"] = json!("../x");
        assert_eq!(created(&odd), None);
    }

    #[test]
    fn only_a_completed_link_is_paid() {
        let id = "PL61C53A8B97E6915A";
        let link: Value = serde_json::from_str(LINK).unwrap();
        assert_eq!(link_status(id, &link), json!({ "status": "pending", "reference": id }));
        let with = |status: &str| {
            let mut l = link.clone();
            l["status"] = json!(status);
            l
        };
        assert_eq!(link_status(id, &with("paymentPending")), json!({ "status": "pending", "reference": id }));
        assert_eq!(link_status(id, &with("expired")), json!({ "status": "expired", "reference": id }));
        // Paid: Adyen's amount and currency (Fiscenvo refuses one that is not the invoice's), no date → null.
        assert_eq!(
            link_status(id, &with("completed")),
            json!({ "status": "paid", "amount": "87.00", "currency": "EUR", "date": null, "reference": id })
        );
        let mut dated = with("completed");
        dated["updatedAt"] = json!("2021-03-10T21:30:00+01:00");
        assert_eq!(link_status(id, &dated)["date"], "2021-03-11", "paid after midnight in Dubai");
        dated["amount"]["value"] = json!(0);
        assert_eq!(link_status(id, &dated)["amount"], Value::Null, "no valid amount: not recorded");
    }

    #[test]
    fn the_docs_signature_checks_out() {
        let v: Value = serde_json::from_str(NOTIFICATION).unwrap();
        let item = &v["notificationItems"][0]["NotificationRequestItem"];
        assert!(signed(item, &key()));
        let mut forged = item.clone();
        forged["amount"]["value"] = json!(113000);
        assert!(!signed(&forged, &key()));
        let mut unsigned = item.clone();
        unsigned["additionalData"] = json!({});
        assert!(!signed(&unsigned, &key()));
        assert!(!signed(item, &hex("00").unwrap()), "another key");
        // Notifications sign the raw values (Adyen's libraries escape only the key-value HPP signature).
        let raw = signed_item(json!({ "merchantReference": r"INV:2026\7", "pspReference": "7914073381342284",
                                      "amount": { "currency": "AED", "value": 100 }, "success": "true" }));
        assert!(signed(&raw, &key()));
        assert_eq!(hex("0aFf"), Some(vec![10, 255]));
        for bad in ["", "abc", "zz", "+1"] {
            assert_eq!(hex(bad), None, "{bad}");
        }
        // The docs' item is an AUTHORISATION without a payment link: nothing to keep.
        assert_eq!(notices(NOTIFICATION, &key(), "TestMerchant"), Ok(vec![]));
    }

    #[test]
    fn notifications_note_link_payments_and_refund_outcomes() {
        let paid = signed_item(json!({
            "additionalData": { "paymentLinkId": "PL61C53A8B97E6915A" },
            "amount": { "currency": "EUR", "value": 8700 }, "eventCode": "AUTHORISATION",
            "merchantAccountCode": "TestMerchant", "merchantReference": "INV-7", "pspReference": "7914073381342284",
            "success": "true" }));
        let refunded = signed_item(json!({
            "amount": { "currency": "EUR", "value": 500 }, "eventCode": "REFUND", "merchantAccountCode": "TestMerchant",
            "merchantReference": "6f1c2a9e", "originalReference": "7914073381342284", "pspReference": "991637486049186K",
            "reason": "", "success": "true" }));
        let refused = signed_item(json!({
            "amount": { "currency": "EUR", "value": 500 }, "eventCode": "REFUND", "merchantAccountCode": "TestMerchant",
            "originalReference": "7914073381342284", "pspReference": "991637486049186L",
            "reason": "Insufficient balance on payment", "success": "false" }));
        let declined = signed_item(json!({
            "additionalData": { "paymentLinkId": "PL61C53A8B97E6915A" },
            "amount": { "currency": "EUR", "value": 8700 }, "eventCode": "AUTHORISATION",
            "merchantAccountCode": "TestMerchant", "pspReference": "7914073381342285", "success": "false" }));
        let other_account = signed_item(json!({
            "amount": { "currency": "EUR", "value": 500 }, "eventCode": "REFUND", "merchantAccountCode": "Other",
            "pspReference": "991637486049186M", "success": "true" }));
        let rejected_later = signed_item(json!({
            "amount": { "currency": "EUR", "value": 500 }, "eventCode": "REFUND_FAILED",
            "merchantAccountCode": "TestMerchant", "originalReference": "7914073381342284",
            "pspReference": "991637486049186K", "success": "true" }));
        let no_payment = signed_item(json!({
            "amount": { "currency": "EUR", "value": 500 }, "eventCode": "REFUND", "merchantAccountCode": "TestMerchant",
            "pspReference": "991637486049186N", "success": "true" }));
        let body = body_of(&[paid, refunded, refused, declined, other_account, rejected_later, no_payment]);
        assert_eq!(
            notices(&body, &key(), "TestMerchant").unwrap(),
            vec![
                Notice::Paid {
                    link: "PL61C53A8B97E6915A".into(),
                    psp: "7914073381342284".into(),
                    value: 8700,
                    currency: "EUR".into(),
                    reference: "INV-7".into()
                },
                Notice::Refund {
                    psp: "991637486049186K".into(),
                    original: "7914073381342284".into(),
                    success: true,
                    reason: String::new()
                },
                Notice::Refund {
                    psp: "991637486049186L".into(),
                    original: "7914073381342284".into(),
                    success: false,
                    reason: "Insufficient balance on payment".into()
                },
                Notice::Refund {
                    psp: "991637486049186K".into(),
                    original: "7914073381342284".into(),
                    success: false,
                    reason: "refund failed".into()
                },
            ]
        );
        // One forged item refuses the whole body.
        let mut forged = signed_item(json!({ "eventCode": "REFUND", "merchantAccountCode": "TestMerchant",
                                             "pspReference": "991637486049186K", "success": "false" }));
        forged["success"] = json!("true");
        assert!(notices(&body_of(&[forged]), &key(), "TestMerchant").is_err());
        assert!(notices("not json", &key(), "TestMerchant").is_err());
        // The unsigned link id is kept only when the link's own amount, currency and reference match the
        // signed ones: a signed notice of another invoice's payment with the same amount is not this link's.
        let link: Value = serde_json::from_str(LINK).unwrap();
        let reference = "shopper-reference-ekvL83";
        assert!(same_link(8700, "EUR", reference, &link));
        assert!(!same_link(8700, "AED", reference, &link), "another currency");
        assert!(!same_link(870, "EUR", reference, &link));
        assert!(!same_link(8700, "EUR", "INV-7", &link), "another invoice's payment, same amount");
    }

    #[test]
    fn refunds_are_minor_units_in_a_supported_currency() {
        assert_eq!(
            refund_body(&refund("50.25", "AED"), "FiscenvoAE").unwrap(),
            json!({ "merchantAccount": "FiscenvoAE", "amount": { "currency": "AED", "value": 5025 },
                    "reference": "6f1c2a9e-0b7d-4c1e-9a55-2f3b4c5d6e7f" })
        );
        assert!(refund_body(&refund("0", "AED"), "M").is_err());
        assert!(refund_body(&refund("1.001", "AED"), "M").is_err());
        assert!(refund_body(&refund("10", "KWD"), "M").is_err());
    }

    #[test]
    fn refund_answers() {
        // Response of the refunds endpoint (Adyen's "Refund a payment" fields).
        let received = r#"{ "merchantAccount": "FiscenvoAE", "paymentPspReference": "7914073381342284",
                            "pspReference": "991637486049186K", "reference": "6f1c2a9e-0b7d-4c1e-9a55-2f3b4c5d6e7f",
                            "status": "received", "amount": { "currency": "AED", "value": 5025 } }"#;
        let a = refund_sent(201, false, received).unwrap();
        assert_eq!((a.status, a.refund_reference.as_deref()), (RefundStatus::Pending, Some("991637486049186K")));
        assert!(refund_sent(201, false, "{}").is_err(), "no refund named: unknown, asked again");
        // A refusal made nothing: failed, with Adyen's reason only.
        let refused = r#"{ "status": 422, "errorCode": "167", "message": "Original pspReference required for this operation",
                           "errorType": "validation" }"#;
        let a = refund_sent(422, false, refused).unwrap();
        assert_eq!(a.status, RefundStatus::Failed);
        assert_eq!(
            a.message.as_deref(),
            Some("Adyen answered 422: Original pspReference required for this operation (167)")
        );
        // Unknown: the same request is in progress, transient, or Adyen failed.
        let busy = r#"{ "status": 422, "errorCode": "704", "message": "request already processed or in progress" }"#;
        assert!(refund_sent(422, false, busy).is_err());
        assert!(refund_sent(503, false, "").is_err());
        assert!(refund_sent(400, true, "{}").is_err());
        // The REFUND notification decides.
        assert_eq!(refund_outcome("991637486049186K", &Value::Null).status, RefundStatus::Pending);
        let done = refund_outcome("991637486049186K", &json!({ "success": true, "reason": "" }));
        assert_eq!((done.status, done.refund_reference.as_deref()), (RefundStatus::Refunded, Some("991637486049186K")));
        let no = refund_outcome("991637486049186K", &json!({ "success": false, "reason": "Insufficient balance" }));
        assert_eq!(no.status, RefundStatus::Failed);
        assert_eq!(no.message.as_deref(), Some("Adyen refused the refund: Insufficient balance"));
    }

    #[test]
    fn errors_name_the_reason_only() {
        assert_eq!(api_error(401, ""), "Adyen answered 401");
        assert_eq!(api_error(500, "<html>oops</html>"), "Adyen answered 500");
        assert_eq!(api_error(403, r#"{"status":403,"message":"Not allowed"}"#), "Adyen answered 403: Not allowed");
    }
}
