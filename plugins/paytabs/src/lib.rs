//! PayTabs card payments for invoices (docs/plugins/paytabs.md).
//!
//! `payment_create` creates a PayTabs invoice (`/payment/invoice/new`) without an expiry date: PayTabs
//! expires an invoice only when one was set, so its link stays payable until it is paid or cancelled.
//! `payment_status` reads the invoice status and, once it is paid, queries its transaction for the
//! amount, currency and time. Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

/// The UAE region's endpoint: a profile only authenticates on its own region's host.
const API: &str = "https://secure.paytabs.com";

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

/// The invoice request for `payment_create`'s input: one line for the amount due, in major units as
/// PayTabs' examples send them (`"cart_amount": 500.99`), and the payer as frozen on the invoice.
fn invoice_body(input: &Value, profile: u64) -> Result<Value, String> {
    let minor = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let amount = minor as f64 / 100.0; // exact to the cent: serde_json prints the shortest form, 1050.5
    let text = |v: &Value, max: usize| {
        v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect::<String>())
    };
    // `cart_id` may repeat (PayTabs' query by cart returns every transaction of it): a new link for the
    // same invoice keeps its number.
    let cart_id =
        text(&input["number"], 64).or_else(|| text(&input["invoice_id"], 64)).ok_or("The invoice has no number")?;
    let description = text(&input["description"], 128).unwrap_or_else(|| "Invoice".into());
    let mut body = json!({
        "profile_id": profile, "tran_type": "sale", "tran_class": "ecom", "cart_id": cart_id,
        "cart_description": description, "cart_currency": currency, "cart_amount": amount,
        "invoice": { "line_items": [{ "description": description, "unit_cost": amount, "quantity": 1 }] }
    });
    let mut customer = serde_json::Map::new();
    if let Some(name) = text(&input["buyer"]["name"], 100) {
        customer.insert("name".into(), json!(name));
    }
    if let Some(email) = text(&input["buyer"]["email"], 100).filter(|e| e.contains('@')) {
        customer.insert("email".into(), json!(email));
    }
    if !customer.is_empty() {
        body["customer_details"] = Value::Object(customer); // prefills the payment page
    }
    Ok(body)
}

/// The invoice id and link of a created invoice.
fn created(v: &Value) -> Option<(String, String)> {
    let id = match &v["invoice_id"] {
        Value::Number(n) => n.as_u64().map(|n| n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
    .filter(|id| is_number(id))?;
    let url = v["invoice_link"].as_str().filter(|u| u.starts_with("https://"))?;
    Some((id, url.to_string()))
}

fn is_number(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// The invoice status and, once paid, the transaction reference of an invoice status answer.
fn invoice_state(v: &Value) -> Result<(String, Option<String>), String> {
    let status = v["invoice_status"].as_str().ok_or("PayTabs returned no invoice status")?.to_ascii_lowercase();
    let tran =
        v["tran_ref"].as_str().filter(|t| (1..=40).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric()));
    Ok((status, tran.map(str::to_string)))
}

/// The `payment_status` answer for the query of a paid invoice's transaction: `paid` once it is
/// authorised (`response_status` "A") — a `sale` is captured with it.
fn transaction_status(t: &Value) -> Value {
    let reference = t["tran_ref"].clone();
    let result = &t["payment_result"];
    if result["response_status"] != "A" {
        let status = result["response_status"].as_str().unwrap_or("unknown").to_ascii_lowercase();
        return json!({ "status": format!("transaction_{status}"), "reference": reference });
    }
    json!({ "status": "paid", "amount": t["cart_amount"].as_str().and_then(minor_units).map(decimal),
            "currency": t["cart_currency"], "date": result["transaction_time"].as_str().and_then(uae_date),
            "reference": reference })
}

/// The date in the UAE (UTC+4) of a UTC timestamp: "2024-09-11T21:01:51Z" → "2024-09-12".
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

/// A refusal from PayTabs for people: its status and message, never the whole body.
fn api_error(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
    if why.is_empty() { format!("PayTabs answered {status}") } else { format!("PayTabs answered {status}: {why}") }
}

/// The profile id and server key from the plugin page.
fn account() -> Result<(u64, String), Error> {
    let id = fiscenvo::setting("profile_id")?.as_str().and_then(|s| s.trim().parse::<u64>().ok()).filter(|n| *n > 0);
    let id = id.ok_or_else(|| Error::msg("Set the PayTabs profile ID (digits only) on the plugin page"))?;
    let key = fiscenvo::secret("server_key")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok((id, key.ok_or_else(|| Error::msg("Set the PayTabs server key on the plugin page"))?))
}

fn call(key: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
    let headers = [("authorization", key), ("content-type", "application/json"), ("accept", "application/json")];
    let r = fiscenvo::http(method, &format!("{API}{path}"), &headers, body.map(Value::to_string).as_deref())?;
    if !(200..300).contains(&r.status) {
        return Err(Error::msg(api_error(r.status, &r.body)));
    }
    Ok(r.json()?)
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let (profile, key) = account()?;
    let body = invoice_body(&input, profile).map_err(Error::msg)?;
    let v = call(&key, "POST", "/payment/invoice/new", Some(&body))?;
    let (reference, url) = created(&v).ok_or_else(|| Error::msg("PayTabs returned no invoice link"))?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| is_number(r));
    let reference = reference.ok_or_else(|| Error::msg("Not a PayTabs invoice id"))?;
    let (profile, key) = account()?;
    let v = call(&key, "GET", &format!("/payment/invoice/{reference}/status"), None)?;
    let (status, tran) = invoice_state(&v).map_err(Error::msg)?;
    if status != "paid" {
        return Ok(Json(json!({ "status": status, "reference": reference })));
    }
    let Some(tran) = tran else {
        fiscenvo::log("warn", &format!("PayTabs invoice {reference} is paid but names no transaction"));
        return Ok(Json(json!({ "status": "paid", "reference": reference })));
    };
    let t = call(&key, "POST", "/payment/query", Some(&json!({ "profile_id": profile, "tran_ref": tran })))?;
    let answer = transaction_status(&t);
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("PayTabs transaction {tran} is paid but its amount or time is unreadable"));
    }
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Query via Transaction Reference" sample response of PayTabs' docs (trimmed; card as given there).
    const QUERY: &str = r#"{
        "tran_ref": "TST201670000XXXX", "tran_type": "Sale", "cart_id": "CART#10001",
        "cart_description": "Product/Service description", "cart_currency": "SAR", "cart_amount": "100",
        "payment_result": { "response_status": "A", "response_code": "036501", "response_message": "Authorised",
                            "acquirer_message": "00:Approved", "acquirer_rrn": "425509036501",
                            "transaction_time": "2024-09-11T09:01:51Z" },
        "payment_info": { "payment_method": "MasterCard", "card_type": "Credit", "card_scheme": "MasterCard",
                          "payment_description": "5500 00## #### 5559", "expiryMonth": 12, "expiryYear": 2026 },
        "serviceId": 2, "trace": "PMNT****.6760***.0006****"
    }"#;

    #[test]
    fn amounts_go_out_as_major_units() {
        assert_eq!(minor_units("1050.5"), Some(105050));
        assert_eq!(minor_units("950.000"), Some(95000));
        for bad in ["1.005", "0", "-1", "1,000.00", "", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
        for (amount, major) in [("1050.5", 1050.5), ("0.07", 0.07), ("100", 100.0), ("19.99", 19.99)] {
            let v = invoice_body(&json!({ "number": "X", "amount": amount, "currency": "AED" }), 1).unwrap();
            assert_eq!(v["cart_amount"].as_f64(), Some(major), "{amount}");
            assert_eq!(v["cart_amount"], v["invoice"]["line_items"][0]["unit_cost"]);
        }
        let cents = invoice_body(&json!({ "number": "X", "amount": "0.07", "currency": "AED" }), 1).unwrap();
        assert!(cents.to_string().contains("\"cart_amount\":0.07"), "{cents}");
    }

    #[test]
    fn the_invoice_request() {
        let input = json!({ "invoice_id": "0190", "number": "INV/2026/0007", "amount": "1050.50", "currency": "AED",
                            "description": "Invoice INV/2026/0007",
                            "buyer": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" } });
        assert_eq!(
            invoice_body(&input, 987654).unwrap(),
            json!({ "profile_id": 987654, "tran_type": "sale", "tran_class": "ecom", "cart_id": "INV/2026/0007",
                    "cart_description": "Invoice INV/2026/0007", "cart_currency": "AED", "cart_amount": 1050.5,
                    "invoice": { "line_items": [{ "description": "Invoice INV/2026/0007", "unit_cost": 1050.5, "quantity": 1 }] },
                    "customer_details": { "name": "Oasis Retail LLC", "email": "accounts@oasis.example" } })
        );
        let bare =
            invoice_body(&json!({ "number": "7", "amount": "10", "currency": "USD", "buyer": null }), 1).unwrap();
        assert!(bare.get("customer_details").is_none() && bare["cart_description"] == "Invoice", "{bare}");
        let long = invoice_body(&json!({ "number": "N".repeat(80), "amount": "1", "currency": "AED" }), 1).unwrap();
        assert_eq!(long["cart_id"].as_str().unwrap().len(), 64);
        assert!(invoice_body(&json!({ "number": "7", "amount": "1.001", "currency": "AED" }), 1).is_err());
        assert!(invoice_body(&json!({ "number": "7", "amount": "1", "currency": "aed" }), 1).is_err());
        assert!(invoice_body(&json!({ "amount": "1", "currency": "AED" }), 1).is_err());
    }

    #[test]
    fn a_created_invoice_gives_its_id_and_link() {
        // The Invoice Endpoint's sample response.
        let v = json!({ "invoice_id": 2072841,
                        "invoice_link": "https://secure.paytabs.com/payment/request/invoice/2072841/A8C678206DB76382A" });
        assert_eq!(
            created(&v),
            Some((
                "2072841".into(),
                "https://secure.paytabs.com/payment/request/invoice/2072841/A8C678206DB76382A".into()
            ))
        );
        assert_eq!(created(&json!({ "invoice_id": 1, "invoice_link": "http://secure.paytabs.com/x" })), None);
        assert_eq!(created(&json!({ "invoice_id": "../1", "invoice_link": "https://secure.paytabs.com/x" })), None);
        assert_eq!(created(&json!({ "code": 1, "message": "Authentication failed" })), None);
    }

    #[test]
    fn invoice_statuses() {
        // The status endpoint's samples: paid (with its transaction), pending, overdue, canceled, expired.
        let paid = json!({ "invoice_status": "paid", "tran_ref": "TST2104500076080", "tran_status": "A",
                           "tran_status_msg": "Authorised" });
        assert_eq!(invoice_state(&paid), Ok(("paid".into(), Some("TST2104500076080".into()))));
        for s in ["pending", "overdue", "canceled", "expired"] {
            assert_eq!(invoice_state(&json!({ "invoice_status": s })), Ok((s.into(), None)));
        }
        assert_eq!(invoice_state(&json!({ "invoice_status": "paid", "tran_ref": "a/b" })), Ok(("paid".into(), None)));
        assert!(invoice_state(&json!({ "code": 2, "message": "Invalid invoice" })).is_err());
    }

    #[test]
    fn only_an_authorised_transaction_is_paid() {
        let t: Value = serde_json::from_str(QUERY).unwrap();
        assert_eq!(
            transaction_status(&t),
            json!({ "status": "paid", "amount": "100.00", "currency": "SAR", "date": "2024-09-11", "reference": "TST201670000XXXX" })
        );
        for (code, status) in [("D", "transaction_d"), ("E", "transaction_e"), ("H", "transaction_h")] {
            let mut declined = t.clone();
            declined["payment_result"]["response_status"] = json!(code);
            assert_eq!(transaction_status(&declined)["status"], status);
        }
        let mut late = t;
        late["payment_result"]["transaction_time"] = json!("2024-09-11T20:30:00Z");
        assert_eq!(transaction_status(&late)["date"], "2024-09-12", "paid after midnight in Dubai");
    }

    #[test]
    fn dates_are_uae_dates() {
        assert_eq!(uae_date("2025-04-15T19:59:59Z").as_deref(), Some("2025-04-15"));
        assert_eq!(uae_date("2024-02-28T21:00:00Z").as_deref(), Some("2024-02-29"));
        assert_eq!(uae_date("2025-12-31T23:59:59Z").as_deref(), Some("2026-01-01"));
        for bad in ["2025-04-15", "2025-04-15T08:25:10+04:00", "2025-02-30T00:00:00Z", "x"] {
            assert_eq!(uae_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn errors_name_the_reason_only() {
        let body =
            r#"{"code":2,"message":"Invalid query. Only one of tranRef or cartId can be set.","trace":"PMNT0401"}"#;
        assert_eq!(
            api_error(400, body),
            "PayTabs answered 400: Invalid query. Only one of tranRef or cartId can be set."
        );
        assert_eq!(api_error(502, "<html>bad gateway</html>"), "PayTabs answered 502");
    }
}
