//! Amazon Payment Services (formerly PAYFORT) payment links for invoices (docs/plugins/aps.md).
//!
//! `payment_create` generates a payment link (`PAYMENT_LINK`) for the amount due, payable until 30 days
//! after the invoice's due date; `payment_status` reads it back (`CHECK_PAYMENT_LINK_STATUS`): `Paid` is
//! paid, at the link's amount and currency. `payment_refund` refunds the link's payment (`REFUND` by its
//! `merchant_reference`) with Fiscenvo's refund id as `maintenance_reference`, and once it may have been
//! sent, looks that refund up (`CHECK_STATUS` by `maintenance_reference`) before it ever sends it again.
//! Every request is signed and every answer's signature checked before anything in it is used. Polling is
//! the source of truth, so there is no webhook.
//!
//! The pure functions (request building, signatures, response mapping) are split from the host calls so
//! `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};

type Error = extism_pdk::Error;

/// How long a link stays payable after the invoice's due date (or after today, when it is past or absent).
const VALID_DAYS: u32 = 30;

/// The API host of the `environment` setting (payment pages are on `checkout.payfort.com` and
/// `sbcheckout.payfort.com`; Fiscenvo accepts a link only on a site the plugin was granted).
fn environment(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("paymentservices.payfort.com"),
        Some("test") => Ok("sbpaymentservices.payfort.com"),
        _ => Err("Choose the Amazon Payment Services environment (test or live) on the plugin page".into()),
    }
}

/// The text APS signs ("Signature Calculation"): the parameters sorted by name, `name=value` each with
/// nothing between them, wrapped in the SHA phrase. `signature` and null values are left out, empty
/// strings kept.
fn signing_string(params: &Value, phrase: &str) -> String {
    let empty = serde_json::Map::new();
    let params = params.as_object().unwrap_or(&empty);
    let mut keys: Vec<&String> = params.keys().filter(|k| *k != "signature" && !params[*k].is_null()).collect();
    keys.sort();
    let mut s = phrase.to_string();
    for k in keys {
        match &params[k] {
            Value::String(v) => s.push_str(&format!("{k}={v}")),
            // Numbers as written. These commands document no nested values: one signs as its JSON text
            // and so fails the check instead of being trusted.
            v => s.push_str(&format!("{k}={v}")),
        }
    }
    s.push_str(phrase);
    s
}

/// The signature (lowercase hex) with the account's SHA type.
fn signature(params: &Value, phrase: &str, sha512: bool) -> String {
    let s = signing_string(params, phrase);
    let digest = if sha512 { Sha512::digest(s.as_bytes()).to_vec() } else { Sha256::digest(s.as_bytes()).to_vec() };
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The merchant's credentials (Integration Settings → Security Settings in the APS dashboard).
struct Keys {
    access_code: String,
    merchant: String,
    request_phrase: String,
    response_phrase: String,
    sha512: bool,
}

impl Keys {
    /// `params` with the merchant's access code, identifier and the request signature.
    fn sign(&self, mut params: Value) -> Value {
        params["access_code"] = json!(self.access_code);
        params["merchant_identifier"] = json!(self.merchant);
        params["signature"] = json!(signature(&params, &self.request_phrase, self.sha512));
        params
    }

    /// APS's answer, once its signature (over its other parameters, with the SHA response phrase) checks
    /// out; compared in constant time, in either case.
    fn verify(&self, answer: Value) -> Result<Value, String> {
        let got = answer["signature"].as_str().unwrap_or_default().to_ascii_lowercase();
        let want = signature(&answer, &self.response_phrase, self.sha512);
        let same = got.len() == want.len() && got.bytes().zip(want.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0;
        if same && !self.response_phrase.is_empty() {
            Ok(answer)
        } else {
            Err(format!(
                "{} (its signature does not match: check the SHA response phrase and SHA type)",
                refusal(&answer)
            ))
        }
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

/// An APS amount (minor units, a string or a number).
fn aps_minor(v: &Value) -> Option<u64> {
    let n = match v {
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        v => v.as_u64(),
    };
    n.filter(|n| *n > 0)
}

fn is_currency(c: &str) -> bool {
    c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase())
}

/// A `merchant_reference`: up to 40 letters, digits, `-`, `_` and `.`.
fn is_reference(s: &str) -> bool {
    (1..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Fiscenvo's refund id (a UUID) as the `maintenance_reference` (up to 200 characters).
fn is_refund_id(s: &str) -> bool {
    (1..=200).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A new `merchant_reference` for each link (APS wants one per request): the invoice number and the time,
/// "INV/2026/7" at 09:30:15 UTC → "INV-2026-7-20261211093015" (40 characters at most).
fn merchant_reference(number: Option<&str>, invoice_id: &str, now: &str) -> Option<String> {
    let stamp: String = now.get(..19)?.chars().filter(char::is_ascii_digit).collect();
    if stamp.len() != 14 {
        return None;
    }
    let clean = |s: &str| -> String {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).take(25).collect()
    };
    let base = number
        .map(clean)
        .filter(|n| n.bytes().any(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| invoice_id.chars().filter(char::is_ascii_alphanumeric).take(25).collect());
    Some(format!("{base}-{stamp}"))
}

fn days_in(y: u32, m: u32) -> u32 {
    match m {
        2 if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `date` (YYYY-MM-DD) plus `n` days.
fn add_days(date: &str, n: u32) -> Option<String> {
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| date.get(r)?.parse::<u32>().ok();
    let (mut y, mut m, mut d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if !(1..=12).contains(&m) || d == 0 || d > days_in(y, m) {
        return None;
    }
    for _ in 0..n {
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

/// The link's `request_expiry_date`: the end of the day (UAE time) `VALID_DAYS` after the due date, or after
/// today when the invoice is overdue or has none.
fn expiry(due_date: Option<&str>, today: &str) -> Option<String> {
    let from = due_date.filter(|d| *d > today).unwrap_or(today);
    Some(format!("{}T23:59:59+04:00", add_days(from, VALID_DAYS)?))
}

/// Free text as APS takes it in `order_description`: letters, digits, space and `' / . _ - # : $`.
fn description(s: &str) -> Option<String> {
    let kept: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || " '/._-#:$".contains(*c)).take(150).collect();
    Some(kept.trim().to_string()).filter(|d| !d.is_empty())
}

/// The `PAYMENT_LINK` request for `payment_create`'s input (before the credentials and signature).
fn link_request(input: &Value) -> Result<Value, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| is_currency(c)).ok_or("The invoice has no currency")?;
    // Mandatory, and APS' fraud screening blocks a made-up one.
    let email = input["buyer"]["email"].as_str().map(str::trim).filter(|e| e.contains('@') && e.len() <= 254);
    let email = email.ok_or("Amazon Payment Services needs the customer's email address, and this invoice has none")?;
    let today = input["today"].as_str().unwrap_or_default();
    let expires = expiry(input["due_date"].as_str(), today).ok_or("No valid date for the link's expiry")?;
    let reference = merchant_reference(
        input["number"].as_str(),
        input["invoice_id"].as_str().unwrap_or_default(),
        input["now"].as_str().unwrap_or_default(),
    )
    .ok_or("No valid time for the link's reference")?;
    let mut p = json!({ "service_command": "PAYMENT_LINK", "merchant_reference": reference, "amount": amount,
                        "currency": currency, "language": "en", "customer_email": email,
                        "request_expiry_date": expires, "notification_type": "NONE", "link_command": "PURCHASE" });
    if let Some(d) = input["description"].as_str().and_then(description) {
        p["order_description"] = json!(d);
    }
    // `customer_name` is "Alpha", 40 at most: a name in other letters is left to the payment page.
    let name = input["buyer"]["name"].as_str().map(str::trim).unwrap_or_default();
    if !name.is_empty() && name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
        p["customer_name"] = json!(name);
    }
    Ok(p)
}

/// APS's result for people: its response code and message, never the whole answer.
fn refusal(a: &Value) -> String {
    let code = a["response_code"].as_str().filter(|c| c.len() <= 5 && c.bytes().all(|b| b.is_ascii_digit()));
    let why: String = a["response_message"].as_str().unwrap_or_default().chars().take(200).collect();
    match (code, why.is_empty()) {
        (Some(c), false) => format!("Amazon Payment Services answered {c}: {why}"),
        (Some(c), true) => format!("Amazon Payment Services answered {c}"),
        (None, _) => "Amazon Payment Services gave no readable answer".into(),
    }
}

/// The reference and link of a generated payment link (status 48: "Generating invoice payment link success").
fn created(reference: &str, a: &Value) -> Result<(String, String), String> {
    let url = a["payment_link"].as_str().filter(|u| u.starts_with("https://"));
    match (a["status"].as_str(), url) {
        (Some("48"), Some(url)) if a["merchant_reference"] == reference => Ok((reference.to_string(), url.to_string())),
        _ => Err(refusal(a)),
    }
}

/// The `payment_status` answer for a `CHECK_PAYMENT_LINK_STATUS` answer: `Paid` is paid, at the link's
/// amount and currency. APS gives no payment date, so Fiscenvo dates it with the day it sees it paid.
fn link_status(reference: &str, a: &Value) -> Result<Value, String> {
    let status = a["payment_link_status"].as_str().filter(|_| a["merchant_reference"] == reference);
    let status = status.ok_or_else(|| refusal(a))?.to_ascii_lowercase();
    Ok(match status.as_str() {
        "paid" => json!({ "status": "paid", "amount": aps_minor(&a["amount"]).map(decimal),
                          "currency": a["currency"], "reference": reference }),
        "open" => json!({ "status": "pending", "reference": reference }),
        "closed" => json!({ "status": "cancelled", "reference": reference }),
        other => json!({ "status": other, "reference": reference }),
    })
}

/// The `REFUND` request for `payment_refund`'s input (before the credentials and signature).
fn refund_request(input: &Value) -> Result<Value, String> {
    let reference = input["reference"].as_str().filter(|r| is_reference(r));
    let reference = reference.ok_or("Not an Amazon Payment Services payment reference")?;
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The refund amount is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| is_currency(c)).ok_or("The refund has no currency")?;
    let id = input["refund_id"].as_str().filter(|i| is_refund_id(i)).ok_or("The refund has no valid id")?;
    let mut p = json!({ "command": "REFUND", "merchant_reference": reference, "amount": amount, "currency": currency,
                        "language": "en", "maintenance_reference": id });
    if let Some(d) = input["reason"].as_str().and_then(description) {
        p["order_description"] = json!(d);
    }
    Ok(p)
}

/// `CHECK_STATUS` by `maintenance_reference` alone: that one refund ("Check Status API").
fn refund_lookup(refund_id: &str) -> Value {
    json!({ "query_command": "CHECK_STATUS", "maintenance_reference": refund_id, "language": "en" })
}

/// The `payment_refund` answer for a refund's two-digit status (APS status codes), `None` when unknown.
fn refund_answer(status: &str, refund_id: &str, a: &Value) -> Option<Value> {
    match status {
        "06" => Some(json!({ "status": "refunded", "refund_reference": refund_id })),
        // Refund failed, or an invalid request APS did not carry out.
        "07" | "00" => Some(json!({ "status": "failed", "message": refusal(a) })),
        // Uncertain, pending, on hold, in review.
        "15" | "19" | "20" | "40" => Some(json!({ "status": "pending", "refund_reference": refund_id })),
        _ => None,
    }
}

/// What looking a refund up says: its answer, `None` when APS has no such refund (message 036, "Order not
/// found": it was never made), `Err` when it cannot tell. A refund APS already answered (`known`) is never
/// taken for unmade: not finding it is APS lagging, and sending it again could refund twice.
fn looked_up(refund_id: &str, known: bool, a: &Value) -> Result<Option<Value>, String> {
    let code = a["response_code"].as_str().unwrap_or_default();
    match a["status"].as_str() {
        Some("12") => a["transaction_status"]
            .as_str()
            .and_then(|t| refund_answer(t, refund_id, a))
            .map(Some)
            .ok_or_else(|| refusal(a)),
        Some(_) if code.len() == 5 && code.ends_with("036") && !known => Ok(None),
        _ => Err(refusal(a)),
    }
}

struct Api {
    host: &'static str,
    keys: Keys,
}

impl Api {
    fn load() -> Result<Api, Error> {
        let host = environment(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let secret = |key: &str, what: &str| -> Result<String, Error> {
            let v = fiscenvo::secret(key)?.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
            v.ok_or_else(|| Error::msg(format!("Set the {what} on the plugin page")))
        };
        let merchant = fiscenvo::setting("merchant_identifier")?.as_str().map(str::trim).map(str::to_string);
        let merchant = merchant.filter(|m| (1..=20).contains(&m.len()) && m.bytes().all(|b| b.is_ascii_alphanumeric()));
        let keys = Keys {
            access_code: secret("access_code", "access code")?,
            merchant: merchant.ok_or_else(|| Error::msg("Set the merchant identifier on the plugin page"))?,
            request_phrase: secret("sha_request_phrase", "SHA request phrase")?,
            response_phrase: secret("sha_response_phrase", "SHA response phrase")?,
            sha512: fiscenvo::setting("sha_type")?.as_str() == Some("SHA-512"),
        };
        Ok(Api { host, keys })
    }

    /// Signs `params`, posts them and returns APS's answer once its signature checks out.
    fn call(&self, params: Value) -> Result<Value, Error> {
        let body = self.keys.sign(params).to_string();
        let url = format!("https://{}/FortAPI/paymentApi", self.host);
        let headers = [("content-type", "application/json"), ("accept", "application/json")];
        let r = fiscenvo::http("POST", &url, &headers, Some(&body))?;
        if !(200..300).contains(&r.status) {
            return Err(Error::msg(format!("Amazon Payment Services answered {}", r.status)));
        }
        self.keys.verify(r.json()?).map_err(Error::msg)
    }
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let request = link_request(&input).map_err(Error::msg)?;
    let reference = request["merchant_reference"].as_str().unwrap_or_default().to_string();
    let answer = Api::load()?.call(request)?;
    let (reference, url) = created(&reference, &answer).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_reference(r));
    let reference = reference.ok_or_else(|| Error::msg("Not an Amazon Payment Services link reference"))?;
    let query = json!({ "query_command": "CHECK_PAYMENT_LINK_STATUS", "merchant_reference": reference });
    let answer = Api::load()?.call(query)?;
    Ok(Json(link_status(reference, &answer).map_err(Error::msg)?))
}

#[plugin_fn]
pub fn payment_refund(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let refund = refund_request(&input).map_err(Error::msg)?;
    let id = refund["maintenance_reference"].as_str().unwrap_or_default().to_string();
    let api = Api::load()?;
    // Set before the refund is sent: once it may have reached APS, it is looked up before it is sent again.
    let mark = format!("refund_{id}");
    let known = input["refund_reference"].is_string();
    if (known || !fiscenvo::storage_get(&mark)?.is_null())
        && let Some(answer) = looked_up(&id, known, &api.call(refund_lookup(&id))?).map_err(Error::msg)?
    {
        return finish(&mark, answer);
    }
    fiscenvo::storage_set(&mark, json!(true))?;
    let a = api.call(refund)?;
    let answer = a["status"].as_str().and_then(|s| refund_answer(s, &id, &a));
    finish(&mark, answer.ok_or_else(|| Error::msg(refusal(&a)))?)
}

/// Answers a refund; a final one no longer needs its mark.
fn finish(mark: &str, answer: Value) -> FnResult<Json<Value>> {
    if answer["status"] != "pending" {
        fiscenvo::storage_set(mark, Value::Null)?;
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(phrase: &str) -> Keys {
        Keys {
            access_code: "zx0IPmPy5jp1vAz8Kpg7".into(),
            merchant: "CycHZxVj".into(),
            request_phrase: "MySecretKey123".into(),
            response_phrase: phrase.into(),
            sha512: false,
        }
    }

    /// APS signs its answer the same way, with the SHA response phrase.
    fn signed_by_aps(mut answer: Value, phrase: &str) -> Value {
        answer["signature"] = json!(signature(&answer, phrase, false));
        answer
    }

    /// The parameters of "Signature Calculation" in the APS docs. The digest shown there is a placeholder
    /// (66 hex digits), so the expected values were computed from the documented wrapped string with
    /// Python's hashlib.
    #[test]
    fn signatures_follow_the_documented_steps() {
        let params = json!({ "command": "PURCHASE", "access_code": "SILgpo7pWbmzuURp2qri",
                             "merchant_identifier": "MxvOupuG", "merchant_reference": "ORD-12345-2024",
                             "amount": "2000", "currency": "AED", "language": "en",
                             "customer_email": "customer@example.com" });
        assert_eq!(
            signing_string(&params, "MySecretKey123"),
            "MySecretKey123access_code=SILgpo7pWbmzuURp2qriamount=2000command=PURCHASEcurrency=AEDcustomer_email=customer@example.comlanguage=enmerchant_identifier=MxvOupuGmerchant_reference=ORD-12345-2024MySecretKey123"
        );
        assert_eq!(
            signature(&params, "MySecretKey123", false),
            "d024d03e3c2b2abcdcd10723491db49224eac5c6754f3b95121b9e2f4eb386bd"
        );
        assert_eq!(
            signature(&params, "MySecretKey123", true),
            "b6dc1d4bbabb1c542f6ee0e0970400abc519116ce1e675c7637fc4570f284244f00cc0cbad4965cba29338a69c44183d841674d032dfcc494fba9613f61a6be1"
        );
        // A number signs as written, the signature and null values are left out, empty strings kept.
        let mut numeric = params.clone();
        numeric["amount"] = json!(2000);
        numeric["signature"] = json!("x");
        numeric["order_description"] = Value::Null;
        assert_eq!(signature(&numeric, "MySecretKey123", false), signature(&params, "MySecretKey123", false));
        numeric["return_url"] = json!("");
        assert!(signing_string(&numeric, "P").contains("merchant_reference=ORD-12345-2024return_url=P"));
    }

    #[test]
    fn requests_carry_the_credentials_and_their_signature() {
        let k = keys("out");
        let signed =
            k.sign(json!({ "query_command": "CHECK_PAYMENT_LINK_STATUS", "merchant_reference": "INV-2024-001" }));
        assert_eq!(signed["access_code"], "zx0IPmPy5jp1vAz8Kpg7");
        assert_eq!(signed["merchant_identifier"], "CycHZxVj");
        let sig = signed["signature"].as_str().unwrap();
        assert_eq!(sig, signature(&signed, "MySecretKey123", false));
        assert_eq!(sig.len(), 64);
    }

    /// The "Paid" answer of "Manage payment links" in the APS docs (its signature replaced by one made with
    /// a test response phrase).
    const PAID: &str = r#"{
        "amount": "200700", "response_code": "12000", "payment_link_status": "Paid",
        "request_expiry_date": "2025-12-27T06:55:42Z", "payment_link_id": "169996200023293942",
        "signature": "a6304aeaa7f8e1fa3a44dad59e42faaa9f46c5f9c3360841df7b54b6f8acb921",
        "merchant_identifier": "9f4fa20b", "access_code": "5Y0mmWVu3vtXhnwuAprL", "language": "en",
        "response_message": "Success", "merchant_reference": "TestByAPS22", "user_attempts_count": "1",
        "query_command": "CHECK_PAYMENT_LINK_STATUS", "currency": "SAR", "status": "12"
    }"#;

    #[test]
    fn answers_are_trusted_only_with_aps_signature() {
        let k = keys("response-phrase");
        let good = signed_by_aps(serde_json::from_str(PAID).unwrap(), "response-phrase");
        assert!(k.verify(good.clone()).is_ok());
        let mut upper = good.clone();
        upper["signature"] = json!(good["signature"].as_str().unwrap().to_ascii_uppercase());
        assert!(k.verify(upper).is_ok(), "hex in either case");
        let mut tampered = good.clone();
        tampered["amount"] = json!("100");
        assert!(k.verify(tampered).is_err());
        let as_documented: Value = serde_json::from_str(PAID).unwrap();
        assert!(k.verify(as_documented).is_err(), "signed with another phrase");
        let mut unsigned = good.clone();
        unsigned.as_object_mut().unwrap().remove("signature");
        assert!(k.verify(unsigned).is_err());
        assert!(keys("").verify(signed_by_aps(good, "")).is_err(), "no response phrase, no trust");
        let err = k.verify(json!({ "response_code": "00008", "response_message": "Signature mismatch" })).unwrap_err();
        assert!(err.starts_with("Amazon Payment Services answered 00008: Signature mismatch"), "{err}");
    }

    #[test]
    fn amounts_go_out_in_minor_units() {
        assert_eq!(minor_units("1250.00"), Some(125000));
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("7"), Some(700));
        for bad in ["1.005", "0", "0.00", "-1", "1,000.00", "", ".5", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        assert_eq!((aps_minor(&json!("200700")), aps_minor(&json!(125000))), (Some(200700), Some(125000)));
        for bad in [json!("0"), json!("-5"), json!("+5"), json!(""), json!(1.5), Value::Null] {
            assert_eq!(aps_minor(&bad), None, "{bad}");
        }
        assert_eq!(decimal(200700), "2007.00");
    }

    fn input() -> Value {
        json!({ "invoice_id": "0190f3a2-7b1c-7d4e-9a5b-3c2d1e0f9a8b", "number": "INV/2026/0007", "amount": "1250",
                "currency": "AED", "description": "Invoice INV/2026/0007",
                "buyer": { "name": "John Smith", "email": "customer@example.com" },
                "due_date": "2026-12-31", "today": "2026-12-11", "now": "2026-12-11T09:30:15.123456Z" })
    }

    #[test]
    fn the_link_carries_the_invoice() {
        assert_eq!(
            link_request(&input()).unwrap(),
            json!({ "service_command": "PAYMENT_LINK", "merchant_reference": "INV-2026-0007-20261211093015",
                    "amount": 125000, "currency": "AED", "language": "en", "customer_email": "customer@example.com",
                    "request_expiry_date": "2027-01-30T23:59:59+04:00", "notification_type": "NONE",
                    "link_command": "PURCHASE", "order_description": "Invoice INV/2026/0007", "customer_name": "John Smith" })
        );
        let mut arabic = input();
        arabic["buyer"]["name"] = json!("شركة الواحة");
        arabic["description"] = json!("فاتورة");
        let p = link_request(&arabic).unwrap();
        assert!(p.get("customer_name").is_none() && p.get("order_description").is_none());
        let mut no_email = input();
        no_email["buyer"] = Value::Null;
        assert!(link_request(&no_email).unwrap_err().contains("email"));
        let mut bad = input();
        bad["amount"] = json!("1.005");
        assert!(link_request(&bad).is_err());
        let mut no_clock = input();
        no_clock["now"] = Value::Null;
        assert!(link_request(&no_clock).is_err());
    }

    #[test]
    fn links_expire_after_the_due_date() {
        assert_eq!(expiry(Some("2026-12-31"), "2026-12-11").as_deref(), Some("2027-01-30T23:59:59+04:00"));
        assert_eq!(expiry(Some("2026-11-01"), "2026-12-11").as_deref(), Some("2027-01-10T23:59:59+04:00"), "overdue");
        assert_eq!(expiry(None, "2028-02-10").as_deref(), Some("2028-03-11T23:59:59+04:00"), "leap year");
        assert_eq!(add_days("2026-02-27", 2).as_deref(), Some("2026-03-01"));
        for bad in ["", "2026-13-01", "2026-02-30", "11/12/2026"] {
            assert_eq!(expiry(None, bad), None, "{bad}");
        }
    }

    #[test]
    fn each_link_has_its_own_reference() {
        let now = "2026-12-11T09:30:15Z";
        assert_eq!(merchant_reference(Some("INV/2026/7"), "x", now).as_deref(), Some("INV-2026-7-20261211093015"));
        let long = merchant_reference(Some(&"A".repeat(60)), "x", now).unwrap();
        assert!(long.len() == 40 && is_reference(&long), "{long}");
        let id = "0190f3a2-7b1c-7d4e-9a5b-3c2d1e0f9a8b";
        assert_eq!(
            merchant_reference(Some("٧/٢"), id, now).as_deref(),
            Some("0190f3a27b1c7d4e9a5b3c2d1-20261211093015")
        );
        assert_eq!(merchant_reference(None, "x", "2026-12-11"), None);
        for bad in ["", "a/b", "a b", "../x", &"a".repeat(41)] {
            assert!(!is_reference(bad), "{bad}");
        }
    }

    #[test]
    fn a_generated_link_gives_its_reference_and_page() {
        // "Create a payment link" answer of the APS docs.
        let a = json!({ "notification_type": "EMAIL", "amount": "125000", "response_code": "48000",
                        "request_expiry_date": "2025-07-22T15:36:55+03:00", "payment_link_id": "169996200023561145",
                        "payment_link": "https://sbcheckout.payfort.com/6b52c25dd5d244d6", "service_command": "PAYMENT_LINK",
                        "response_message": "Success", "merchant_reference": "merchantTest-10080", "currency": "AED",
                        "status": "48" });
        assert_eq!(
            created("merchantTest-10080", &a),
            Ok(("merchantTest-10080".into(), "https://sbcheckout.payfort.com/6b52c25dd5d244d6".into()))
        );
        assert!(created("other", &a).is_err());
        let mut failed = a.clone();
        (failed["status"], failed["response_code"], failed["response_message"]) =
            (json!("49"), json!("49013"), json!("Invalid currency."));
        assert_eq!(
            created("merchantTest-10080", &failed),
            Err("Amazon Payment Services answered 49013: Invalid currency.".into())
        );
        let mut plain = a;
        plain["payment_link"] = json!("http://sbcheckout.payfort.com/6b52c25dd5d244d6");
        assert!(created("merchantTest-10080", &plain).is_err());
    }

    #[test]
    fn only_a_paid_link_is_paid() {
        let paid: Value = serde_json::from_str(PAID).unwrap();
        assert_eq!(
            link_status("TestByAPS22", &paid).unwrap(),
            json!({ "status": "paid", "amount": "2007.00", "currency": "SAR", "reference": "TestByAPS22" })
        );
        for (link, status) in [("Open", "pending"), ("Closed", "cancelled"), ("Expired", "expired")] {
            let mut a = paid.clone();
            a["payment_link_status"] = json!(link);
            assert_eq!(
                link_status("TestByAPS22", &a).unwrap(),
                json!({ "status": status, "reference": "TestByAPS22" })
            );
        }
        assert!(link_status("TestByAPS23", &paid).is_err(), "another link's answer");
        let refused = json!({ "response_code": "00036", "response_message": "Order not found.", "status": "00" });
        assert_eq!(
            link_status("TestByAPS22", &refused),
            Err("Amazon Payment Services answered 00036: Order not found.".into())
        );
    }

    fn refund_input() -> Value {
        json!({ "reference": "INV-2026-0007-20261211093015", "amount": "250.00", "currency": "AED",
                "reason": "Return of 2 items (damaged) & more", "refund_id": "0190f3a2-7b1c-7d4e-9a5b-3c2d1e0f9a8b",
                "refund_reference": null })
    }

    #[test]
    fn a_refund_names_the_payment_and_our_refund_id() {
        assert_eq!(
            refund_request(&refund_input()).unwrap(),
            json!({ "command": "REFUND", "merchant_reference": "INV-2026-0007-20261211093015", "amount": 25000,
                    "currency": "AED", "language": "en", "maintenance_reference": "0190f3a2-7b1c-7d4e-9a5b-3c2d1e0f9a8b",
                    "order_description": "Return of 2 items damaged  more" })
        );
        for (key, bad) in [("reference", "a/b"), ("amount", "0"), ("currency", "aed"), ("refund_id", "x y")] {
            let mut i = refund_input();
            i[key] = json!(bad);
            assert!(refund_request(&i).is_err(), "{key}");
        }
        assert_eq!(
            refund_lookup("R1"),
            json!({ "query_command": "CHECK_STATUS", "maintenance_reference": "R1", "language": "en" })
        );
    }

    #[test]
    fn refund_statuses_map_to_fiscenvo() {
        // The "Refund" answer of the APS docs.
        let done = json!({ "command": "REFUND", "merchant_reference": "ORD-2024-001", "amount": 25000, "currency": "AED",
                           "fort_id": "149295435400084008", "maintenance_reference": "REF-2024-001",
                           "response_message": "Success", "response_code": "06000", "status": "06" });
        assert_eq!(
            refund_answer("06", "REF-2024-001", &done),
            Some(json!({ "status": "refunded", "refund_reference": "REF-2024-001" }))
        );
        let failed = json!({ "response_code": "07048", "response_message": "Operation amount exceeds captured amount.", "status": "07" });
        assert_eq!(
            refund_answer("07", "R", &failed),
            Some(
                json!({ "status": "failed", "message": "Amazon Payment Services answered 07048: Operation amount exceeds captured amount." })
            )
        );
        assert_eq!(refund_answer("19", "R", &done), Some(json!({ "status": "pending", "refund_reference": "R" })));
        assert_eq!(refund_answer("14", "R", &done), None, "not a refund's status: unknown");
    }

    #[test]
    fn a_refund_is_looked_up_before_it_is_sent_again() {
        // "Check Status" answer of the APS docs about a refund.
        let found = json!({ "query_command": "CHECK_STATUS", "response_code": "12000", "response_message": "Success",
                            "status": "12", "transaction_code": "06000", "transaction_status": "06",
                            "transaction_message": "Success", "refunded_amount": "100" });
        assert_eq!(looked_up("R", true, &found), Ok(Some(json!({ "status": "refunded", "refund_reference": "R" }))));
        let mut declined = found.clone();
        declined["transaction_status"] = json!("07");
        assert_eq!(looked_up("R", false, &declined).unwrap().unwrap()["status"], "failed");
        let missing = json!({ "response_code": "11036", "response_message": "Order not found.", "status": "11" });
        assert_eq!(looked_up("R", false, &missing), Ok(None), "never made: send it");
        assert!(looked_up("R", true, &missing).is_err(), "APS answered it before: never sent a second time");
        let unknown = json!({ "response_code": "00006", "response_message": "Technical problem.", "status": "00" });
        assert!(looked_up("R", false, &unknown).is_err(), "cannot tell: never sent again");
        let mut purchase = found;
        purchase["transaction_status"] = json!("14");
        assert!(looked_up("R", false, &purchase).is_err());
    }

    #[test]
    fn environments_have_no_default() {
        assert_eq!(environment(Some("live")), Ok("paymentservices.payfort.com"));
        assert_eq!(environment(Some("test")), Ok("sbpaymentservices.payfort.com"));
        assert!(environment(None).is_err(), "never live by accident");
        assert_eq!(description("  "), None);
        assert_eq!(refusal(&json!({})), "Amazon Payment Services gave no readable answer");
    }
}
