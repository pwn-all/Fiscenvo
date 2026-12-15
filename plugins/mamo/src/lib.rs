//! Mamo Pay payment links for invoices (docs/plugins/mamo.md).
//!
//! `payment_create` creates a Mamo payment link for the amount due that takes one payment (`capacity: 1`)
//! and has no expiry date, so it stays payable until it is paid; `payment_status` reads the link back and
//! reports its captured payment. Polling is the source of truth, so there is no webhook.
//! `payment_refund` refunds the link's captured payment (`POST /payments/{id}/refunds`) with Fiscenvo's
//! refund id as the `Idempotency-Key`, and remembers which refunds the payment had before, so a refund
//! whose answer was lost is found on the payment instead of being made twice.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{
    self as fiscenvo, FnResult, Json, PaymentRefund, RefundAnswer, RefundStatus, extism_pdk, plugin_fn,
};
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
    let amount = amount_minor(&c["amount"]);
    let currency = c["amount_currency"].as_str().or(link["amount_currency"].as_str());
    // `settlement_amount` is a string with thousands separators ("1,356.42", "0.00" until settled) and
    // `settlement_date` an expected date ("-" until scheduled): the host keeps only a payout it can read.
    let net = c["settlement_amount"].as_str().map(|n| n.replace(',', ""));
    json!({ "status": "paid", "amount": amount.map(decimal), "currency": currency,
            "date": c["created_date"].as_str().and_then(mamo_date), "reference": reference,
            "payout": {"date":c["settlement_date"],"net":net,"currency":c["settlement_currency"]} })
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

/// A request to Mamo's API with the key of the chosen environment, answered whatever its status;
/// `idempotency` goes out as the `Idempotency-Key`.
fn send(
    method: &str,
    path: &str,
    body: Option<&Value>,
    idempotency: Option<&str>,
) -> Result<fiscenvo::Response, Error> {
    let base = api_base(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let key = key.ok_or_else(|| Error::msg("Set the Mamo API key on the plugin page"))?;
    let auth = format!("Bearer {key}");
    let mut headers =
        vec![("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    headers.extend(idempotency.map(|k| ("idempotency-key", k)));
    let body = body.map(Value::to_string);
    Ok(fiscenvo::http(method, &format!("{base}{path}"), &headers, body.as_deref())?)
}

/// A call to Mamo's API; a refusal is an error.
fn call(method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
    let r = send(method, path, body, None)?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok(r.json()?)
}

/// Fiscenvo's refund id: a UUID.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// A Mamo amount (a JSON number or a decimal string) in minor units.
fn amount_minor(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => minor_units(&n.to_string()),
        Value::String(s) => minor_units(s),
        _ => None,
    }
}

/// The refund amount of `payment_refund`'s input in minor units, once its ids are safe to use.
fn refund_minor(input: &PaymentRefund) -> Result<u64, String> {
    if !is_link_id(&input.reference) {
        return Err("Not a Mamo payment link id".into());
    }
    if !is_uuid(&input.refund_id) {
        return Err("Not a refund id".into());
    }
    let minor = minor_units(&input.amount).ok_or("The refund amount is not a valid amount")?;
    if minor >= 1_000_000_000_000_000 {
        return Err("The refund amount is too large".into());
    }
    Ok(minor)
}

/// The refund call's body: the amount of this refund (not a running total) as a decimal number.
fn refund_body(minor: u64) -> Value {
    json!({ "amount": minor as f64 / 100.0 })
}

/// The id of a link's captured payment: the one a refund goes to.
fn captured_payment(link: &Value) -> Option<String> {
    let charges = link["charges"].as_array()?;
    let id = charges.iter().find(|c| c["status"] == "captured")?["id"].as_str().filter(|id| is_link_id(id))?;
    Some(id.to_string())
}

/// Whether `payment` can take a refund of `minor` in `currency`: captured, in that currency, with at
/// least that much left to refund (`max_refund_amount`).
fn refundable(payment: &Value, minor: u64, currency: &str) -> Result<(), String> {
    if payment["status"] != "captured" {
        return Err("The Mamo payment is not captured, so there is nothing to refund".into());
    }
    if payment["amount_currency"] != currency {
        return Err("The Mamo payment is in another currency".into());
    }
    match amount_minor(&payment["max_refund_amount"]) {
        Some(left) if minor <= left => Ok(()),
        // `0` (all refunded) is not a valid amount, so it lands here too.
        _ => Err("The refund is more than is left to refund on the Mamo payment".into()),
    }
}

/// The ids of the refunds a payment has (Mamo lists each one once it is under way).
fn refund_ids(payment: &Value) -> Vec<String> {
    let refunds = payment["refunds"].as_array().map(Vec::as_slice).unwrap_or_default();
    refunds.iter().filter_map(|r| r["id"].as_str().map(str::to_string)).collect()
}

/// Our refund among the payment's: the one an earlier answer named, or else the first one for `minor`
/// that the payment did not have before our call (`before`, from the marker).
fn ours(payment: &Value, known: Option<&str>, before: Option<&[String]>, minor: u64) -> Option<String> {
    let refunds = payment["refunds"].as_array().map(Vec::as_slice).unwrap_or_default();
    let id = |r: &Value| r["id"].as_str().map(str::to_string);
    if let Some(k) = known {
        return refunds.iter().filter_map(id).find(|r| r == k);
    }
    let before = before?;
    refunds.iter().filter(|r| amount_minor(&r["amount"]) == Some(minor)).filter_map(id).find(|r| !before.contains(r))
}

/// The answer for our refund `id`, listed on `payment`. Mamo gives one refund status per payment, so it
/// is `refunded` on `success`, `failed` only when ours is the payment's one refund, and else pending.
fn listed_answer(payment: &Value, id: &str) -> RefundAnswer {
    let only = refund_ids(payment) == [id];
    let (status, message) = match payment["refund_status"].as_str() {
        Some("success") => (RefundStatus::Refunded, None),
        Some("failed") if only => (RefundStatus::Failed, Some("Mamo reports the refund failed".to_string())),
        Some("failed") => (
            RefundStatus::Pending,
            Some("Mamo reports a failed refund on this payment: check it in the Mamo dashboard".into()),
        ),
        _ => (RefundStatus::Pending, None),
    };
    RefundAnswer { status, refund_reference: Some(id.to_string()), message }
}

/// The answer of the refund call: `success` is refunded, `failed` and `empty` (nothing was refunded: the
/// payment is not captured) failed, `pending` and `initiated` still pending.
fn created_answer(v: &Value) -> RefundAnswer {
    let (status, message) = match v["refund_status"].as_str() {
        Some("success") => (RefundStatus::Refunded, None),
        Some("failed") => (RefundStatus::Failed, Some("Mamo could not make the refund".to_string())),
        Some("empty") => {
            (RefundStatus::Failed, Some("The Mamo payment is not captured, so nothing was refunded".into()))
        }
        Some("pending") => {
            (RefundStatus::Pending, Some("Mamo makes the refund once your Mamo balance covers it".into()))
        }
        _ => (RefundStatus::Pending, None),
    };
    RefundAnswer { status, refund_reference: None, message }
}

fn failed(message: String) -> RefundAnswer {
    RefundAnswer { status: RefundStatus::Failed, refund_reference: None, message: Some(message) }
}

/// What an earlier ask about this refund left in storage: Mamo's answer, or, sent with the answer lost or
/// accepted without its refund showing (also a 1.1.0 marker), `pending` for an admin to check. A refund of
/// the same amount listed since could be another one (another credit note's, or made in the dashboard),
/// and Mamo forgets idempotency keys after about 7 days, so the refund is neither guessed nor sent again.
/// `None`: never sent.
fn earlier(marker: &Value, link: &str) -> Option<RefundAnswer> {
    if marker.is_null() {
        return None;
    }
    let kept = serde_json::from_value::<RefundAnswer>(marker["answer"].clone()).ok();
    Some(kept.filter(|a| a.status != RefundStatus::Pending || a.refund_reference.is_some()).unwrap_or_else(|| {
        let why = format!(
            "Mamo's answer to this refund was lost or named no refund, so it is not known whether it was made: check payment link {link} in the Mamo dashboard"
        );
        RefundAnswer { status: RefundStatus::Pending, refund_reference: None, message: Some(why) }
    }))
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

/// Refunds the link's captured payment. Before the call, a marker keeps the refunds the payment had,
/// and the call carries Fiscenvo's refund id as the `Idempotency-Key`; asked again, a new refund of
/// that amount on the payment is ours, a refund Mamo accepted (`409` on a repeat) is waited for, and
/// only a call that never reached Mamo is made again.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<PaymentRefund>) -> FnResult<Json<RefundAnswer>> {
    let minor = match refund_minor(&input) {
        Ok(minor) => minor,
        Err(why) => return Ok(Json(failed(why))),
    };
    let slot = format!("refund_{}", input.refund_id);
    let kept = earlier(&fiscenvo::storage_get(&slot)?, &input.reference);
    // The refund's id (from Fiscenvo, or kept from an answer that never reached it) is read for its state.
    let known = input.refund_reference.clone().or_else(|| kept.as_ref()?.refund_reference.clone());
    if let (None, Some(kept)) = (&known, kept) {
        return Ok(Json(kept));
    }
    let link = call("GET", &format!("/links/{}", input.reference), None)?;
    // A refund leaves the payment captured: none means none was ever refunded.
    let Some(payment_id) = captured_payment(&link) else {
        return Ok(Json(failed("The Mamo link has no captured payment to refund".into())));
    };
    let path = format!("/payments/{payment_id}");
    let payment = call("GET", &path, None)?;
    if let Some(known) = known {
        return Ok(Json(match ours(&payment, Some(&known), None, minor) {
            Some(id) => listed_answer(&payment, &id),
            None => RefundAnswer {
                status: RefundStatus::Pending,
                refund_reference: Some(known),
                message: Some(
                    "Mamo accepted the refund and has not made it yet (it waits until your Mamo balance covers it)"
                        .into(),
                ),
            },
        }));
    }
    if let Err(why) = refundable(&payment, minor, &input.currency) {
        return Ok(Json(failed(why)));
    }
    // shortcut: markers are never pruned (about 100 bytes each in the 256 KiB storage), prune old ones
    // when a company makes thousands of Mamo refunds. Written first: asked again, it is never sent twice.
    fiscenvo::storage_set(&slot, json!({ "sent": true }))?;
    let r = send("POST", &format!("{path}/refunds"), Some(&refund_body(minor)), Some(&input.refund_id))?;
    let answer = match r.status {
        200..=299 => {
            let mut answer = created_answer(&r.json()?);
            // Mamo's answer names no refund: ours is the new one on the payment right after this very request
            // (one refund of an invoice at a time), when listed yet.
            if answer.status != RefundStatus::Failed
                && let Ok(after) = call("GET", &path, None)
            {
                answer.refund_reference = ours(&after, None, Some(&refund_ids(&payment)), minor);
            }
            answer
        }
        // Mamo: "any other error: nothing was processed".
        400 | 401 | 403 | 404 | 422 => failed(api_error(r.status, &r.body)),
        // 409 (the key used before) and anything else: not known whether Mamo refunded.
        _ => return Err(Error::msg(api_error(r.status, &r.body)).into()),
    };
    fiscenvo::storage_set(&slot, json!({ "answer": answer }))?;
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
            json!({ "status": "paid", "amount": "100.00", "currency": "AED", "date": "2023-05-31", "reference": REF,
                "payout": {"date":"2023-06-05","net":"356.42","currency":"AED"} })
        );
        // Mamo writes the settlement with thousands separators (its charge object: "1,356.42").
        let mut big = with_charge("captured", json!(1500));
        big["charges"][0]["settlement_amount"] = json!("1,356.42");
        assert_eq!(link_status(REF, &big)["payout"]["net"], "1356.42");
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

    const RID: &str = "0193b2c4-7d1e-7a00-8f00-1234567890ab";

    /// "Fetch payment info" 200 example from Mamo's docs (trimmed): AED 10 refunded in two parts.
    const PAYMENT: &str = r#"{
        "status": "captured", "id": "PAY-7A8B9C0D1E", "amount": 10, "amount_currency": "AED",
        "refund_amount": 10, "refund_status": "success",
        "refunds": [
            { "id": "REFUND-2B3C4D5E6F", "amount": 2, "amount_currency": "AED", "billing_amount": 2, "billing_amount_currency": "AED" },
            { "id": "REFUND-1A2B3C4D5E", "amount": 8, "amount_currency": "AED", "billing_amount": 8, "billing_amount_currency": "AED" }
        ],
        "created_date": "2026-07-20-10-35-00", "payment_link_id": "MB-LINK-3C4D5E6F7A", "max_refund_amount": 0
    }"#;

    fn refund(amount: &str) -> PaymentRefund {
        serde_json::from_value(json!({ "reference": REF, "amount": amount, "currency": "AED", "reason": null,
                                       "refund_id": RID, "refund_reference": null }))
        .unwrap()
    }

    /// The payment object of Mamo's docs before any refund ("The payment object" raw sample, trimmed).
    fn unrefunded() -> Value {
        json!({ "status": "captured", "id": "PAY-3C4D5E6F7A", "amount": 33.99, "amount_currency": "AED",
                "refund_amount": 0, "refund_status": "No refund", "refunds": [], "max_refund_amount": 33.99 })
    }

    #[test]
    fn the_refund_is_a_decimal_number_of_this_refund_only() {
        assert_eq!(refund_minor(&refund("10")), Ok(1000));
        // The request example of "Refund payment": `{ "amount": 10 }`.
        assert_eq!(refund_body(1000).to_string(), r#"{"amount":10.0}"#);
        assert_eq!(refund_body(3399), json!({ "amount": 33.99 }));
        for bad in ["0", "1.005", "-2", ""] {
            assert!(refund_minor(&refund(bad)).is_err(), "{bad}");
        }
        let mut odd = refund("1");
        odd.refund_id = "x".into();
        assert!(refund_minor(&odd).is_err());
        let mut path = refund("1");
        path.reference = "MB-LINK/../payments".into();
        assert!(refund_minor(&path).is_err());
    }

    #[test]
    fn the_refund_goes_to_the_captured_payment() {
        let link: Value = serde_json::from_str(FETCHED).unwrap();
        assert_eq!(captured_payment(&link).as_deref(), Some("PAY-6F7A8B9C0D"));
        assert_eq!(captured_payment(&with_charge("failed", json!(100))), None);
        assert_eq!(captured_payment(&json!({ "charges": [{ "status": "captured", "id": "../x" }] })), None);
    }

    #[test]
    fn only_what_is_left_on_a_captured_payment_in_its_currency() {
        let p = unrefunded();
        assert_eq!(refundable(&p, 3399, "AED"), Ok(()));
        assert_eq!(refundable(&p, 1000, "AED"), Ok(()), "partial");
        assert!(refundable(&p, 3400, "AED").is_err());
        assert!(refundable(&p, 1000, "USD").is_err());
        let done: Value = serde_json::from_str(PAYMENT).unwrap();
        assert!(refundable(&done, 1, "AED").is_err(), "fully refunded: max_refund_amount 0");
        let mut held = p;
        held["status"] = json!("authorized");
        assert!(refundable(&held, 100, "AED").is_err());
    }

    #[test]
    fn our_refund_is_the_new_one_for_our_amount() {
        let p: Value = serde_json::from_str(PAYMENT).unwrap();
        let before = vec!["REFUND-2B3C4D5E6F".to_string()];
        assert_eq!(ours(&p, None, Some(&before), 800).as_deref(), Some("REFUND-1A2B3C4D5E"));
        assert_eq!(ours(&p, None, Some(&before), 200), None, "the one of that amount was there before");
        assert_eq!(ours(&p, None, None, 800), None, "no marker: nothing was sent, nothing is ours");
        assert_eq!(ours(&p, Some("REFUND-2B3C4D5E6F"), None, 800).as_deref(), Some("REFUND-2B3C4D5E6F"));
        assert_eq!(ours(&p, Some("REFUND-9"), Some(&[]), 800), None, "a known one is never swapped");
        assert_eq!(refund_ids(&p), ["REFUND-2B3C4D5E6F", "REFUND-1A2B3C4D5E"]);
    }

    #[test]
    fn refund_statuses() {
        let mut p: Value = serde_json::from_str(PAYMENT).unwrap();
        let a = listed_answer(&p, "REFUND-1A2B3C4D5E");
        assert_eq!((a.status, a.refund_reference.as_deref()), (RefundStatus::Refunded, Some("REFUND-1A2B3C4D5E")));
        p["refund_status"] = json!("initiated");
        assert_eq!(listed_answer(&p, "REFUND-1A2B3C4D5E").status, RefundStatus::Pending);
        p["refund_status"] = json!("failed");
        assert_eq!(listed_answer(&p, "REFUND-1A2B3C4D5E").status, RefundStatus::Pending, "whose failure is unknown");
        p["refunds"].as_array_mut().unwrap().remove(0);
        assert_eq!(listed_answer(&p, "REFUND-1A2B3C4D5E").status, RefundStatus::Failed, "the only refund");
        // The 200 example of "Refund payment", and the states it documents.
        assert_eq!(
            created_answer(&json!({ "refund_amount": 20, "refund_status": "success" })).status,
            RefundStatus::Refunded
        );
        for (state, status) in [
            ("pending", RefundStatus::Pending),
            ("initiated", RefundStatus::Pending),
            ("failed", RefundStatus::Failed),
            ("empty", RefundStatus::Failed),
        ] {
            assert_eq!(
                created_answer(&json!({ "refund_amount": 0.0, "refund_status": state })).status,
                status,
                "{state}"
            );
        }
        assert_eq!(created_answer(&json!({})).status, RefundStatus::Pending, "unknown is never failed");
        let blocked = r#"{"messages":["See errors"],"error_code":"VALIDATION_ERROR","errors":["Amount must be less than AED 0.00"]}"#;
        assert_eq!(api_error(422, blocked), "Mamo answered 422: Amount must be less than AED 0.00");
    }

    #[test]
    fn asked_again_a_refund_is_never_sent_twice_nor_guessed() {
        let link = "MB-LINK-7A8B9C0D1E";
        assert!(earlier(&Value::Null, link).is_none(), "never sent: send it");
        // Mamo's answer was kept: its refund id is read again, a refusal or a success repeated.
        let mut named = created_answer(&json!({ "refund_status": "pending" }));
        named.refund_reference = Some("REFUND-1A2B3C4D5E".into());
        let kept = earlier(&json!({ "answer": named }), link).unwrap();
        assert_eq!(kept.refund_reference.as_deref(), Some("REFUND-1A2B3C4D5E"));
        for done in
            [failed("Mamo answered 422: too much".into()), created_answer(&json!({ "refund_status": "success" }))]
        {
            let status = done.status;
            assert_eq!(earlier(&json!({ "answer": done }), link).unwrap().status, status);
        }
        // Sent with its answer lost, accepted without its refund showing, or a 1.1.0 marker: pending for an
        // admin, even with a new refund of the same amount on the payment now.
        let unnamed = created_answer(&json!({ "refund_status": "initiated" }));
        for lost in [json!({ "sent": true }), json!({ "answer": unnamed }), json!({ "before": [], "accepted": true })] {
            let a = earlier(&lost, link).unwrap();
            assert_eq!((a.status, a.refund_reference), (RefundStatus::Pending, None), "{lost}");
            assert!(a.message.unwrap().contains(&format!("check payment link {link} in the Mamo dashboard")));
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
