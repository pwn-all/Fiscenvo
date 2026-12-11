//! PayPal invoice payments for invoices (docs/plugins/paypal.md).
//!
//! `payment_create` creates a draft PayPal invoice (Invoicing API v2) for the amount due and sends it
//! as a share link (`send_to_recipient: false`, so PayPal emails nobody): the invoice becomes `UNPAID`
//! and stays payable until it is paid or cancelled, and the answer's `payer-view` link goes on the
//! invoice. `payment_status` reads the invoice back: `PAID` is paid, with its PayPal payments. Polling
//! is the source of truth, so there is no webhook. `payment_refund` refunds the invoice's PayPal payment
//! through the Payments API (`POST /v2/payments/captures/{id}/refund`) with Fiscenvo's refund id as the
//! `PayPal-Request-Id`, so asking again returns that refund instead of making another.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use base64::Engine as _;
use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// Share the invoice as a link only: no email to the payer or to the merchant.
const SEND: &str = r#"{"send_to_recipient":false,"send_to_invoicer":false}"#;

/// API host of the `environment` setting; no default, so a live account is never used by accident.
fn environment(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("api-m.paypal.com"),
        Some("sandbox") => Ok("api-m.sandbox.paypal.com"),
        _ => Err("Choose the PayPal environment (sandbox or live) on the plugin page".into()),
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

/// PayPal's money `value`: a decimal string with two decimals ("1050.50").
fn decimal(minor: u64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// The draft invoice for `payment_create`'s input: one item for the amount due, the invoice number as
/// PayPal's `reference` (PayPal numbers its own invoices, which must be unique, and a new link for the
/// same invoice is a new PayPal invoice).
fn invoice_body(input: &Value) -> Result<Value, String> {
    let value = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let text = |v: &Value, max: usize| {
        v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect::<String>())
    };
    let mut detail = json!({ "currency_code": currency });
    if let Some(number) = text(&input["number"], 120) {
        detail["reference"] = json!(number);
    }
    let name = text(&input["description"], 200).unwrap_or_else(|| "Invoice".into());
    Ok(json!({ "detail": detail, "items": [{ "name": name, "quantity": "1",
               "unit_amount": { "currency_code": currency, "value": decimal(value) } }] }))
}

/// A PayPal invoice id that is safe in a URL path ("INV2-Z56S-5LLA-Q52L-CPZ5").
fn is_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The id of a created draft: `id` of the invoice (with `Prefer: return=representation`), else the last
/// segment of its `href`.
fn created_id(v: &Value) -> Option<String> {
    let id = v["id"].as_str().or_else(|| v["href"].as_str()?.rsplit('/').next())?;
    is_id(id).then(|| id.to_string())
}

/// The payer link of a sent invoice (`rel: payer-view`).
fn payer_link(v: &Value) -> Option<String> {
    let href = v["href"].as_str().filter(|h| h.starts_with("https://") && v["rel"] == "payer-view")?;
    Some(href.to_string())
}

/// The `payment_status` answer for an invoice: `paid` once its status is `PAID`, for the sum of its PayPal
/// payments (not the cash or cheque payments a merchant records at PayPal), dated by the last one.
fn invoice_status(reference: &str, inv: &Value) -> Value {
    let status = inv["status"].as_str().unwrap_or("unknown");
    if status != "PAID" {
        return json!({ "status": status.to_ascii_lowercase(), "reference": reference });
    }
    let currency = inv["detail"]["currency_code"].as_str().unwrap_or_default();
    let txs = inv["payments"]["transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let paid: Vec<&Value> = txs.iter().filter(|t| t["type"] != "EXTERNAL").collect();
    let amount = paid
        .iter()
        .map(|t| {
            (t["amount"]["currency_code"] == currency).then(|| t["amount"]["value"].as_str().and_then(minor_units))?
        })
        .try_fold(0u64, |sum, a| sum.checked_add(a?))
        .filter(|a| *a > 0);
    let date = paid
        .iter()
        .map(|t| t["payment_date_time"].as_str().and_then(uae_date).or_else(|| plain_date(&t["payment_date"])))
        .collect::<Option<Vec<_>>>()
        .and_then(|d| d.into_iter().max());
    json!({ "status": "paid", "amount": amount.map(decimal), "currency": currency, "date": date, "reference": reference })
}

/// A `date_no_time` ("2018-11-22") as PayPal gives it.
fn plain_date(v: &Value) -> Option<String> {
    let d = v.as_str()?;
    let ok = d.len() == 10
        && d.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    ok.then(|| d.to_string())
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

/// A refusal from PayPal for people: its status and first detail (or message), never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let d = &v["details"][0];
    let why =
        d["description"].as_str().or(d["issue"].as_str()).or(v["message"].as_str()).or(v["error_description"].as_str());
    let why: String = why.unwrap_or_default().chars().take(200).collect();
    if why.is_empty() { format!("PayPal answered {status}") } else { format!("PayPal answered {status}: {why}") }
}

/// Fiscenvo's refund id: a UUID (PayPal recommends one as `PayPal-Request-Id`).
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The refund amount of `payment_refund`'s input in minor units, once its ids are safe to use.
fn refund_minor(input: &PaymentRefund) -> Result<u64, String> {
    if !is_id(&input.reference) {
        return Err("Not a PayPal invoice id".into());
    }
    if !is_uuid(&input.refund_id) {
        return Err("Not a refund id".into());
    }
    minor_units(&input.amount).ok_or_else(|| "The refund amount is not a valid amount".into())
}

/// The PayPal payment (capture) of a paid invoice that a refund goes to: its one PayPal payment, in the
/// refund's currency. An invoice paid in several PayPal payments is refunded at PayPal by hand.
fn invoice_capture(inv: &Value, currency: &str) -> Result<String, String> {
    if inv["detail"]["currency_code"] != currency {
        return Err("The PayPal invoice is in another currency".into());
    }
    let txs = inv["payments"]["transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let paypal: Vec<&Value> = txs.iter().filter(|t| t["type"] != "EXTERNAL").collect();
    match paypal.as_slice() {
        [t] => t["payment_id"]
            .as_str()
            .filter(|id| is_id(id))
            .map(str::to_string)
            .ok_or_else(|| "The PayPal invoice names no PayPal payment".into()),
        [] => Err("The PayPal invoice has no PayPal payment to refund".into()),
        _ => Err("The PayPal invoice was paid in several PayPal payments: refund it at PayPal".into()),
    }
}

/// The refund call's body: the amount (a partial refund names it) and our refund id as `custom_id`, so
/// the refund shows in PayPal's reports under Fiscenvo's id.
fn refund_body(minor: u64, currency: &str, refund_id: &str) -> Value {
    json!({ "amount": { "value": decimal(minor), "currency_code": currency }, "custom_id": refund_id })
}

/// The `payment_refund` answer for a PayPal refund: `COMPLETED` is refunded, `FAILED` and `CANCELLED`
/// failed, `PENDING` (an eCheck, say) still pending.
fn refund_answer(v: &Value) -> RefundAnswer {
    let refund_reference = v["id"].as_str().filter(|id| is_id(id)).map(str::to_string);
    let reason = v["status_details"]["reason"].as_str();
    let (status, message) = match v["status"].as_str() {
        Some("COMPLETED") => (RefundStatus::Refunded, None),
        Some(s @ ("FAILED" | "CANCELLED")) => {
            let why = match reason {
                Some(r) => format!("PayPal did not make the refund ({s}, {r})"),
                None => format!("PayPal did not make the refund ({s})"),
            };
            (RefundStatus::Failed, Some(why))
        }
        _ => (RefundStatus::Pending, reason.map(|r| format!("PayPal has not made the refund yet ({r})"))),
    };
    RefundAnswer { status, refund_reference, message }
}

fn failed(message: String) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message) }
}

/// `Authorization: Basic` of a client id and secret, for the token request.
fn basic(id: &str, secret: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{id}:{secret}")))
}

struct Api {
    host: &'static str,
    basic: String,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let host = environment(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let id = fiscenvo::setting("client_id")?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let id = id.ok_or_else(|| Error::msg("Set the PayPal client ID on the plugin page"))?;
        let secret = fiscenvo::secret("client_secret")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let secret = secret.ok_or_else(|| Error::msg("Set the PayPal secret on the plugin page"))?;
        Ok(Api { host, basic: basic(&id, &secret) })
    }

    /// An access token (PayPal's last hours), kept in the plugin's storage until PayPal refuses it. The slot
    /// is per environment and credentials, so replaced credentials never reuse the old token.
    fn token(&self, fresh: bool) -> Result<String, Error> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.host, &self.basic).hash(&mut h);
        let slot = format!("token_{:x}", h.finish());
        if !fresh && let Some(t) = fiscenvo::storage_get(&slot)?.as_str() {
            return Ok(t.to_string());
        }
        let url = format!("https://{}/v1/oauth2/token", self.host);
        let headers = [
            ("authorization", self.basic.as_str()),
            ("content-type", "application/x-www-form-urlencoded"),
            ("accept", "application/json"),
        ];
        let r = fiscenvo::http("POST", &url, &headers, Some("grant_type=client_credentials"))?;
        if r.status != 200 {
            return Err(Error::msg(format!(
                "{} (check the client ID, the secret and the environment)",
                api_error(r.status, &r.body)
            )));
        }
        let token = r.json()?["access_token"].as_str().map(str::to_string);
        let token = token.ok_or_else(|| Error::msg("PayPal returned no access token"))?;
        fiscenvo::storage_set(&slot, json!(token))?;
        Ok(token)
    }

    /// A request to the API, answered whatever its status; a refused (expired) token is replaced once.
    /// `request_id` goes out as the `PayPal-Request-Id`.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<fiscenvo::Response, Error> {
        let url = format!("https://{}{path}", self.host);
        let send = |token: String| {
            let bearer = format!("Bearer {token}");
            let mut headers = vec![
                ("authorization", bearer.as_str()),
                ("content-type", "application/json"),
                ("accept", "application/json"),
                ("prefer", "return=representation"),
            ];
            headers.extend(request_id.map(|id| ("paypal-request-id", id)));
            fiscenvo::http(method, &url, &headers, body)
        };
        let mut r = send(self.token(false)?)?;
        if r.status == 401 {
            r = send(self.token(true)?)?;
        }
        Ok(r)
    }

    /// A call to the API; a refusal is an error.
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
    let body = invoice_body(&input).map_err(Error::msg)?;
    let api = Api::load()?;
    let draft = api.call("POST", "/v2/invoicing/invoices", Some(&body.to_string()))?;
    let id = created_id(&draft).ok_or_else(|| Error::msg("PayPal returned no invoice id"))?;
    let sent = api.call("POST", &format!("/v2/invoicing/invoices/{id}/send"), Some(SEND))?;
    let url = payer_link(&sent).ok_or_else(|| Error::msg("PayPal returned no payer link"))?;
    Ok(Json(json!({ "reference": id, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_id(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a PayPal invoice id"))?;
    let api = Api::load()?;
    let inv = api.call("GET", &format!("/v2/invoicing/invoices/{reference}"), None)?;
    let answer = invoice_status(reference, &inv);
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("PayPal invoice {reference} is paid but its PayPal payments are unreadable"));
    }
    Ok(Json(answer))
}

/// Refunds the invoice's PayPal payment with Fiscenvo's refund id as the `PayPal-Request-Id`: PayPal
/// answers a repeat with the refund it made the first time. A refund already known (an earlier answer
/// gave its id, or the plugin kept it) is only read back.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let minor = match refund_minor(&input) {
        Ok(minor) => minor,
        Err(why) => return Ok(Json(failed(why))),
    };
    let api = Api::load()?;
    // shortcut: kept refund ids are never pruned (about 70 bytes each in the 256 KiB storage), prune old
    // ones when a company makes thousands of PayPal refunds.
    let slot = format!("refund_{}", input.refund_id);
    let kept = fiscenvo::storage_get(&slot)?.as_str().map(str::to_string);
    if let Some(id) = input.refund_reference.clone().or(kept).filter(|id| is_id(id)) {
        return Ok(Json(refund_answer(&api.call("GET", &format!("/v2/payments/refunds/{id}"), None)?)));
    }
    let inv = api.call("GET", &format!("/v2/invoicing/invoices/{}", input.reference), None)?;
    let capture = match invoice_capture(&inv, &input.currency) {
        Ok(capture) => capture,
        Err(why) => return Ok(Json(failed(why))),
    };
    let body = refund_body(minor, &input.currency, &input.refund_id).to_string();
    let path = format!("/v2/payments/captures/{capture}/refund");
    let r = api.send("POST", &path, Some(&body), Some(&input.refund_id))?;
    match r.status {
        200..=299 => {
            let answer = refund_answer(&r.json()?);
            // Kept in case this answer is lost on its way to Fiscenvo and PayPal no longer knows the request id.
            if let Some(id) = &answer.refund_reference {
                fiscenvo::storage_set(&slot, json!(id))?;
            }
            Ok(Json(answer))
        }
        // Refused (amount exceeded, disputed, unknown capture, no refund permission): nothing was refunded.
        400 | 401 | 403 | 404 | 422 => Ok(Json(failed(api_error(r.status, &r.body)))),
        // 409: the first request is still in progress; asked again, PayPal answers with its result.
        _ => Err(Error::msg(api_error(r.status, &r.body)).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "INV2-Z56S-5LLA-Q52L-CPZ5";

    /// "Show invoice details" sample of PayPal's Invoicing v2 schema (trimmed), sent and paid as described
    /// by `payment_detail` (`type`, `payment_id`, `payment_date`, `payment_date_time`, `method`, `amount`).
    fn paid() -> Value {
        json!({
            "id": ID, "status": "PAID",
            "detail": { "invoice_number": "#123", "reference": "deal-ref", "invoice_date": "2018-11-12", "currency_code": "USD",
                        "metadata": { "create_time": "2018-11-12T08:00:20Z",
                                      "recipient_view_url": "https://www.paypal.com/invoice/p/#Z56S5LLAQ52LCPZ5" } },
            "amount": { "currency_code": "USD", "value": "74.21" },
            "due_amount": { "currency_code": "USD", "value": "0.00" },
            "payments": { "paid_amount": { "currency_code": "USD", "value": "74.21" },
                          "transactions": [{ "type": "PAYPAL", "payment_id": "5TY07709HB4562045", "payment_date": "2018-11-14",
                                             "payment_date_time": "2018-11-14T21:10:00Z", "method": "PAYPAL",
                                             "amount": { "currency_code": "USD", "value": "74.21" } }] }
        })
    }

    #[test]
    fn environments_have_no_default() {
        assert_eq!(environment(Some("live")), Ok("api-m.paypal.com"));
        assert_eq!(environment(Some("sandbox")), Ok("api-m.sandbox.paypal.com"));
        assert!(environment(None).is_err(), "never live by accident");
    }

    #[test]
    fn the_draft_invoice() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "USD",
                            "description": "Invoice INV/2026/0007", "buyer": { "name": "Oasis", "email": "a@oasis.example" } });
        // As the quick start's draft: `detail.currency_code`, items with a string quantity and money value.
        assert_eq!(
            invoice_body(&input).unwrap(),
            json!({ "detail": { "currency_code": "USD", "reference": "INV/2026/0007" },
                    "items": [{ "name": "Invoice INV/2026/0007", "quantity": "1",
                                "unit_amount": { "currency_code": "USD", "value": "1050.50" } }] })
        );
        let bare = invoice_body(&json!({ "amount": "500", "currency": "EUR" })).unwrap();
        assert_eq!(bare["detail"], json!({ "currency_code": "EUR" }));
        assert_eq!(bare["items"][0]["unit_amount"]["value"], "500.00");
        assert!(invoice_body(&json!({ "amount": "1.005", "currency": "USD" })).is_err());
        assert!(invoice_body(&json!({ "amount": "10", "currency": "usd" })).is_err());
    }

    #[test]
    fn a_sent_invoice_gives_its_payer_link() {
        assert_eq!(created_id(&paid()), Some(ID.into()));
        let link = json!({ "href": "https://api-m.paypal.com/v2/invoicing/invoices/INV2-Z56S-5LLA-Q52L-CPZ5", "rel": "self", "method": "GET" });
        assert_eq!(created_id(&link), Some(ID.into()), "without the representation");
        assert_eq!(created_id(&json!({ "id": "../x" })), None);
        // The send sample of the schema (its host is the docs' own).
        let sent = json!({ "href": "https://api-m.paypal.com/invoice/p#INV2-Z56S-5LLA-Q52L-CPZ5", "rel": "payer-view", "method": "GET" });
        assert_eq!(payer_link(&sent).as_deref(), Some("https://api-m.paypal.com/invoice/p#INV2-Z56S-5LLA-Q52L-CPZ5"));
        assert_eq!(payer_link(&json!({ "href": "https://x.example/", "rel": "self" })), None);
        assert_eq!(payer_link(&json!({ "href": "http://www.paypal.com/invoice/p/#X", "rel": "payer-view" })), None);
    }

    #[test]
    fn only_paid_is_paid() {
        assert_eq!(
            invoice_status(ID, &paid()),
            json!({ "status": "paid", "amount": "74.21", "currency": "USD", "date": "2018-11-15", "reference": ID })
        );
        for s in [
            "DRAFT",
            "SENT",
            "UNPAID",
            "PAYMENT_PENDING",
            "PARTIALLY_PAID",
            "MARKED_AS_PAID",
            "PAID_EXTERNAL",
            "CANCELLED",
            "REFUNDED",
        ] {
            let mut other = paid();
            other["status"] = json!(s);
            assert_eq!(invoice_status(ID, &other), json!({ "status": s.to_ascii_lowercase(), "reference": ID }));
        }
    }

    #[test]
    fn paypal_payments_are_summed_and_dated_by_the_last() {
        let mut two = paid();
        two["payments"]["transactions"] = json!([
            { "type": "PAYPAL", "payment_id": "A", "payment_date": "2018-11-14", "method": "PAYPAL", "amount": { "currency_code": "USD", "value": "50" } },
            { "type": "PAYPAL", "payment_id": "B", "payment_date": "2018-11-20", "method": "PAYPAL", "amount": { "currency_code": "USD", "value": "24.21" } },
            { "type": "EXTERNAL", "payment_date": "2018-11-21", "method": "CASH", "amount": { "currency_code": "USD", "value": "5.00" } }
        ]);
        let answer = invoice_status(ID, &two);
        assert_eq!((answer["amount"].as_str(), answer["date"].as_str()), (Some("74.21"), Some("2018-11-20")));
        let mut odd = paid();
        odd["payments"]["transactions"][0]["amount"]["currency_code"] = json!("EUR");
        assert_eq!(invoice_status(ID, &odd)["amount"], Value::Null, "another currency is never recorded");
        let mut undated = paid();
        undated["payments"]["transactions"][0] =
            json!({ "type": "PAYPAL", "amount": { "currency_code": "USD", "value": "1" } });
        assert_eq!(invoice_status(ID, &undated)["date"], Value::Null);
        let mut none = paid();
        none["payments"] = json!(null);
        assert_eq!(invoice_status(ID, &none)["amount"], Value::Null);
    }

    const RID: &str = "0193b2c4-7d1e-7a00-8f00-1234567890ab";

    fn refund(amount: &str) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": ID, "amount": amount, "currency": "USD", "reason": "Returned",
                                       "refund_id": RID, "refund_reference": null }))
        .unwrap()
    }

    #[test]
    fn the_refund_names_its_amount_and_our_id() {
        assert_eq!(refund_minor(&refund("10.99")), Ok(1099));
        // As the "Refund captured payment" request example: a money `amount` and a `custom_id`.
        assert_eq!(
            refund_body(1099, "USD", RID),
            json!({ "amount": { "value": "10.99", "currency_code": "USD" }, "custom_id": RID })
        );
        for bad in ["0", "1.005", ""] {
            assert!(refund_minor(&refund(bad)).is_err(), "{bad}");
        }
        let mut odd = refund("1");
        odd.refund_id = "INV2-1".into();
        assert!(refund_minor(&odd).is_err());
        let mut path = refund("1");
        path.reference = "../captures".into();
        assert!(refund_minor(&path).is_err());
    }

    #[test]
    fn the_refund_goes_to_the_one_paypal_payment_of_the_invoice() {
        assert_eq!(invoice_capture(&paid(), "USD").as_deref(), Ok("5TY07709HB4562045"));
        assert!(invoice_capture(&paid(), "EUR").is_err(), "another currency");
        let mut cash = paid();
        cash["payments"]["transactions"][0]["type"] = json!("EXTERNAL");
        assert!(invoice_capture(&cash, "USD").is_err(), "a payment recorded at PayPal is not PayPal's");
        let mut two = paid();
        let again = two["payments"]["transactions"][0].clone();
        two["payments"]["transactions"].as_array_mut().unwrap().push(again);
        assert!(invoice_capture(&two, "USD").is_err());
        let mut odd = paid();
        odd["payments"]["transactions"][0]["payment_id"] = json!("../x");
        assert!(invoice_capture(&odd, "USD").is_err());
    }

    #[test]
    fn refund_statuses() {
        // The 201 example of "Refund captured payment" (with `Prefer: return=representation`).
        let done = json!({ "id": "1JU08902781691411", "amount": { "value": "10.99", "currency_code": "USD" },
                           "status": "COMPLETED", "note": "Defective product", "invoice_id": "INVOICE-123",
                           "create_time": "2018-09-11T23:24:19Z", "update_time": "2018-09-11T23:24:19Z" });
        let a = refund_answer(&done);
        assert_eq!((a.status, a.refund_reference.as_deref()), (RefundStatus::Refunded, Some("1JU08902781691411")));
        let mut pending = done.clone();
        pending["status"] = json!("PENDING");
        pending["status_details"] = json!({ "reason": "ECHECK" });
        let p = refund_answer(&pending);
        assert_eq!(
            (p.status, p.message.as_deref()),
            (RefundStatus::Pending, Some("PayPal has not made the refund yet (ECHECK)"))
        );
        for s in ["FAILED", "CANCELLED"] {
            let mut no = done.clone();
            no["status"] = json!(s);
            assert_eq!(refund_answer(&no).status, RefundStatus::Failed, "{s}");
        }
        assert_eq!(refund_answer(&json!({})).status, RefundStatus::Pending, "unknown is never failed");
        // The 422 example: the refund is more than is left on the capture.
        let exceeded = r#"{"name":"UNPROCCESSABLE_ENTITY","message":"The requested action could not be completed, is semantically incorrect, or failed business validation.","debug_id":"90bff07028f7f","details":[{"issue":"REFUND_AMOUNT_EXCEEDED","description":"The refund amount must be less than or equal to the capture amount that has not yet been refunded."}]}"#;
        assert_eq!(
            api_error(422, exceeded),
            "PayPal answered 422: The refund amount must be less than or equal to the capture amount that has not yet been refunded."
        );
        assert!(is_uuid(RID) && !is_uuid("5TY07709HB4562045"));
    }

    #[test]
    fn credentials_and_errors() {
        assert_eq!(basic("id", "secret"), "Basic aWQ6c2VjcmV0");
        // The 422 sample of the create call.
        let body = r#"{"name":"UNPROCESSABLE_ENTITY","message":"The requested action could not be performed.","debug_id":"c4f54e740e4f0",
                      "details":[{"field":"/invoicer","location":"body","issue":"INVOICER_NOT_ALLOWED_WHEN_AUTO_POPULATE_ENABLED",
                                  "description":"Invoicer value should not be provided when auto_populate_invoicer config is set to true."}]}"#;
        assert_eq!(
            api_error(422, body),
            "PayPal answered 422: Invoicer value should not be provided when auto_populate_invoicer config is set to true."
        );
        assert_eq!(
            api_error(401, r#"{"error":"invalid_client","error_description":"Client Authentication failed"}"#),
            "PayPal answered 401: Client Authentication failed"
        );
        assert_eq!(api_error(500, ""), "PayPal answered 500");
        assert_eq!(uae_date("2018-11-14T21:10:00Z").as_deref(), Some("2018-11-15"));
        assert_eq!(plain_date(&json!("2018-11-14")).as_deref(), Some("2018-11-14"));
        assert_eq!(plain_date(&json!("2018-11-14 PST")), None);
    }
}
