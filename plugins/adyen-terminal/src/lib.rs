//! Adyen card terminals at the till through the cloud Terminal API (docs/plugins/adyen-terminal.md).
//!
//! A sale goes to the terminal's `/async` endpoint and answers `pending` at once; the till then polls,
//! and each poll is a `TransactionStatusRequest` on the `/sync` endpoint. A sync payment would hold the
//! connection until the shopper finishes (up to 150 seconds), far beyond a plugin's 15-second requests.
//! Cancelling is an `AbortRequest`, refunding a referenced `ReversalRequest` (sync: no shopper input).
//!
//! The pure functions (request building, response parsing, status mapping, ids) are split from the
//! host calls so `cargo test` checks them without the host.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

type Error = extism_pdk::Error;
/// A `POITransactionID`: `tenderReference.pspReference` and its time stamp.
type Poi = (String, String);
/// A transaction answer (without its id) and, once approved, its `POITransactionID`.
type Found = (Value, Option<Poi>);

/// Our `SaleID`: the system that sends the requests.
const SALE_ID: &str = "Fiscenvo";
/// Adyen times a payment out after 150 seconds: a transaction the terminal still does not know this
/// long after we sent it never started.
const STARTED_WITHIN_MS: i64 = 180_000;

/// The Cloud Device API host of the `environment` setting. UAE terminals belong to Adyen's EU region,
/// whose live host has no region suffix.
fn environment(name: Option<&str>) -> Result<&'static str, String> {
    match name {
        Some("live") => Ok("device-api-live.adyen.com"),
        Some("test") => Ok("device-api-test.adyen.com"),
        _ => Err("Choose the Adyen environment (test or live) on the plugin page".into()),
    }
}

/// A terminal id (`POIID`, `[model]-[serial]`, or a Mobile SDK installation id) or a merchant account:
/// safe in a URL path.
fn is_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The `terminals` setting: `POIID` or `POIID=name`, separated by commas or new lines.
fn terminals(setting: &str) -> Vec<Value> {
    setting
        .split([',', '\n'])
        .filter_map(|entry| {
            let (id, name) = entry.split_once('=').unwrap_or((entry, ""));
            let (id, name) = (id.trim(), name.trim());
            is_id(id).then(|| json!({ "id": id, "name": if name.is_empty() { id } else { name } }))
        })
        .collect()
}

/// The host's time (`2026-12-11T09:30:00.123456789Z`): milliseconds since 1970, and the time stamp in
/// the form of Adyen's examples (`2026-12-11T09:30:00.123Z`).
fn parse_now(t: &str) -> Option<(i64, String)> {
    let b = t.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let frac = t.get(19..)?.strip_suffix('Z')?;
    let frac = if frac.is_empty() { "" } else { frac.strip_prefix('.').filter(|f| !f.is_empty())? };
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !frac.bytes().all(|c| c.is_ascii_digit()) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 {
        return None;
    }
    let ms: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    // Days since 1970 of a civil date (Howard Hinnant's `days_from_civil`).
    let (y, m) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some((((days * 24 + h) * 60 + mi) * 60_000 + s * 1000 + ms, format!("{}.{ms:03}Z", &t[..19])))
}

/// The host's decimal amount ("105.00") as the JSON number Adyen takes in major units (`105.0`).
fn amount(s: &str) -> Option<Value> {
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || !digits(frac) || frac.trim_end_matches('0').len() > 2 {
        return None;
    }
    let v: Value = serde_json::from_str(&format!("{int}.{frac:0<1}")).ok()?;
    v.as_f64().is_some_and(|f| f > 0.0).then_some(v)
}

const B36: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

fn base36(mut n: u64, len: usize) -> String {
    let mut out = vec![b'0'; len];
    for c in out.iter_mut().rev() {
        *c = B36[(n % 36) as usize];
        n /= 36;
    }
    String::from_utf8(out).expect("ascii")
}

/// FNV-1a: stable across builds, unlike `DefaultHasher`.
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// The `ServiceID` (1 to 10 letters and digits, unique per terminal for 48 hours) of a payment or a
/// refund: from our unique reference, so the same reference finds the same transaction again.
fn service_for(kind: &str, reference: &str) -> String {
    base36(fnv(&format!("{kind}{reference}")) % 36u64.pow(10), 10)
}

/// The `ServiceID` of a status or abort request sent at `ms`: the time (to the millisecond, repeating
/// after 89 years) and two characters of what it is about, so two requests at one instant differ.
fn service_at(ms: i64, about: &str) -> String {
    base36(ms.unsigned_abs() % 36u64.pow(8), 8) + &base36(fnv(about) % 1296, 2)
}

fn is_service_id(s: &str) -> bool {
    (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Our transaction id: `P` (payment) or `R` (refund), its `ServiceID`, when we sent it (ms since 1970)
/// and, once approved, its `POITransactionID` (`tenderReference.pspReference` and time stamp) that a
/// refund names: Adyen names a payment only when it ends, so the approved answer carries a longer id.
#[derive(Debug, Clone, PartialEq)]
struct TxId {
    refund: bool,
    service: String,
    sent: i64,
    poi: Option<Poi>,
}

impl TxId {
    fn parse(s: &str) -> Option<TxId> {
        let p: Vec<&str> = s.split('~').collect();
        let refund = match p.first() {
            Some(&"P") => false,
            Some(&"R") => true,
            _ => return None,
        };
        let poi = match p.len() {
            3 => None,
            5 if !p[3].is_empty() && !p[4].is_empty() => Some((p[3].to_string(), p[4].to_string())),
            _ => return None,
        };
        let service = p[1].to_string();
        is_service_id(&service).then_some(TxId { refund, service, sent: p[2].parse().ok()?, poi })
    }
}

impl std::fmt::Display for TxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}~{}~{}", if self.refund { "R" } else { "P" }, self.service, self.sent)?;
        match &self.poi {
            Some((id, at)) => write!(f, "~{id}~{at}"),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Requests (nexo SaleToPOIRequest, protocol 3.0)
// ---------------------------------------------------------------------------

fn request(category: &str, service: &str, poiid: &str, name: &str, body: Value) -> Value {
    json!({ "SaleToPOIRequest": {
        "MessageHeader": { "ProtocolVersion": "3.0", "MessageClass": "Service", "MessageCategory": category,
                           "MessageType": "Request", "SaleID": SALE_ID, "ServiceID": service, "POIID": poiid },
        name: body,
    } })
}

fn payment_request(poiid: &str, service: &str, reference: &str, stamp: &str, amount: &Value, currency: &str) -> Value {
    let body = json!({
        "SaleData": { "SaleTransactionID": { "TransactionID": reference, "TimeStamp": stamp } },
        "PaymentTransaction": { "AmountsReq": { "Currency": currency, "RequestedAmount": amount } },
    });
    request("Payment", service, poiid, "PaymentRequest", body)
}

fn status_request(poiid: &str, service: &str, of: &TxId) -> Value {
    let category = if of.refund { "Reversal" } else { "Payment" };
    let body =
        json!({ "MessageReference": { "MessageCategory": category, "SaleID": SALE_ID, "ServiceID": of.service } });
    request("TransactionStatus", service, poiid, "TransactionStatusRequest", body)
}

fn abort_request(poiid: &str, service: &str, of: &TxId) -> Value {
    let body = json!({ "AbortReason": "MerchantAbort",
                       "MessageReference": { "MessageCategory": "Payment", "SaleID": SALE_ID, "ServiceID": of.service } });
    request("Abort", service, poiid, "AbortRequest", body)
}

/// A referenced refund of an approved payment. The amount and currency are always sent: Adyen takes
/// a partial refund only with both (`currency=` in `SaleToAcquirerData`) and a full one either way.
fn reversal_request(
    poiid: &str,
    service: &str,
    poi: &Poi,
    reference: &str,
    stamp: &str,
    amount: &Value,
    currency: &str,
) -> Value {
    let body = json!({
        "OriginalPOITransaction": { "POITransactionID": { "TransactionID": poi.0, "TimeStamp": poi.1 } },
        "ReversalReason": "MerchantCancel",
        "ReversedAmount": amount,
        "SaleData": { "SaleTransactionID": { "TransactionID": reference, "TimeStamp": stamp },
                      "SaleToAcquirerData": format!("currency={currency}") },
    });
    request("Reversal", service, poiid, "ReversalRequest", body)
}

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = || std::str::from_utf8(b.get(i + 1..i + 3)?).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if hex().is_some() => {
                out.extend(hex());
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A value of `AdditionalResponse` in its default form (`key=value&…`, URL-encoded).
fn additional(s: &str, key: &str) -> Option<String> {
    s.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| percent_decode(v))
}

/// Brand and last four digits only: `MC •••• 1111` from `"MaskedPan": "411111 **** 1111"`.
fn card(data: &Value, extra: &str) -> Option<String> {
    let brand: String = data["PaymentBrand"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(20)
        .collect();
    let digits: String = data["MaskedPan"].as_str().unwrap_or_default().chars().rev().take(4).collect();
    let last4: Option<String> = Some(digits.chars().rev().collect::<String>())
        .filter(|d: &String| d.len() == 4 && d.bytes().all(|b| b.is_ascii_digit()))
        .or_else(|| additional(extra, "cardSummary").filter(|d| d.len() == 4 && d.bytes().all(|b| b.is_ascii_digit())));
    match (brand.to_ascii_uppercase(), last4) {
        (b, Some(l)) if b.is_empty() => Some(format!("•••• {l}")),
        (b, Some(l)) => Some(format!("{b} •••• {l}")),
        (b, None) => (!b.is_empty()).then_some(b),
    }
}

/// A JSON number in major units as a decimal string (`79` → "79", `10.99` → "10.99").
fn decimal(v: &Value) -> Option<String> {
    v.as_f64().filter(|f| *f > 0.0).map(|_| v.to_string())
}

/// A `PaymentResponse` or `ReversalResponse` as a transaction answer (without its id), and the
/// `POITransactionID` of an approved one. Every documented `ErrorCondition` maps to a status.
fn answer(r: &Value) -> Found {
    let resp = &r["Response"];
    let extra = resp["AdditionalResponse"].as_str().unwrap_or_default();
    let condition = resp["ErrorCondition"].as_str();
    let status = match (resp["Result"].as_str(), condition) {
        // A partial approval (never asked for) charged less: the till sees the amount.
        (Some("Success" | "Partial"), _) => "approved",
        (_, Some("InProgress")) => "pending",
        (_, Some("Aborted" | "Cancel")) => "cancelled",
        (_, Some("Refusal" | "WrongPIN" | "InvalidCard" | "PaymentRestriction")) => "declined",
        // Busy, DeviceOut, NotAllowed, MessageFormat, UnavailableService, UnreachableHost, NotFound,
        // LoggedOut, InsertedCard and anything undocumented.
        _ => "failed",
    };
    let mut a = json!({ "status": status });
    if status == "approved" {
        let result = &r["PaymentResult"];
        a["amount"] = json!(decimal(&result["AmountsResp"]["AuthorizedAmount"]));
        a["currency"] = result["AmountsResp"]["Currency"].clone();
        a["card"] = json!(card(&result["PaymentInstrumentData"]["CardData"], extra));
        let poi = &r["POIData"]["POITransactionID"];
        let ok = |v: &Value| v.as_str().filter(|s| (1..=60).contains(&s.len()) && !s.contains('~')).map(str::to_string);
        let poi = ok(&poi["TransactionID"]).zip(ok(&poi["TimeStamp"]));
        a["reference"] = json!(poi.as_ref().map(|p| psp(&p.0)).or_else(|| additional(extra, "pspReference")));
        return (a, poi);
    }
    let why = additional(extra, "message").or_else(|| additional(extra, "refusalReason"));
    let message = match (condition, why) {
        (Some(c), Some(w)) => Some(format!("{c}: {w}")),
        (c, w) => w.or(c.map(str::to_string)),
    };
    a["message"] = json!(message.map(|m| m.chars().take(200).collect::<String>()));
    (a, None)
}

/// Where a transaction stands from a `TransactionStatusResponse`: `None` when the terminal does not
/// know it (`NotFound`).
fn status_answer(r: &Value) -> Option<Found> {
    let s = &r["TransactionStatusResponse"];
    let body = &s["RepeatedMessageResponse"]["RepeatedResponseMessageBody"];
    let inner = [&body["PaymentResponse"], &body["ReversalResponse"]].into_iter().find(|b| b.is_object());
    match (s["Response"]["Result"].as_str(), s["Response"]["ErrorCondition"].as_str(), inner) {
        (Some("Success"), _, Some(inner)) => Some(answer(inner)),
        (_, Some("NotFound"), _) => None,
        // InProgress (the shopper has not finished), Busy, NotAllowed…: ask again.
        (_, c, _) => Some((json!({ "status": "pending", "message": c.filter(|c| *c != "InProgress") }), None)),
    }
}

/// What Adyen answered a request.
#[derive(Debug, PartialEq)]
enum Reply {
    /// 2xx: the `SaleToPOIResponse`, or `null` for an async `ok` and an abort's empty body.
    Body(Value),
    /// No answer yet: a time-out, a server error or the terminal not answering in time. Ask again.
    NoAnswer(String),
    /// A definite refusal: the request did not reach the terminal.
    Refused(String),
}

fn reply(r: fiscenvo::Result<fiscenvo::Response>) -> Reply {
    let r = match r {
        Ok(r) => r,
        Err(e) if e.code == "http_failed" && e.message != "connect_failed" => {
            return Reply::NoAnswer(format!("No answer from Adyen ({})", e.message));
        }
        Err(e) => return Reply::Refused(format!("Adyen could not be reached ({e})")),
    };
    let body = r.body.trim();
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    match r.status {
        200..=299 => {}
        301..=308 => {
            return Reply::Refused(
                "Adyen says this terminal belongs to another region; the plugin calls Adyen's EU region (UAE)".into(),
            );
        }
        401 | 403 => return Reply::Refused("Adyen refused the API key (it needs the Cloud Device API role)".into()),
        500..=599 => return Reply::NoAnswer(format!("Adyen answered {}", r.status)),
        s => {
            let why: String = v["message"].as_str().unwrap_or_default().chars().take(200).collect();
            return Reply::Refused(if why.is_empty() {
                format!("Adyen answered {s}")
            } else {
                format!("Adyen answered {s}: {why}")
            });
        }
    }
    if body.is_empty() || body == "ok" {
        return Reply::Body(Value::Null);
    }
    // A request Adyen could not deliver comes back as an `EventNotification` of kind `Reject`.
    let event = &v["SaleToPOIRequest"]["EventNotification"];
    if event["EventToNotify"] == "Reject" {
        let details = event["EventDetails"].as_str().unwrap_or_default();
        let why: String = additional(details, "message").unwrap_or_default().chars().take(200).collect();
        // "Did not receive a response from the POI." / "Timed out waiting for response from POI."
        return if why.contains("response from") {
            Reply::NoAnswer(why)
        } else {
            Reply::Refused(format!("Adyen refused the request: {why}"))
        };
    }
    match v.get("SaleToPOIResponse") {
        Some(res) => Reply::Body(res.clone()),
        None => Reply::Refused("Adyen answered something unexpected".into()),
    }
}

/// The answer of a transaction under `id`; an approved one gets the id that names its
/// `POITransactionID` (what a refund needs).
fn with_id(mut a: Value, mut id: TxId, poi: Option<Poi>) -> Value {
    if a["status"] == "approved" && poi.is_some() {
        id.poi = poi;
    }
    if let (true, Some((tid, _))) = (a["status"] == "approved" && a["reference"].is_null(), &id.poi) {
        a["reference"] = json!(psp(tid));
    }
    a["transaction_id"] = json!(id.to_string());
    a
}

/// The PSP reference of a `tenderReference.pspReference` transaction id: what the Customer Area shows.
fn psp(transaction_id: &str) -> String {
    transaction_id.rsplit('.').next().unwrap_or_default().to_string()
}

fn outcome(status: &str, message: &str, id: TxId) -> Value {
    with_id(json!({ "status": status, "message": message }), id, None)
}

/// Where a transaction stands from what Adyen answered at `ms` about it (`None`: the terminal does not know
/// it). Only Adyen's answer approves: an id that already names an approved payment (what the host passes
/// back) is approved again only when Adyen reports that same payment, with its amount and currency.
fn status_outcome(id: TxId, found: Option<Found>, ms: i64) -> Value {
    match found {
        Some((_, Some(poi))) if id.poi.as_ref().is_some_and(|p| *p != poi) => {
            outcome("failed", "Adyen reports another payment under this transaction", id)
        }
        Some((a, poi)) => with_id(a, id, poi),
        None if id.poi.is_some() => outcome("failed", "Adyen no longer reports this transaction", id),
        None if ms - id.sent > STARTED_WITHIN_MS => {
            outcome("failed", "The terminal never started this transaction", id)
        }
        None => with_id(json!({ "status": "pending" }), id, None),
    }
}

// ---------------------------------------------------------------------------
// Host calls
// ---------------------------------------------------------------------------

/// The terminal and time of a call.
struct Call {
    terminal: String,
    ms: i64,
    stamp: String,
}

fn call_of(input: &Value) -> Result<Call, String> {
    let terminal = input["terminal"].as_str().filter(|t| is_id(t)).ok_or("Not an Adyen terminal id")?;
    let (ms, stamp) = input["now"].as_str().and_then(parse_now).ok_or("The host gave no time")?;
    Ok(Call { terminal: terminal.to_string(), ms, stamp })
}

/// Amount, currency and our reference of a sale or refund.
fn money_of(input: &Value) -> Result<(Value, String, String), String> {
    let value = input["amount"].as_str().and_then(amount).ok_or("Not a valid amount")?;
    let currency = input["currency"].as_str().filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()));
    let reference = input["reference"].as_str().filter(|r| (1..=64).contains(&r.chars().count()));
    Ok((value, currency.ok_or("Not a currency")?.to_string(), reference.ok_or("Not a reference")?.to_string()))
}

fn tx_of(input: &Value) -> Result<TxId, String> {
    input["transaction_id"]
        .as_str()
        .and_then(TxId::parse)
        .ok_or_else(|| "Not an Adyen transaction of this plugin".into())
}

struct Api {
    base: String,
    key: String,
    poiid: String,
}

impl Api {
    fn load(terminal: &str) -> Result<Api, Error> {
        let host = environment(fiscenvo::setting("environment")?.as_str()).map_err(Error::msg)?;
        let merchant =
            fiscenvo::setting("merchant_account")?.as_str().map(str::trim).filter(|m| is_id(m)).map(str::to_string);
        let merchant = merchant.ok_or_else(|| Error::msg("Set the Adyen merchant account on the plugin page"))?;
        let listed = terminals(fiscenvo::setting("terminals")?.as_str().unwrap_or_default());
        if !listed.iter().any(|t| t["id"] == terminal) {
            return Err(Error::msg("This terminal is not in the plugin's list of terminals"));
        }
        let key = fiscenvo::secret("api_key")?.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let key = key.ok_or_else(|| Error::msg("Set the Adyen API key on the plugin page"))?;
        Ok(Api {
            base: format!("https://{host}/v1/merchants/{merchant}/devices/{terminal}"),
            key,
            poiid: terminal.into(),
        })
    }

    /// `mode`: `sync` or `async`.
    fn send(&self, mode: &str, body: &Value) -> Reply {
        let headers = [("x-api-key", self.key.as_str()), ("content-type", "application/json")];
        reply(fiscenvo::http("POST", &format!("{}/{mode}", self.base), &headers, Some(&body.to_string())))
    }

    /// Asks the terminal about one of our transactions at `ms`: `Ok(None)` when it does not know it.
    fn status(&self, ms: i64, of: &TxId) -> Result<Option<Found>, String> {
        let req = status_request(&self.poiid, &service_at(ms, &format!("S{}", of.service)), of);
        match self.send("sync", &req) {
            Reply::Body(v) => Ok(status_answer(&v)),
            Reply::NoAnswer(why) => Ok(Some((json!({ "status": "pending", "message": why }), None))),
            Reply::Refused(why) => Err(why),
        }
    }

    /// Sends a payment or refund once: one the terminal already knows under this id (the same
    /// reference sent again) is answered as it stands. A sent request whose fate is unknown is pending.
    fn start(&self, call: &Call, id: TxId, mode: &str, req: &Value) -> Value {
        match self.status(call.ms, &id) {
            Ok(Some((a, poi))) => return with_id(a, id, poi),
            Ok(None) => {}
            Err(why) => return outcome("failed", &why, id),
        }
        match self.send(mode, req) {
            Reply::Body(v) if v["ReversalResponse"].is_object() => {
                let (a, poi) = answer(&v["ReversalResponse"]);
                with_id(a, id, poi)
            }
            Reply::Body(_) | Reply::NoAnswer(_) => with_id(json!({ "status": "pending" }), id, None),
            Reply::Refused(why) => outcome("failed", &why, id),
        }
    }
}

#[plugin_fn]
pub fn terminal_list(Json(_input): Json<Value>) -> FnResult<Json<Value>> {
    Ok(Json(json!(terminals(fiscenvo::setting("terminals")?.as_str().unwrap_or_default()))))
}

#[plugin_fn]
pub fn terminal_sale(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let call = call_of(&input).map_err(Error::msg)?;
    let (value, currency, reference) = money_of(&input).map_err(Error::msg)?;
    let api = Api::load(&call.terminal)?;
    let id = TxId { refund: false, service: service_for("P", &reference), sent: call.ms, poi: None };
    let req = payment_request(&api.poiid, &id.service, &reference, &call.stamp, &value, &currency);
    Ok(Json(api.start(&call, id, "async", &req)))
}

#[plugin_fn]
pub fn terminal_status(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let call = call_of(&input).map_err(Error::msg)?;
    let id = tx_of(&input).map_err(Error::msg)?;
    let api = Api::load(&call.terminal)?;
    let found = api.status(call.ms, &id).map_err(Error::msg)?;
    Ok(Json(status_outcome(id, found, call.ms)))
}

#[plugin_fn]
pub fn terminal_cancel(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let call = call_of(&input).map_err(Error::msg)?;
    let id = tx_of(&input).map_err(Error::msg)?;
    if id.refund {
        return Err(Error::msg("A refund cannot be cancelled").into());
    }
    let api = Api::load(&call.terminal)?;
    // Whatever the abort answers, the payment's own status tells how it ended.
    api.send("sync", &abort_request(&api.poiid, &service_at(call.ms, &format!("A{}", id.service)), &id));
    Ok(Json(match api.status(call.ms + 1, &id).map_err(Error::msg)? {
        None if id.poi.is_none() => outcome("cancelled", "Cancelled before the terminal started it", id),
        found => status_outcome(id, found, call.ms),
    }))
}

#[plugin_fn]
pub fn terminal_refund(Json(input): Json<Value>) -> FnResult<Json<Value>> {
    let call = call_of(&input).map_err(Error::msg)?;
    let (value, currency, reference) = money_of(&input).map_err(Error::msg)?;
    let paid = tx_of(&input).map_err(Error::msg)?;
    let poi =
        paid.poi.filter(|_| !paid.refund).ok_or_else(|| Error::msg("Only an approved payment can be refunded"))?;
    let api = Api::load(&call.terminal)?;
    let id = TxId { refund: true, service: service_for("R", &reference), sent: call.ms, poi: None };
    let req = reversal_request(&api.poiid, &id.service, &poi, &reference, &call.stamp, &value, &currency);
    let mut a = api.start(&call, id, "sync", &req);
    if a["status"] == "approved" {
        // Adyen refunds what was asked or nothing; its `ReversedAmount` is absent for a full refund.
        a["amount"] = input["amount"].clone();
        a["currency"] = json!(currency);
    }
    Ok(Json(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `payment-sync-success.json` of Adyen's Java library tests (adyen-java-api-library,
    /// src/test/resources/mocks/terminal-api), receipt left out.
    const PAYMENT: &str = r#"{ "SaleToPOIResponse": {
        "PaymentResponse": {
            "POIData": { "POITransactionID": { "TimeStamp": "2019-04-29T00:00:00.000Z",
                                               "TransactionID": "4r7i001556529591000.8515565295894301" },
                         "POIReconciliationID": "1000" },
            "SaleData": { "SaleTransactionID": { "TimeStamp": "2019-04-29T00:00:00.000Z", "TransactionID": "001" } },
            "PaymentResult": {
                "OnlineFlag": true,
                "PaymentAcquirerData": { "AcquirerPOIID": "P400Plus-123456789", "ApprovalCode": "123456",
                    "AcquirerTransactionID": { "TimeStamp": "2019-04-29T09:19:51.000Z", "TransactionID": "8515565295894301" },
                    "MerchantID": "TestMerchant" },
                "PaymentInstrumentData": { "CardData": { "EntryMode": ["Tapped"], "PaymentBrand": "mc",
                    "MaskedPan": "411111 **** 1111", "SensitiveCardData": { "ExpiryDate": "1225" } },
                    "PaymentInstrumentType": "Card" },
                "AmountsResp": { "AuthorizedAmount": 1, "Currency": "EUR" }
            },
            "Response": { "Result": "Success", "AdditionalResponse": "tid=75039202&AID=A0000000041010&transactionType=GOODS_SERVICES&pspReference=8515565295894301&paymentMethodVariant=mc&cardHolderName=N%2fA&refusalReasonRaw=APPROVED&merchantReference=003&cardSummary=3511&cardBin=541333&posAuthAmountValue=100" }
        },
        "MessageHeader": { "ProtocolVersion": "3.0", "SaleID": "001", "MessageClass": "Service",
            "MessageCategory": "Payment", "ServiceID": "1234567890", "POIID": "P400Plus-123456789", "MessageType": "Response" }
    } }"#;

    /// `pospayment-transaction-status-response.json` of Adyen's .NET library tests
    /// (adyen-dotnet-api-library, Adyen.Test/mocks/terminalapi), trimmed.
    const STATUS: &str = r#"{ "SaleToPOIResponse": {
        "MessageHeader": { "MessageCategory": "TransactionStatus", "ServiceID": "35543420", "MessageType": "Response",
            "SaleID": "TOSIM_1_1_6", "POIID": "P400Plus-12345678", "ProtocolVersion": "3.0", "MessageClass": "Service" },
        "TransactionStatusResponse": {
            "Response": { "Result": "Success" },
            "MessageReference": { "SaleID": "TOSIM_1_100_6", "ServiceID": "05140342", "MessageCategory": "Payment" },
            "RepeatedMessageResponse": { "RepeatedResponseMessageBody": { "PaymentResponse": {
                "PaymentResult": {
                    "PaymentInstrumentData": { "PaymentInstrumentType": "Card", "CardData": { "EntryMode": ["ICC"],
                        "PaymentBrand": "mc", "SensitiveCardData": { "ExpiryDate": "0228", "CardSeqNumb": "53" },
                        "CardCountryCode": "056", "MaskedPan": "679999 **** 9990" } },
                    "OnlineFlag": true, "PaymentType": "Normal",
                    "AmountsResp": { "AuthorizedAmount": 79, "Currency": "EUR" }
                },
                "SaleData": { "SaleTransactionID": { "TransactionID": "0000060001078117", "TimeStamp": "2018-12-05T14:03:42.000Z" } },
                "Response": { "Result": "Success", "AdditionalResponse": "tid=75102737&pspReference=8815440150351036&cardHolderName=TC03_MS_Approved&paymentMethodVariant=maestro&offline=false" },
                "POIData": { "POITransactionID": { "TimeStamp": "2018-12-05T13:03:47.000Z",
                                                   "TransactionID": "57eT001544015027011.8815440150351036" },
                             "POIReconciliationID": "1000" }
            } } }
        }
    } }"#;

    /// `pospayment-reversal-response-success.json` of Adyen's .NET library tests.
    const REVERSAL: &str = r#"{ "SaleToPOIResponse": {
        "ReversalResponse": {
            "POIData": { "POITransactionID": { "TimeStamp": "2019-08-22T11:09:22.575Z", "TransactionID": "8515661234567890C" } },
            "ReversedAmount": 10100,
            "Response": { "Result": "Success", "AdditionalResponse": "store=Store1234&currency=EUR" }
        },
        "MessageHeader": { "ProtocolVersion": "3.0", "SaleID": "POSSystemID123456", "MessageClass": "Service",
            "MessageCategory": "Reversal", "ServiceID": "22123456", "POIID": "P400Plus-1234567890", "MessageType": "Response" }
    } }"#;

    /// `payment-sync-error-empty.json` of Adyen's Java library tests: a request Adyen rejected.
    const REJECT: &str = r#"{ "SaleToPOIRequest": {
        "MessageHeader": { "DeviceID": "286881016", "MessageCategory": "Event", "MessageClass": "Event",
            "MessageType": "Notification", "POIID": "N/A", "ProtocolVersion": "3.0", "SaleID": "N/A" },
        "EventNotification": { "RejectedMessage": "", "EventToNotify": "Reject", "TimeStamp": "2019-05-17T14:12:39.323Z",
            "EventDetails": "message=Empty+input+which+would+have+resulted+in+a+null+result." }
    } }"#;

    fn res(status: u16, body: &str) -> fiscenvo::Result<fiscenvo::Response> {
        Ok(fiscenvo::Response { status, headers: Default::default(), body: body.into() })
    }

    fn body(s: &str) -> Value {
        match reply(res(200, s)) {
            Reply::Body(v) => v,
            other => panic!("{other:?}"),
        }
    }

    fn failure(condition: &str, extra: &str) -> Value {
        json!({ "Response": { "Result": "Failure", "ErrorCondition": condition, "AdditionalResponse": extra } })
    }

    const POI: (&str, &str) = ("4r7i001556529591000.8515565295894301", "2019-04-29T00:00:00.000Z");

    #[test]
    fn an_approved_payment_shows_brand_and_last_four_only() {
        let (a, poi) = answer(&body(PAYMENT)["PaymentResponse"]);
        assert_eq!(
            a,
            json!({ "status": "approved", "amount": "1", "currency": "EUR", "card": "MC •••• 1111",
                    "reference": "8515565295894301" })
        );
        assert_eq!(poi, Some((POI.0.into(), POI.1.into())));
        let id = TxId { refund: false, service: "ABC".into(), sent: 5, poi: None };
        assert_eq!(with_id(a, id, poi)["transaction_id"], format!("P~ABC~5~{}~{}", POI.0, POI.1));
        // Without a masked number, the summary of AdditionalResponse; never the BIN.
        assert_eq!(
            card(&json!({ "PaymentBrand": "visa" }), "cardBin=541333&cardSummary=3511").as_deref(),
            Some("VISA •••• 3511")
        );
        assert_eq!(card(&json!({ "MaskedPan": "4111111111111111" }), "").as_deref(), Some("•••• 1111"));
        assert_eq!(card(&json!({}), "cardBin=541333"), None);
    }

    #[test]
    fn a_polled_payment_reads_the_repeated_response() {
        let (a, poi) = status_answer(&body(STATUS)).unwrap();
        assert_eq!(
            (a["status"].as_str(), a["amount"].as_str(), a["card"].as_str(), a["reference"].as_str()),
            (Some("approved"), Some("79"), Some("MC •••• 9990"), Some("8815440150351036"))
        );
        assert_eq!(poi.unwrap().0, "57eT001544015027011.8815440150351036");
        let waiting = json!({ "TransactionStatusResponse": { "Response": { "Result": "Failure", "ErrorCondition": "InProgress",
                              "AdditionalResponse": "tenderReference=x&detailedStatus=TENDER_CREATED" } } });
        assert_eq!(status_answer(&waiting), Some((json!({ "status": "pending", "message": null }), None)));
        let unknown = json!({ "TransactionStatusResponse": { "Response": { "Result": "Failure", "ErrorCondition": "NotFound",
                              "AdditionalResponse": "message=Message+not+found" } } });
        assert_eq!(status_answer(&unknown), None);
        let busy =
            json!({ "TransactionStatusResponse": { "Response": { "Result": "Failure", "ErrorCondition": "Busy" } } });
        assert_eq!(status_answer(&busy).unwrap().0["status"], "pending");
    }

    #[test]
    fn every_error_condition_has_a_status() {
        for (condition, status) in [
            ("Aborted", "cancelled"),
            ("Cancel", "cancelled"),
            ("Refusal", "declined"),
            ("WrongPIN", "declined"),
            ("InvalidCard", "declined"),
            ("PaymentRestriction", "declined"),
            ("InProgress", "pending"),
            ("Busy", "failed"),
            ("DeviceOut", "failed"),
            ("NotAllowed", "failed"),
            ("MessageFormat", "failed"),
            ("UnavailableDevice", "failed"),
            ("UnavailableService", "failed"),
            ("UnreachableHost", "failed"),
            ("NotFound", "failed"),
            ("LoggedOut", "failed"),
            ("InsertedCard", "failed"),
        ] {
            let (a, poi) = answer(&failure(condition, ""));
            assert_eq!((a["status"].as_str(), poi), (Some(status), None), "{condition}");
            assert_eq!(a["message"], condition);
        }
        let (declined, _) = answer(&failure("Refusal", "refusalReason=DECLINED&message=Not+enough+balance"));
        assert_eq!(declined, json!({ "status": "declined", "message": "Refusal: Not enough balance" }));
        let partial = json!({ "Response": { "Result": "Partial" }, "PaymentResult": { "AmountsResp": { "AuthorizedAmount": 40.5, "Currency": "AED" } } });
        assert_eq!(answer(&partial).0["amount"], "40.5", "a partial approval reports what was charged");
    }

    #[test]
    fn a_refund_names_the_approved_payment() {
        let paid = TxId::parse(&format!("P~ABC~5~{}~{}", POI.0, POI.1)).unwrap();
        let req = reversal_request(
            "V400m-324688179",
            "R1",
            paid.poi.as_ref().unwrap(),
            "S-1-R1",
            "2026-12-11T09:30:00.123Z",
            &amount("5.50").unwrap(),
            "AED",
        );
        assert_eq!(
            req["SaleToPOIRequest"]["ReversalRequest"],
            json!({ "OriginalPOITransaction": { "POITransactionID": { "TransactionID": POI.0, "TimeStamp": POI.1 } },
                    "ReversalReason": "MerchantCancel", "ReversedAmount": 5.5,
                    "SaleData": { "SaleTransactionID": { "TransactionID": "S-1-R1", "TimeStamp": "2026-12-11T09:30:00.123Z" },
                                  "SaleToAcquirerData": "currency=AED" } })
        );
        assert_eq!(req["SaleToPOIRequest"]["MessageHeader"]["MessageCategory"], "Reversal");
        let (a, poi) = answer(&body(REVERSAL)["ReversalResponse"]);
        assert_eq!(a["status"], "approved");
        assert_eq!(poi.unwrap().0, "8515661234567890C");
    }

    #[test]
    fn requests_follow_the_nexo_header() {
        let req = payment_request(
            "V400m-324688179",
            "0A1B2C3D4E",
            "S-1",
            "2026-12-11T09:30:00.123Z",
            &amount("105.00").unwrap(),
            "AED",
        );
        assert_eq!(
            req,
            json!({ "SaleToPOIRequest": {
                "MessageHeader": { "ProtocolVersion": "3.0", "MessageClass": "Service", "MessageCategory": "Payment",
                                   "MessageType": "Request", "SaleID": "Fiscenvo", "ServiceID": "0A1B2C3D4E",
                                   "POIID": "V400m-324688179" },
                "PaymentRequest": {
                    "SaleData": { "SaleTransactionID": { "TransactionID": "S-1", "TimeStamp": "2026-12-11T09:30:00.123Z" } },
                    "PaymentTransaction": { "AmountsReq": { "Currency": "AED", "RequestedAmount": 105.0 } } } } })
        );
        let sale = TxId { refund: false, service: "0A1B2C3D4E".into(), sent: 0, poi: None };
        let status = status_request("V400m-324688179", "X1", &sale);
        assert_eq!(
            status["SaleToPOIRequest"]["TransactionStatusRequest"],
            json!({ "MessageReference": { "MessageCategory": "Payment", "SaleID": "Fiscenvo", "ServiceID": "0A1B2C3D4E" } })
        );
        let refund = TxId { refund: true, ..sale.clone() };
        assert_eq!(
            status_request("T", "X1", &refund)["SaleToPOIRequest"]["TransactionStatusRequest"]["MessageReference"]["MessageCategory"],
            "Reversal"
        );
        let abort = abort_request("V400m-324688179", "X2", &sale);
        assert_eq!(
            abort["SaleToPOIRequest"]["AbortRequest"],
            json!({ "AbortReason": "MerchantAbort",
                    "MessageReference": { "MessageCategory": "Payment", "SaleID": "Fiscenvo", "ServiceID": "0A1B2C3D4E" } })
        );
        assert_eq!(abort["SaleToPOIRequest"]["MessageHeader"]["MessageCategory"], "Abort");
    }

    #[test]
    fn service_ids_are_short_and_unique_per_terminal() {
        let a = service_for("P", "S-1");
        assert!(is_service_id(&a) && a.len() == 10, "{a}");
        assert_eq!(a, service_for("P", "S-1"), "the same reference finds the same payment");
        assert_ne!(a, service_for("P", "S-2"));
        assert_ne!(a, service_for("R", "S-1"));
        let at = |ms, about| service_at(ms, about);
        assert!(is_service_id(&at(1_765_440_000_000, "S1")) && at(1_765_440_000_000, "S1").len() == 10);
        assert_ne!(at(1_765_440_000_000, "S1"), at(1_765_440_000_001, "S1"));
        assert_ne!(at(1_765_440_000_000, "S1"), at(1_765_440_000_000, "A1"));
        let in_48h: std::collections::HashSet<String> =
            (0..1000).map(|i| at(1_765_440_000_000 + i * 172_800, "S1")).collect();
        assert_eq!(in_48h.len(), 1000);
    }

    #[test]
    fn only_adyen_approves_and_an_approved_id_must_match_its_payment() {
        let payment: Value = serde_json::from_str(STATUS).unwrap();
        let sent = 1_544_015_000_000;
        let open = TxId { refund: false, service: "05140342".into(), sent, poi: None };
        // A pending id: approved from Adyen's answer, with its amount and currency, and named anew.
        let a = status_outcome(open.clone(), status_answer(&payment["SaleToPOIResponse"]), sent + 5_000);
        assert_eq!(
            (a["status"].as_str(), a["amount"].as_str(), a["currency"].as_str()),
            (Some("approved"), Some("79"), Some("EUR"))
        );
        let named = TxId::parse(a["transaction_id"].as_str().unwrap()).unwrap();
        assert!(named.poi.is_some());
        // An id that already names a payment is never approved on its own say.
        let a = status_outcome(named.clone(), None, sent + 5_000);
        assert_eq!((a["status"].as_str(), a["amount"].as_str()), (Some("failed"), None));
        let forged =
            TxId { poi: Some(("57eT001544015027011.9999".into(), "2018-12-05T13:03:47.000Z".into())), ..open.clone() };
        let a = status_outcome(forged, status_answer(&payment["SaleToPOIResponse"]), sent + 5_000);
        assert_eq!(a["status"], "failed", "another payment under that id");
        let a = status_outcome(named, status_answer(&payment["SaleToPOIResponse"]), sent + 5_000);
        assert_eq!((a["status"].as_str(), a["amount"].as_str()), (Some("approved"), Some("79")));
        // Unknown to the terminal: pending at first, failed once it should have started.
        assert_eq!(status_outcome(open.clone(), None, sent + 5_000)["status"], "pending");
        assert_eq!(status_outcome(open, None, sent + STARTED_WITHIN_MS + 1)["status"], "failed");
    }

    #[test]
    fn transaction_ids_round_trip() {
        for s in ["P~0A1B2C3D4E~1765440000000", "R~X~1~8515661234567890C~2019-08-22T11:09:22.575Z"] {
            assert_eq!(TxId::parse(s).unwrap().to_string(), s);
        }
        for bad in
            ["", "P", "X~A~1", "P~A~x", "P~~1", "P~ABCDEFGHIJK~1", "P~A-B~1", "P~A~1~x", "P~A~1~~t", "P~A~1~a~b~c"]
        {
            assert_eq!(TxId::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn replies_tell_refusals_from_no_answer_yet() {
        assert_eq!(reply(res(200, "ok")), Reply::Body(Value::Null), "async: the terminal has the request");
        assert_eq!(reply(res(200, "")), Reply::Body(Value::Null), "abort: no body");
        assert_eq!(
            reply(res(200, REJECT)),
            Reply::Refused("Adyen refused the request: Empty input which would have resulted in a null result.".into())
        );
        let no_answer = REJECT.replace(
            "Empty+input+which+would+have+resulted+in+a+null+result.",
            "Did+not+receive+a+response+from+the+POI.",
        );
        assert_eq!(reply(res(200, &no_answer)), Reply::NoAnswer("Did not receive a response from the POI.".into()));
        assert!(matches!(reply(res(308, "")), Reply::Refused(m) if m.contains("another region")));
        assert!(matches!(reply(res(401, "")), Reply::Refused(m) if m.contains("Cloud Device API")));
        assert_eq!(
            reply(res(422, r#"{"status":422,"message":"Invalid merchant account"}"#)),
            Reply::Refused("Adyen answered 422: Invalid merchant account".into())
        );
        assert!(matches!(reply(res(503, "")), Reply::NoAnswer(_)));
        assert!(matches!(reply(res(200, "<html>")), Reply::Refused(_)));
        let err = |m: &str| Err(fiscenvo::Error { code: "http_failed".into(), message: m.into(), fields: Value::Null });
        assert!(matches!(reply(err("timeout")), Reply::NoAnswer(_)), "the request may have arrived");
        assert!(matches!(reply(err("connect_failed")), Reply::Refused(_)));
    }

    #[test]
    fn inputs_settings_and_time() {
        assert_eq!(environment(Some("live")), Ok("device-api-live.adyen.com"));
        assert_eq!(environment(Some("test")), Ok("device-api-test.adyen.com"));
        assert!(environment(None).is_err(), "never live by accident");
        assert_eq!(
            terminals(" V400m-324688179=Front counter, P400Plus-275039202\n bad/id=x,=y,"),
            vec![
                json!({ "id": "V400m-324688179", "name": "Front counter" }),
                json!({ "id": "P400Plus-275039202", "name": "P400Plus-275039202" })
            ]
        );
        assert_eq!(
            (amount("105.00"), amount("7"), amount("0.5")),
            (Some(json!(105.0)), Some(json!(7.0)), Some(json!(0.5)))
        );
        for bad in ["0", "0.00", "-1", "1.005", "1e3", "", ".5", "1,000"] {
            assert_eq!(amount(bad), None, "{bad}");
        }
        assert_eq!(parse_now("1970-01-01T00:00:00Z"), Some((0, "1970-01-01T00:00:00.000Z".into())));
        assert_eq!(
            parse_now("2019-04-29T09:19:51.123456789Z"),
            Some((1_556_529_591_123, "2019-04-29T09:19:51.123Z".into()))
        );
        assert_eq!(parse_now("2024-02-29T23:59:59.5Z").unwrap().0, 1_709_251_199_500);
        for bad in
            ["2019-04-29T09:19:51+04:00", "2019-04-29 09:19:51Z", "2019-13-01T00:00:00Z", "x", "2019-04-29T09:19:51.Z"]
        {
            assert_eq!(parse_now(bad), None, "{bad}");
        }
        let input = json!({ "terminal": "V400m-1", "now": "2026-12-11T09:30:00Z", "amount": "10", "currency": "AED", "reference": "S-1" });
        assert!(call_of(&input).is_ok() && money_of(&input).is_ok());
        assert!(call_of(&json!({ "terminal": "../x", "now": "2026-12-11T09:30:00Z" })).is_err());
        assert!(money_of(&json!({ "amount": "10", "currency": "aed", "reference": "S-1" })).is_err());
        assert!(money_of(&json!({ "amount": "10", "currency": "AED", "reference": "r".repeat(65) })).is_err());
    }
}
