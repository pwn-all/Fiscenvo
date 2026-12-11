//! Fiscenvo plugin SDK: typed wrappers over the host functions (docs/PLUGINS.md "Writing a plugin").
//!
//! Every host function takes and returns JSON. The host answers `{ "ok": value }` or
//! `{ "error": code, "message": … }`; the wrappers turn the latter into [`Error`]. Each function works
//! only with its permission (`secret` needs `secrets.store`, `http` a `net:<host>`, `read`/`write` the
//! permission of the operation, `ai` `ai.use`, `notify` `email.send`).
//!
//! ```ignore
//! use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
//! use serde_json::{Value, json};
//!
//! #[plugin_fn]
//! pub fn action(Json(input): Json<Value>) -> FnResult<Json<Value>> {
//!     let customers = fiscenvo::read("search_customers", json!({ "query": "" }))?;
//!     Ok(Json(json!({ "message": format!("{} customers", customers["customers"].as_array().map_or(0, |c| c.len())) })))
//! }
//! ```

pub use extism_pdk::{self, FnResult, Json, plugin_fn};
use serde_json::{Value, json};

mod host {
    use extism_pdk::*;

    #[host_fn]
    extern "ExtismHost" {
        pub fn log(input: String) -> String;
        pub fn setting(input: String) -> String;
        pub fn secret(input: String) -> String;
        pub fn storage_get(input: String) -> String;
        pub fn storage_set(input: String) -> String;
        pub fn http(input: String) -> String;
        pub fn read(input: String) -> String;
        pub fn write(input: String) -> String;
        pub fn ai(input: String) -> String;
        pub fn notify(input: String) -> String;
    }
}

/// A refusal or failure of the host: `code` is stable (`permission_denied`, `validation_failed`,
/// `confirmation_required`, `http_failed`…), `message` is for people.
#[derive(Debug)]
pub struct Error {
    pub code: String,
    pub message: String,
    /// Field errors of `validation_failed`.
    pub fields: Value,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

type HostFn = unsafe fn(String) -> std::result::Result<String, extism_pdk::Error>;

fn call(f: HostFn, arg: Value) -> Result<Value> {
    // SAFETY: the host functions take and return one string, as declared above.
    let raw = unsafe { f(arg.to_string()) }.map_err(|e| Error {
        code: "host".into(),
        message: e.to_string(),
        fields: Value::Null,
    })?;
    let mut reply: Value = serde_json::from_str(&raw).unwrap_or_default();
    match reply.get("error").and_then(Value::as_str) {
        Some(code) => Err(Error {
            code: code.to_string(),
            message: reply["message"].as_str().unwrap_or_default().to_string(),
            fields: reply["fields"].take(),
        }),
        None => Ok(reply["ok"].take()),
    }
}

/// Writes to the server log under the plugin's id (never to the audit log).
pub fn log(level: &str, message: &str) {
    let _ = call(host::log, json!({ "level": level, "message": message }));
}

/// A setting's value from the plugin page (`null` when unset).
pub fn setting(key: &str) -> Result<Value> {
    call(host::setting, json!({ "key": key }))
}

/// A secret setting (needs `secrets.store`); `None` when unset.
pub fn secret(key: &str) -> Result<Option<String>> {
    Ok(call(host::secret, json!({ "key": key }))?.as_str().map(str::to_string))
}

/// The plugin's own storage for this company (256 KiB in all, encrypted with the company key).
pub fn storage_get(key: &str) -> Result<Value> {
    call(host::storage_get, json!({ "key": key }))
}

/// Stores `value` under `key`; `Value::Null` deletes it.
pub fn storage_set(key: &str, value: Value) -> Result<()> {
    call(host::storage_set, json!({ "key": key, "value": value })).map(|_| ())
}

/// An HTTP response: status, headers (lowercase names) and the body as text.
#[derive(Debug, serde::Deserialize)]
pub struct Response {
    pub status: u16,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub body: String,
}

impl Response {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_str(&self.body).map_err(|e| Error {
            code: "invalid_json".into(),
            message: e.to_string(),
            fields: Value::Null,
        })
    }
}

/// An HTTPS request to a host the plugin was granted (`net:<host>`). Redirects are not followed.
pub fn http(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<Response> {
    let headers: serde_json::Map<String, Value> = headers.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let v = call(host::http, json!({ "method": method, "url": url, "headers": headers, "body": body }))?;
    serde_json::from_value(v).map_err(|e| Error {
        code: "invalid_reply".into(),
        message: e.to_string(),
        fields: Value::Null,
    })
}

/// Reads company data: `op` is one of the read operations in docs/PLUGINS.md (`search_customers`,
/// `list_invoices`, `get_invoice`, `list_payments`, …), each behind its permission.
pub fn read(op: &str, input: Value) -> Result<Value> {
    call(host::read, json!({ "op": op, "input": input }))
}

/// Changes company data through the app's own functions (validation, roles and audit apply). Critical
/// operations (`record_payment`, `issue_invoice`) need the member's confirmation when run from a button.
pub fn write(op: &str, input: Value) -> Result<Value> {
    call(host::write, json!({ "op": op, "input": input }))
}

/// Asks the company's AI provider (needs `ai.use` and AI switched on) for JSON matching `schema`.
pub fn ai(system: &str, prompt: &str, schema: Value) -> Result<Value> {
    call(host::ai, json!({ "system": system, "prompt": prompt, "schema": schema }))
}

/// Emails the company's owners and admins under the plugin's name (needs `email.send`).
pub fn notify(subject: &str, message: &str) -> Result<()> {
    call(host::notify, json!({ "subject": subject, "message": message })).map(|_| ())
}

// ---------------------------------------------------------------------------
// Payment provider exports (docs/PLUGINS.md "Exports"): typed inputs and answers
// ---------------------------------------------------------------------------

/// The input of `payment_create`: a link (or, on demand, a session) for what is due on an invoice.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PaymentCreate {
    pub invoice_id: String,
    #[serde(default)]
    pub number: Option<String>,
    /// The amount due, a decimal string in major units (`"1050.00"`).
    pub amount: String,
    pub currency: String,
    pub description: String,
    /// `{ name, email, phone, address, since }` as frozen on the invoice, or `null`.
    #[serde(default)]
    pub buyer: Value,
    /// The invoice's due date (`YYYY-MM-DD`), when it has one.
    #[serde(default)]
    pub due_date: Option<String>,
    /// Today in the UAE (`YYYY-MM-DD`) and the time (RFC 3339, UTC): the sandbox has no clock.
    pub today: String,
    pub now: String,
    /// On-demand providers only: the pay page to send the customer back to, and its language.
    #[serde(default)]
    pub return_url: Option<String>,
    #[serde(default)]
    pub lang: Option<String>,
}

/// The input of `payment_refund`: refund `amount` of the payment `reference` (as `payment_status`
/// reported it). The host asks again with the same `refund_id` (and the `refund_reference` an earlier
/// answer gave) until the answer is `refunded` or `failed`: one `refund_id` must never refund twice.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PaymentRefund {
    pub reference: String,
    /// A decimal string in major units, at most what the payment took less its other refunds.
    pub amount: String,
    pub currency: String,
    /// The credit note's reason, on the member's request (not when asked again).
    #[serde(default)]
    pub reason: Option<String>,
    pub refund_id: String,
    #[serde(default)]
    pub refund_reference: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefundStatus {
    /// Done at the provider: the host records the refund on the credit note.
    Refunded,
    /// Accepted, not done yet: the host asks again later.
    Pending,
    /// Not made: nothing is recorded.
    Failed,
}

/// The answer of `payment_refund`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RefundAnswer {
    pub status: RefundStatus,
    /// The provider's id of the refund (up to 200 characters), given back on the next ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refund_reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
