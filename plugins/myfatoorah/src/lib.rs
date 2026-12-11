//! MyFatoorah payment links for invoices (docs/plugins/myfatoorah.md).
//!
//! `payment_create` creates a MyFatoorah invoice (`POST /v3/payments`, `NotificationOption: LINK`: MyFatoorah
//! sends nothing and only returns the link) for the amount due; the link stays payable until the expiry set
//! in the MyFatoorah account profile. `payment_status` reads the invoice back (`GET /v3/invoices/{id}`).
//! Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// API host of the `environment` setting (MyFatoorah's "API Key" page: test, and the UAE's live API).
// shortcut: UAE accounts only (api-ae), add the other countries' hosts when a company outside the UAE asks.
fn api_host(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("api-ae.myfatoorah.com"),
        Some("test") => Ok("apitest.myfatoorah.com"),
        _ => Err("Choose the MyFatoorah environment (test or live) on the plugin page".into()),
    }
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

/// A MyFatoorah amount, a number or a decimal string ("10", "19.77"), in minor units.
fn amount_of(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => minor_units(&n.to_string()),
        Value::String(s) => minor_units(s),
        _ => None,
    }
}

/// The payment request for `payment_create`'s input. MyFatoorah takes the amount as a decimal number in
/// major units, in `Order.Currency`.
fn payment_body(input: &Value) -> Result<Value, String> {
    let minor = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    // A JSON number is exact up to 15 significant digits.
    if minor >= 1_000_000_000_000_000 {
        return Err("The amount due is too large".into());
    }
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let mut order = json!({ "Amount": minor as f64 / 100.0, "Currency": currency });
    let mut customer = json!({});
    if let Some(n) = input["number"].as_str().filter(|n| !n.is_empty()) {
        order["ExternalIdentifier"] = json!(n);
        customer["Reference"] = json!(n);
    }
    if let Some(name) = input["buyer"]["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
        customer["Name"] = json!(name);
    }
    if let Some(e) = input["buyer"]["email"].as_str().filter(|e| e.contains('@')) {
        customer["Email"] = json!(e);
    }
    Ok(json!({ "Order": order, "Customer": customer, "NotificationOption": "LINK", "OperationType": "PAY" }))
}

/// `IsSuccess` is a boolean in MyFatoorah's examples and a string in its schema.
fn succeeded(v: &Value) -> bool {
    v["IsSuccess"] == true || v["IsSuccess"] == "true"
}

/// MyFatoorah's invoice ids are digits; a number or a string.
fn invoice_id(v: &Value) -> Option<String> {
    let id = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    is_invoice_id(&id).then_some(id)
}

fn is_invoice_id(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// A refusal from MyFatoorah for people: its message and first validation error, never the whole body.
fn api_error(status: u16, v: &Value) -> String {
    let message = v["Message"].as_str().unwrap_or_default();
    let field = v["ValidationErrors"][0]["Error"].as_str().unwrap_or_default();
    let why: String = [message, field].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(": ");
    let why: String = why.chars().take(200).collect();
    if why.is_empty() {
        format!("MyFatoorah answered {status}")
    } else {
        format!("MyFatoorah answered {status}: {why}")
    }
}

/// The invoice id and payment link of a created payment.
fn created(status: u16, v: &Value) -> Result<(String, String), String> {
    if !(200..300).contains(&status) || !succeeded(v) {
        return Err(api_error(status, v));
    }
    let id = invoice_id(&v["Data"]["InvoiceId"]).ok_or("MyFatoorah returned no invoice id")?;
    let url = v["Data"]["PaymentURL"].as_str().filter(|u| u.starts_with("https://"));
    Ok((id, url.ok_or("MyFatoorah returned no payment link")?.to_string()))
}

/// The `payment_status` answer for `GET /v3/invoices/{id}`: `paid` once the invoice is `PAID` (it has a
/// successful transaction), in the currency shown to the customer, which is the invoice's.
fn invoice_status(reference: &str, status: u16, v: &Value) -> Result<Value, String> {
    if !succeeded(v) {
        // MyFatoorah's answer for an invoice nobody has tried to pay yet.
        if v["Message"].as_str().is_some_and(|m| m.starts_with("No invoices match")) {
            return Ok(json!({ "status": "pending", "reference": reference }));
        }
        return Err(api_error(status, v));
    }
    let data = &v["Data"];
    let state = data["Invoice"]["Status"].as_str().unwrap_or("pending").to_ascii_lowercase();
    if state != "paid" {
        return Ok(json!({ "status": state, "reference": reference }));
    }
    let transactions = data["Transactions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let paid_at = transactions.iter().find(|t| t["Status"] == "SUCCESS").and_then(|t| t["TransactionDate"].as_str());
    let amount = &data["Amount"];
    Ok(json!({ "status": "paid", "amount": amount_of(&amount["ValueInDisplayCurrency"]).map(decimal),
               "currency": amount["DisplayCurrency"], "date": paid_at.and_then(uae_date), "reference": reference }))
}

/// The date in the UAE (UTC+4) of a MyFatoorah UTC timestamp: "2026-10-29T20:37:06.153Z" → "2026-10-30".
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

/// A call to MyFatoorah's API with the token of the chosen environment: the status and the JSON answer
/// (refusals are JSON too).
fn call(method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), Error> {
    let host = api_host(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
    let token = fiscenvo::secret("api_token")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let token = token.ok_or_else(|| Error::msg("Set the MyFatoorah API token on the plugin page"))?;
    let auth = format!("Bearer {token}");
    let headers =
        [("authorization", auth.as_str()), ("content-type", "application/json"), ("accept", "application/json")];
    let body = body.map(Value::to_string);
    let r = fiscenvo::http(method, &format!("https://{host}{path}"), &headers, body.as_deref())?;
    let v = serde_json::from_str(&r.body).map_err(|_| Error::msg(format!("MyFatoorah answered {}", r.status)))?;
    Ok((r.status, v))
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let body = payment_body(&input).map_err(Error::msg)?;
    let (status, v) = call("POST", "/v3/payments", Some(&body))?;
    let (reference, url) = created(status, &v).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_invoice_id(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a MyFatoorah invoice id"))?;
    let (status, v) = call("GET", &format!("/v3/invoices/{reference}"), None)?;
    let answer = invoice_status(reference, status, &v).map_err(Error::msg)?;
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("MyFatoorah invoice {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Create Payment" response of the Invoicing guide in MyFatoorah's docs.
    const CREATED: &str = r#"{
        "IsSuccess": true, "Message": "", "ValidationErrors": null,
        "Data": { "InvoiceId": "6323179", "PaymentId": null,
                  "PaymentURL": "https://demo.MyFatoorah.com/KWT/ie/01072632317941-057d0668",
                  "PaymentCompleted": false, "TransactionDetails": null }
    }"#;

    /// "Get Invoice by InvoiceId" response from MyFatoorah's docs (trimmed; card details as given there).
    const PAID: &str = r#"{
        "IsSuccess": true, "Message": "Invoice Retrieved Successfully", "ValidationErrors": null,
        "Data": {
            "Invoice": { "Id": "7323779", "Status": "PAID", "Reference": "2026008308",
                         "CreationDate": "2026-10-29T19:57:12.2770000Z", "ExpirationDate": "2027-03-28T19:57:12.2770000Z",
                         "ExternalIdentifier": null, "UserDefinedField": "", "MetaData": null },
            "Transactions": [{
                "Id": "164065", "Status": "SUCCESS", "PaymentMethod": "VISA/MASTER", "PaymentId": "07077323779392272574",
                "TransactionDate": "2026-10-29T19:57:14.5570000Z",
                "Error": { "Code": "", "Message": "", "ResponseCode": "00", "MerchantAdviceCode": "" },
                "Card": { "NameOnCard": "JOHN DOE", "Number": "222300xxxxxx0007", "Brand": "Mastercard" }
            }],
            "Customer": { "Name": "Anonymous", "Mobile": "+965", "Email": "" },
            "Amount": { "BaseCurrency": "KWD", "ValueInBaseCurrency": "10", "ServiceCharge": "0.1", "ServiceChargeVAT": "0.015",
                        "ReceivableAmount": "9.885", "DisplayCurrency": "KWD", "ValueInDisplayCurrency": "10",
                        "PayCurrency": "KWD", "ValueInPayCurrency": "10" },
            "Suppliers": []
        }
    }"#;

    const REF: &str = "7323779";

    #[test]
    fn the_request_carries_the_invoice() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.5", "currency": "AED",
                            "description": "Invoice INV/2026/0007",
                            "buyer": { "name": " Oasis Retail LLC ", "email": "accounts@oasis.example" } });
        let body = payment_body(&input).unwrap();
        assert_eq!(
            body,
            json!({ "Order": { "Amount": 1050.5, "Currency": "AED", "ExternalIdentifier": "INV/2026/0007" },
                    "Customer": { "Reference": "INV/2026/0007", "Name": "Oasis Retail LLC", "Email": "accounts@oasis.example" },
                    "NotificationOption": "LINK", "OperationType": "PAY" })
        );
        assert!(body.to_string().contains(r#""Amount":1050.5,"#), "{body}");
        let bare = payment_body(&json!({ "amount": "20", "currency": "AED", "buyer": null })).unwrap();
        assert_eq!(
            bare,
            json!({ "Order": { "Amount": 20.0, "Currency": "AED" }, "Customer": {}, "NotificationOption": "LINK",
                    "OperationType": "PAY" })
        );
        for bad in ["1.005", "0", "-1", "1,000.00", "", "1e3", "10000000000000"] {
            assert!(payment_body(&json!({ "amount": bad, "currency": "AED" })).is_err(), "{bad}");
        }
        assert!(payment_body(&json!({ "amount": "10" })).is_err());
        assert_eq!(
            payment_body(&json!({ "amount": "9999999999999.99", "currency": "AED" })).unwrap()["Order"]["Amount"]
                .to_string(),
            "9999999999999.99"
        );
    }

    #[test]
    fn environments() {
        assert_eq!(api_host(Some("live")), Ok("api-ae.myfatoorah.com"));
        assert_eq!(api_host(Some("test")), Ok("apitest.myfatoorah.com"));
        assert!(api_host(None).is_err(), "never live by accident");
        assert!(api_host(Some("sandbox")).is_err());
    }

    #[test]
    fn a_created_payment_gives_its_invoice_and_link() {
        let v: Value = serde_json::from_str(CREATED).unwrap();
        assert_eq!(
            created(200, &v),
            Ok(("6323179".into(), "https://demo.MyFatoorah.com/KWT/ie/01072632317941-057d0668".into()))
        );
        let mut number = v.clone();
        number["Data"]["InvoiceId"] = json!(6323179);
        number["IsSuccess"] = json!("true");
        assert_eq!(created(201, &number).unwrap().0, "6323179");
        let mut plain = v.clone();
        plain["Data"]["PaymentURL"] = json!("http://demo.myfatoorah.com/KWT/ie/1");
        assert!(created(200, &plain).is_err());
        let mut odd = v;
        odd["Data"]["InvoiceId"] = json!("../1");
        assert!(created(200, &odd).is_err());
        let refused = json!({ "IsSuccess": false, "Message": "Invalid data",
                              "ValidationErrors": [{ "Name": "Order.Amount", "Error": "The payment amount must be greater than 0." }] });
        assert_eq!(
            created(400, &refused),
            Err("MyFatoorah answered 400: Invalid data: The payment amount must be greater than 0.".into())
        );
        assert_eq!(created(401, &json!({})), Err("MyFatoorah answered 401".into()));
    }

    #[test]
    fn only_a_paid_invoice_is_paid() {
        let v: Value = serde_json::from_str(PAID).unwrap();
        assert_eq!(
            invoice_status(REF, 200, &v),
            Ok(
                json!({ "status": "paid", "amount": "10.00", "currency": "KWD", "date": "2026-10-29", "reference": REF })
            )
        );
        // Paid after 20:00 UTC is the next day in Dubai; the display currency is the invoice's.
        let mut late = v.clone();
        late["Data"]["Transactions"][0]["TransactionDate"] = json!("2026-10-29T20:38:01.4200000Z");
        late["Data"]["Amount"]["DisplayCurrency"] = json!("AED");
        late["Data"]["Amount"]["ValueInDisplayCurrency"] = json!("1050.5");
        assert_eq!(
            invoice_status(REF, 200, &late),
            Ok(
                json!({ "status": "paid", "amount": "1050.50", "currency": "AED", "date": "2026-10-30", "reference": REF })
            )
        );
        // A failed try, then a successful one.
        let mut retried = v.clone();
        let mut failed = retried["Data"]["Transactions"][0].clone();
        failed["Status"] = json!("FAILED");
        failed["TransactionDate"] = json!("2026-10-01T08:00:00.000Z");
        retried["Data"]["Transactions"].as_array_mut().unwrap().insert(0, failed);
        assert_eq!(invoice_status(REF, 200, &retried).unwrap()["date"], "2026-10-29");
        for state in ["PENDING", "CANCELED", "EXPIRED"] {
            let mut open = v.clone();
            open["Data"]["Invoice"]["Status"] = json!(state);
            assert_eq!(
                invoice_status(REF, 200, &open),
                Ok(json!({ "status": state.to_ascii_lowercase(), "reference": REF }))
            );
        }
        let untried = json!({ "IsSuccess": false, "Message": "No invoices match this InvoiceId", "ValidationErrors": null, "Data": null });
        assert_eq!(invoice_status(REF, 400, &untried), Ok(json!({ "status": "pending", "reference": REF })));
        let denied = json!({ "IsSuccess": false, "Message": "The token does not have the required permissions!" });
        assert_eq!(
            invoice_status(REF, 401, &denied),
            Err("MyFatoorah answered 401: The token does not have the required permissions!".into())
        );
    }

    #[test]
    fn invoice_ids_are_digits() {
        assert!(is_invoice_id(REF));
        for bad in ["", "12a", "../1", "1 2", "-1", &"1".repeat(21)] {
            assert!(!is_invoice_id(bad), "{bad}");
        }
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2026-10-29T19:59:59.9999999Z").as_deref(), Some("2026-10-29"));
        assert_eq!(uae_date("2026-10-29T20:00:00Z").as_deref(), Some("2026-10-30"));
        assert_eq!(uae_date("2028-02-28T21:00:00.5Z").as_deref(), Some("2028-02-29"));
        assert_eq!(uae_date("2026-12-31T23:59:59Z").as_deref(), Some("2027-01-01"));
        for bad in ["2026-10-29", "2026-10-29T19:57:14+04:00", "2026-13-01T00:00:00Z", "2026-02-30T00:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }
}
