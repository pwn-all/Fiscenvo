//! Telr card payments for invoices (docs/plugins/telr.md).
//!
//! `payment_create` creates a Telr e-invoice through the remote interface (`invoice_create.xml`) without
//! a details section: Telr then sends no email and returns a payment link that stays payable until it is
//! paid. A hosted-payment-page order is "only valid for a short time" (Telr's docs), too short for a link
//! printed on an invoice. `payment_status` asks the order API's `check` method about that invoice
//! (`invoiceref`). Polling is the source of truth, so there is no webhook.
//!
//! The pure functions (request building, response parsing, status mapping) are split from the host
//! calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;

const API: &str = "https://secure.telr.com/gateway";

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

/// Telr's amount format: major units with two decimals, no grouping ("1050.50").
fn decimal(minor: u64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

/// Telr accepts only Basic Latin and Latin-1 to Latin Extended-B text: other characters are dropped.
fn latin(s: &str) -> String {
    s.chars().filter(|c| matches!(*c as u32, 0x09 | 0x0A | 0x0D | 0x20..=0x7E | 0xA0..=0x24F)).collect()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Forenames and surname for Telr's recipient: the last word is the surname.
fn split_name(name: &str) -> (String, String) {
    let name = latin(name);
    let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("Customer");
    match name.rsplit_once(' ') {
        Some((first, last)) => (first.trim().to_string(), last.to_string()),
        None => (name.to_string(), name.to_string()),
    }
}

/// The remote e-invoice request for `payment_create`'s input (Telr's "Remote creation of invoices"),
/// without `<details>` so that Telr only returns the link and emails nobody.
fn invoice_xml(input: &Value, store: u64, password: &str, test: bool) -> Result<String, String> {
    let amount = input["amount"].as_str().and_then(minor_units).ok_or("The amount due is not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let currency = currency.ok_or("The invoice has no currency")?;
    let (first, last) = split_name(input["buyer"]["name"].as_str().unwrap_or_default());
    let title = latin(input["description"].as_str().unwrap_or_default());
    let title = Some(title.trim()).filter(|t| !t.is_empty()).unwrap_or("Invoice");
    let email = match input["buyer"]["email"].as_str().filter(|e| e.contains('@')) {
        Some(e) => format!("<email>{}</email>", escape(&latin(e))),
        None => String::new(),
    };
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<invoice><store>{store}</store><password>{}</password>\
         <title>{}</title><testmode>{}</testmode><currency>{currency}</currency><amount>{}</amount>\
         <layout>1</layout><recipient><name><first>{}</first><last>{}</last></name>{email}</recipient></invoice>",
        escape(password),
        escape(title),
        u8::from(test),
        decimal(amount),
        escape(&first),
        escape(&last),
    ))
}

/// The text of the first `<name>` element of a small, flat XML answer.
fn tag(xml: &str, name: &str) -> Option<String> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let start = xml.find(&open)? + open.len();
    let len = xml[start..].find(&close)?;
    Some(unescape(xml[start..start + len].trim()))
}

/// The reference and payment link of a created e-invoice, or Telr's reason for refusing it.
fn created(xml: &str) -> Result<(String, String), String> {
    if tag(xml, "status").as_deref() != Some("OK") {
        let why: String = tag(xml, "message").unwrap_or_default().chars().take(200).collect();
        return Err(format!("Telr refused the invoice: {why}"));
    }
    let reference = tag(xml, "reference").filter(|r| (1..=100).contains(&r.len()));
    let reference = reference.ok_or("Telr returned no invoice reference")?;
    let url = tag(xml, "url").filter(|u| u.starts_with("https://")).ok_or("Telr returned no payment link")?;
    Ok((reference, url))
}

/// The `check` request of the order API for an e-invoice.
fn check_body(store: u64, auth_key: &str, reference: &str) -> String {
    json!({ "method": "check", "store": store, "authkey": auth_key, "invoiceref": reference }).to_string()
}

/// The `payment_status` answer for a `check` reply: `paid` once Telr's invoice status is 4 (Paid).
fn invoice_status(reference: &str, v: &Value) -> Result<Value, String> {
    if let Some(e) = v["error"]["message"].as_str() {
        let note = v["error"]["note"].as_str().map(|n| format!(" ({n})")).unwrap_or_default();
        return Err(format!("Telr: {e}{note}").chars().take(250).collect());
    }
    let inv = &v["invoice"];
    let code = &inv["status"]["code"];
    let code = code.as_i64().or_else(|| code.as_str()?.parse().ok()).ok_or("Telr returned no invoice status")?;
    if code != 4 {
        let status = match code {
            2 => "unpaid",
            6 => "cancelled",
            7 => "expired",
            _ => "pending",
        };
        return Ok(json!({ "status": status, "reference": reference }));
    }
    Ok(json!({ "status": "paid", "amount": inv["amount"].as_str().and_then(minor_units).map(decimal),
               "currency": inv["currency"], "date": inv["transaction"]["date"].as_str().and_then(telr_date),
               "reference": reference }))
}

/// "10 Feb 2025 16:17 GST" (Gulf Standard Time, the UAE's) → "2025-02-10".
fn telr_date(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let mut words = s.split_whitespace();
    let d: u32 = words.next()?.parse().ok()?;
    let month = words.next()?.to_ascii_lowercase();
    let m = MONTHS.iter().position(|x| *x == month)? + 1;
    let y: u32 = words.next()?.parse().ok()?;
    ((1..=31).contains(&d) && (2000..=9999).contains(&y)).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

/// A refund id as Fiscenvo sends it: a UUID.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The original sale of a paid e-invoice (`check` answer): its transaction reference, if the invoice is paid
/// in `currency`.
fn sale_ref(v: &Value, currency: &str) -> Result<String, String> {
    let inv = &v["invoice"];
    let code = &inv["status"]["code"];
    if code.as_i64().or_else(|| code.as_str()?.parse().ok()) != Some(4) {
        return Err("Telr does not show this invoice as paid".into());
    }
    if inv["currency"] != currency {
        return Err("The payment at Telr is in another currency".into());
    }
    let tran = inv["transaction"]["ref"].as_str().filter(|r| (1..=40).contains(&r.len()));
    let tran = tran.filter(|r| r.bytes().all(|b| b.is_ascii_alphanumeric()));
    tran.map(str::to_string).ok_or_else(|| "Telr names no transaction for this invoice".into())
}

/// The remote API's refund of `amount` (minor units) of the sale `tran` (Telr's "Request methods"), with
/// our refund id as the cart id so it can be found in Telr's administration.
fn refund_xml(store: u64, key: &str, test: bool, currency: &str, amount: u64, tran: &str, cart: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<remote><store>{store}</store><key>{}</key><tran>\
         <type>refund</type><class>ecom</class><cartid>{}</cartid><currency>{currency}</currency>\
         <amount>{}</amount><ref>{}</ref><test>{}</test></tran></remote>",
        escape(key),
        escape(cart),
        decimal(amount),
        escape(tran),
        u8::from(test),
    )
}

/// The `payment_refund` answer for the remote API's reply: status `A` is refunded (Telr's transaction
/// reference); any other status, or an error, is a refund Telr did not make. `None`: unreadable.
fn refund_reply(xml: &str) -> Option<fiscenvo::RefundAnswer> {
    let status = tag(xml, "status");
    if status.as_deref() == Some("A") {
        let tran = tag(xml, "tranref").filter(|t| !t.is_empty())?;
        return Some(fiscenvo::RefundAnswer {
            status: fiscenvo::RefundStatus::Refunded,
            refund_reference: Some(tran),
            message: None,
        });
    }
    if status.is_none() && tag(xml, "Error").is_none() {
        return None;
    }
    let why = tag(xml, "message").or_else(|| tag(xml, "Message")).or(status).unwrap_or_default();
    let why: String = format!("Telr refused the refund: {why}").chars().take(200).collect();
    Some(refund_note(fiscenvo::RefundStatus::Failed, why))
}

fn refund_note(status: fiscenvo::RefundStatus, message: impl Into<String>) -> fiscenvo::RefundAnswer {
    fiscenvo::RefundAnswer { status, refund_reference: None, message: Some(message.into()) }
}

/// The store id and test-mode switch from the plugin page.
fn store() -> Result<(u64, bool), Error> {
    let id = fiscenvo::setting("store_id")?.as_str().and_then(|s| s.trim().parse::<u64>().ok()).filter(|n| *n > 0);
    let id = id.ok_or_else(|| Error::msg("Set the Telr store ID (digits only) on the plugin page"))?;
    Ok((id, fiscenvo::setting("test_mode")?.as_bool().unwrap_or(false)))
}

fn secret(key: &str, label: &str) -> Result<String, Error> {
    let value = fiscenvo::secret(key)?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    value.ok_or_else(|| Error::msg(format!("Set the Telr {label} on the plugin page")))
}

#[plugin_fn]
pub fn payment_create(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let (store, test) = store()?;
    let password = secret("invoice_password", "remote invoice password")?;
    let xml = invoice_xml(&input, store, &password, test).map_err(Error::msg)?;
    let headers = [("content-type", "text/xml; charset=utf-8"), ("accept", "text/xml")];
    let r = fiscenvo::http("POST", &format!("{API}/invoice_create.xml"), &headers, Some(&xml))?;
    if r.status != 200 {
        return Err(Error::msg(format!("Telr answered {}", r.status)).into());
    }
    let (reference, url) = created(&r.body).map_err(Error::msg)?;
    Ok(Json(json!({ "reference": reference, "url": url })))
}

#[plugin_fn]
pub fn payment_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let reference = input["reference"].as_str().filter(|r| !r.is_empty());
    let reference = reference.ok_or_else(|| Error::msg("No Telr invoice reference"))?;
    let (store, _) = store()?;
    let key = secret("auth_key", "authentication key")?;
    let headers = [("content-type", "application/json"), ("accept", "application/json")];
    let r = fiscenvo::http("POST", &format!("{API}/order.json"), &headers, Some(&check_body(store, &key, reference)))?;
    if r.status != 200 {
        return Err(Error::msg(format!("Telr answered {}", r.status)).into());
    }
    let answer = invoice_status(reference, &r.json()?).map_err(Error::msg)?;
    if answer["status"] == "paid" && (answer["date"].is_null() || answer["amount"].is_null()) {
        fiscenvo::log("warn", &format!("Telr invoice {reference} is paid but its amount or date is unreadable"));
    }
    Ok(Json(answer))
}

/// Refunds `amount` of a paid e-invoice through Telr's remote API. Telr takes no idempotency key and has no
/// way to look a refund up, so a marker is stored before the request: asked again without Telr's reference
/// while the marker exists, the outcome is unknown and stays pending for a person to check at Telr.
#[plugin_fn]
pub fn payment_refund(Json(input): Json<fiscenvo::PaymentRefund>) -> FnResult<Json<fiscenvo::RefundAnswer>> {
    use fiscenvo::RefundStatus::{Failed, Pending, Refunded};
    if let Some(tran) = input.refund_reference {
        // Only an authorised refund gets a reference: Telr answers at once.
        return Ok(Json(fiscenvo::RefundAnswer { status: Refunded, refund_reference: Some(tran), message: None }));
    }
    let Some(amount) = minor_units(&input.amount).filter(|_| is_uuid(&input.refund_id)) else {
        return Ok(Json(refund_note(Failed, "Not a valid refund amount or id")));
    };
    let slot = format!("refund_{}", input.refund_id);
    if !fiscenvo::storage_get(&slot)?.is_null() {
        return Ok(Json(refund_note(
            Pending,
            format!(
                "Telr cannot be asked whether this refund went through: look for cart ID {} in Telr's administration",
                input.refund_id
            ),
        )));
    }
    let Ok(remote) = secret("remote_key", "remote API authentication key") else {
        return Ok(Json(refund_note(Failed, "Set the Telr remote API authentication key on the plugin page")));
    };
    let (store, test) = store()?;
    let key = secret("auth_key", "authentication key")?;
    let headers = [("content-type", "application/json"), ("accept", "application/json")];
    let body = check_body(store, &key, &input.reference);
    let r = fiscenvo::http("POST", &format!("{API}/order.json"), &headers, Some(&body))?;
    if r.status != 200 {
        return Err(Error::msg(format!("Telr answered {}", r.status)).into());
    }
    let tran = match sale_ref(&r.json()?, &input.currency) {
        Ok(t) => t,
        Err(why) => return Ok(Json(refund_note(Failed, why))),
    };
    // shortcut: markers are never pruned (about 50 bytes each of the 256 KiB storage), prune old ones when a
    // company nears the cap.
    fiscenvo::storage_set(&slot, json!(true))?;
    let xml = refund_xml(store, &remote, test, &input.currency, amount, &tran, &input.refund_id);
    let headers = [("content-type", "text/xml; charset=utf-8"), ("accept", "text/xml")];
    let r = fiscenvo::http("POST", &format!("{API}/remote.xml"), &headers, Some(&xml))?;
    match (r.status, refund_reply(&r.body)) {
        (200, Some(answer)) => Ok(Json(answer)),
        (400..=499, _) if !matches!(r.status, 409 | 429) => {
            Ok(Json(refund_note(Failed, format!("Telr answered {}", r.status))))
        }
        (status, _) => Err(Error::msg(format!("Telr answered {status} to the refund; it is checked again")).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The "Invoice Paid" answer of `check` in Telr's docs.
    const PAID: &str = r#"{
        "method": "check",
        "trace": "4001/2630537/67a9ee75",
        "invoice": {
            "ref": "1955/5041/031902", "id": 2031902, "amount": "1000.00", "currency": "AED",
            "description": "TEST INVOICE", "email to": "test@test.com",
            "status": { "code": 4, "text": "Paid" },
            "transaction": { "ref": "040035754014", "date": "10 Feb 2025 16:17 GST", "type": "sale", "class": "ECom",
                             "status": "A", "code": "078251", "message": "Authorised", "networktranid": "123456789012345" },
            "paymethod": "Card",
            "card": { "type": "Visa Credit", "last4": "1111", "country": "AE", "first6": "411111", "expiry": { "month": 12, "year": 2029 } },
            "customer": { "email": "test@test.com", "name": { "forenames": "Blake", "surname": "Cummings" }, "address": { "country": "AE" } }
        }
    }"#;

    const REF: &str = "1955/5041/031902";

    fn with_code(code: Value) -> Value {
        let mut v: Value = serde_json::from_str(PAID).unwrap();
        v["invoice"]["status"]["code"] = code;
        v
    }

    #[test]
    fn amounts_go_out_as_decimals() {
        assert_eq!(minor_units("1050.5").map(decimal).as_deref(), Some("1050.50"));
        assert_eq!(minor_units("950.000").map(decimal).as_deref(), Some("950.00"));
        assert_eq!(minor_units("0.05").map(decimal).as_deref(), Some("0.05"));
        for bad in ["1.005", "0", "-1", "1,000.00", "", "1e3"] {
            assert_eq!(minor_units(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_invoice_request_is_escaped_latin_xml() {
        let input = json!({ "number": "INV-7", "amount": "1050.5", "currency": "AED", "description": "Invoice INV-7",
                            "buyer": { "name": "Smith & Sons <Trading> LLC", "email": "accounts@smith.example" } });
        assert_eq!(
            invoice_xml(&input, 1955, "p<a&ss", true).unwrap(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<invoice><store>1955</store><password>p&lt;a&amp;ss</password>\
             <title>Invoice INV-7</title><testmode>1</testmode><currency>AED</currency><amount>1050.50</amount>\
             <layout>1</layout><recipient><name><first>Smith &amp; Sons &lt;Trading&gt;</first><last>LLC</last></name>\
             <email>accounts@smith.example</email></recipient></invoice>"
        );
        let arabic = json!({ "amount": "10", "currency": "AED", "description": "فاتورة INV-8", "buyer": { "name": "شركة الواحة" } });
        let xml = invoice_xml(&arabic, 1955, "k", false).unwrap();
        assert!(xml.contains("<testmode>0</testmode>"), "{xml}");
        assert!(xml.contains("<title>INV-8</title>"), "non-Latin text is dropped: {xml}");
        assert!(xml.contains("<first>Customer</first><last>Customer</last></name></recipient>"), "{xml}");
        assert!(invoice_xml(&json!({ "amount": "1.001", "currency": "AED" }), 1, "k", false).is_err());
        assert!(invoice_xml(&json!({ "amount": "1", "currency": "aed" }), 1, "k", false).is_err());
    }

    #[test]
    fn names_split_at_the_last_word() {
        assert_eq!(split_name("Blake  Cummings"), ("Blake".into(), "Cummings".into()));
        assert_eq!(split_name("Oasis"), ("Oasis".into(), "Oasis".into()));
        assert_eq!(split_name(""), ("Customer".into(), "Customer".into()));
    }

    #[test]
    fn a_created_invoice_gives_its_reference_and_link() {
        let ok = "<invoice>\n <status>OK</status>\n <reference>1955/5041/031902</reference>\n \
                  <url>https://secure.telr.com/gateway/invoice.html?s=1955&amp;i=031902</url>\n</invoice>";
        assert_eq!(
            created(ok),
            Ok(("1955/5041/031902".into(), "https://secure.telr.com/gateway/invoice.html?s=1955&i=031902".into()))
        );
        let refused = "<invoice><status>Error</status><message>Invalid password</message></invoice>";
        assert_eq!(created(refused), Err("Telr refused the invoice: Invalid password".into()));
        assert!(created("<invoice><status>OK</status><reference>R</reference><url>http://x</url></invoice>").is_err());
        assert!(created("<html>502</html>").is_err());
    }

    #[test]
    fn the_check_request() {
        let body: Value = serde_json::from_str(&check_body(1955, "k3y", REF)).unwrap();
        assert_eq!(body, json!({ "method": "check", "store": 1955, "authkey": "k3y", "invoiceref": REF }));
    }

    #[test]
    fn only_status_four_is_paid() {
        let paid: Value = serde_json::from_str(PAID).unwrap();
        assert_eq!(
            invoice_status(REF, &paid),
            Ok(
                json!({ "status": "paid", "amount": "1000.00", "currency": "AED", "date": "2025-02-10", "reference": REF })
            )
        );
        assert_eq!(invoice_status(REF, &with_code(json!("4"))).unwrap()["status"], "paid");
        for (code, status) in [(2, "unpaid"), (6, "cancelled"), (7, "expired"), (1, "pending")] {
            assert_eq!(invoice_status(REF, &with_code(json!(code))), Ok(json!({ "status": status, "reference": REF })));
        }
        let error = json!({ "method": "check", "error": { "message": "E01:Invalid request", "note": "Invalid order reference" } });
        assert_eq!(invoice_status(REF, &error), Err("Telr: E01:Invalid request (Invalid order reference)".into()));
        assert!(invoice_status(REF, &json!({})).is_err());
    }

    #[test]
    fn telr_dates_are_already_uae_dates() {
        assert_eq!(telr_date("10 Feb 2025 16:17 GST").as_deref(), Some("2025-02-10"));
        assert_eq!(telr_date("1 DEC 2026 23:59 GST").as_deref(), Some("2026-12-01"));
        for bad in ["", "Feb 10 2025", "32 Feb 2025", "10 Fbr 2025", "2025-02-10"] {
            assert_eq!(telr_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_refund_goes_against_the_invoices_sale() {
        let paid: Value = serde_json::from_str(PAID).unwrap();
        assert_eq!(sale_ref(&paid, "AED"), Ok("040035754014".into()));
        assert_eq!(sale_ref(&paid, "USD"), Err("The payment at Telr is in another currency".into()));
        assert!(sale_ref(&with_code(json!(2)), "AED").is_err(), "not paid");
        let mut odd = paid;
        odd["invoice"]["transaction"]["ref"] = json!("04003575<4014");
        assert!(sale_ref(&odd, "AED").is_err());
    }

    #[test]
    fn the_refund_request_is_the_documented_xml() {
        // Telr's "Request methods" refund example, with our refund id as the cart id.
        assert_eq!(
            refund_xml(1, "mykey1234", false, "USD", 3470, "010321000864", "0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6b"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<remote><store>1</store><key>mykey1234</key><tran>\
             <type>refund</type><class>ecom</class><cartid>0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6b</cartid>\
             <currency>USD</currency><amount>34.70</amount><ref>010321000864</ref><test>0</test></tran></remote>"
        );
        assert!(refund_xml(1, "k<&", true, "AED", 5, "1", "x").contains("<key>k&lt;&amp;</key>"));
        assert!(
            refund_xml(1, "k", true, "AED", 5, "1", "x").contains("<amount>0.05</amount><ref>1</ref><test>1</test>")
        );
    }

    #[test]
    fn refund_replies() {
        use fiscenvo::RefundStatus::*;
        // The remote API's sample response (trimmed).
        let ok = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<remote><auth><status>A</status><code>213807</code>\
                  <message>Authorised</message><tranref>042525252525</tranref><cartid>abc123</cartid></auth></remote>";
        let a = refund_reply(ok).unwrap();
        assert_eq!((a.status, a.refund_reference.as_deref(), a.message), (Refunded, Some("042525252525"), None));
        let declined = ok.replace("<status>A</status>", "<status>D</status>").replace("Authorised", "Not permitted");
        let d = refund_reply(&declined).unwrap();
        assert_eq!(
            (d.status, d.refund_reference, d.message.as_deref()),
            (Failed, None, Some("Telr refused the refund: Not permitted"))
        );
        // The documented decline format.
        let error = "<Response><Method>MPGS_RequestAuth</Method><Error><Message>DECLINED</Message><Code>05</Code>\
                     <Note>Do not honour</Note></Error></Response>";
        assert_eq!(refund_reply(error).unwrap().message.as_deref(), Some("Telr refused the refund: DECLINED"));
        assert_eq!(refund_reply("<remote><auth><status>E</status></auth></remote>").unwrap().status, Failed);
        assert!(refund_reply("<html>502</html>").is_none(), "unknown: asked again");
        assert!(
            refund_reply("<remote><auth><status>A</status></auth></remote>").is_none(),
            "authorised without a reference"
        );
    }

    #[test]
    fn refund_ids_are_uuids() {
        assert!(is_uuid("0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6b"));
        for bad in ["", "0193b6a4", "0193b6a4-7c1e-7d2a-9f00-1c2d3e4f5a6g", "0193b6a4x7c1e-7d2a-9f00-1c2d3e4f5a6b"] {
            assert!(!is_uuid(bad), "{bad}");
        }
    }
}
