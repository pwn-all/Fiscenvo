//! Online payments for issued invoices through Stripe Payment Links, or a payment plugin
//! (docs/PLUGINS.md) that creates links at its provider and reports what was paid.
//!
//! The company's Stripe key is encrypted with the company key, so it is only usable inside a member's
//! session. Instead of webhooks (which would need a server-readable secret), paid Checkout Sessions are
//! pulled and recorded whenever a member opens the invoice, the invoice list or the dashboard.
//!
//! An on-demand provider (`provides.payment.on_demand`: its sessions last minutes, too short for a link
//! printed on an invoice) gets a stable link of ours instead, `/pay/:install/:invoice/:token`. When the
//! customer clicks Pay there, the server opens the company with the plugin's background grant, records
//! what was paid, and asks the plugin for a fresh session for the amount due then.
//!
//! Stripe is on demand too where the operator set `PLUGIN_KEY`: an owner or admin saving Stripe makes a
//! grant like a plugin's (`stripe_grants`), the link is `/pay/:company/:invoice/:token`, and each click
//! closes the invoice's earlier open Checkout Sessions and opens a fresh one, so a declined card never
//! blocks the next attempt and two paid sessions never coexist. Without `PLUGIN_KEY` it falls back to a
//! Payment Link (one completed session).

use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::ReqMeta;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Payment, Stored};
use crate::validate::{Errors, Input};
use crate::{AppState, crypto, rfc3339};
use time::macros::offset;

/// Stored on the invoice document (encrypted with it).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct OnlinePayment {
    pub provider: String,
    pub link_id: String,
    pub url: String,
    pub amount: Decimal,
    pub currency: String,
    pub active: bool,
    pub created_at: String,
    pub last_checked_at: Option<String>,
    /// Earlier links or sessions that may still receive a payment at the provider.
    pub retired: Vec<RetiredLink>,
    /// An on-demand provider's link: `url` is our pay page with `token`; `link_id`, `session_url`,
    /// `session_at` and `amount` are those of the last session a click made (none before the first).
    pub on_demand: bool,
    pub token: String,
    pub session_url: String,
    pub session_at: Option<String>,
    /// Why the last check of its links failed (shown to staff), until one succeeds.
    pub last_error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RetiredLink {
    pub link_id: String,
    pub at: String,
    /// The provider it was made with (empty on links retired before it was kept: those were Stripe's).
    pub provider: String,
}

impl OnlinePayment {
    /// Links retired before their provider was kept were Stripe's: releases before payment plugins had no
    /// other provider (the current link's provider may already be a plugin that replaced them).
    fn fill_providers(&mut self) {
        for r in self.retired.iter_mut().filter(|r| r.provider.is_empty()) {
            r.provider = "stripe".into();
        }
    }

    /// Whether paying through it settles `due`: a fixed link asks for the amount it was made for, whatever is due since.
    pub(crate) fn asks(&self, due: Decimal) -> bool {
        self.active && (self.on_demand || self.amount == due)
    }

    fn retire(&mut self) {
        self.active = false;
        let at = rfc3339(OffsetDateTime::now_utc());
        if !self.link_id.is_empty() {
            self.retired.push(RetiredLink { link_id: self.link_id.clone(), at, provider: self.provider.clone() });
        }
    }

    /// Keep monitoring the previous session when a click needs a new one.
    fn end_session(&mut self) {
        if !self.link_id.is_empty() {
            let at = rfc3339(OffsetDateTime::now_utc());
            let link_id = std::mem::take(&mut self.link_id);
            self.retired.push(RetiredLink { link_id, at, provider: self.provider.clone() });
        }
        self.session_url.clear();
        self.session_at = None;
    }
}

/// Whether a link's first day after retirement is still running. A link past that window is still
/// checked once more by a sync that starts after it closed, and only then forgotten.
fn retired_recently(r: &RetiredLink, at: OffsetDateTime) -> bool {
    OffsetDateTime::parse(&r.at, &time::format_description::well_known::Rfc3339)
        .is_ok_and(|t| at - t < time::Duration::hours(24))
}

/// A refund of an online payment through the provider that took it. Kept on the invoice that holds the
/// payment, so all refunds of one payment are checked together against what it took.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct OnlineRefund {
    /// Our idempotency key and the provider's `refund_id`.
    pub id: Uuid,
    /// The credit note it is booked on; none for money paid beyond the invoice's total (an overpayment),
    /// which is booked on the invoice itself on `date`.
    pub credit_note_id: Option<Uuid>,
    pub date: Option<String>,
    /// AED per unit on the day the money was paid back, when a quote was available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<Decimal>,
    /// The day whose rate the provider did not give (`fx::fill_missing` looks again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_missing: Option<String>,
    /// The payment refunded (on this invoice), its provider and the provider's reference of it.
    pub payment_id: Uuid,
    pub provider: String,
    pub payment_reference: String,
    pub amount: Decimal,
    /// `pending`, `refunded` or `failed`.
    pub status: String,
    /// The provider's reference of the refund, and its last message.
    pub reference: Option<String>,
    pub message: Option<String>,
    pub created_at: String,
    /// The refund recorded on the credit note once the provider confirmed it.
    pub recorded: Option<Uuid>,
    /// Closed by an owner or admin who checked the provider's dashboard: their note.
    pub note: Option<String>,
    /// When the provider said that this refund, confirmed and booked before, failed after all (a closed card): the money
    /// is back in the provider's balance and the customer was not paid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned_at: Option<String>,
    /// The returned refund this entry takes back (`reverse_refund`): the same with a negative amount, booked on its own
    /// day.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reverses: Option<Uuid>,
    /// The provider's clearing account it was paid back from, set when it was booked (B062); else 1010.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PaymentSettings {
    pub provider: String,
    pub secret_key: Option<String>,
    /// Stripe balance transactions read so far (B062, `sync_balance`): the `created` time (Unix seconds) of the last
    /// one, and when they were last read. Kept by the server (`put_settings` copies only the provider and the key).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance_cursor: Option<i64>,
    /// Account and opening instant covered by the cursor. A new account or earlier
    /// start must replay from opening, including when a sync overlapped the edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance_start: Option<(Uuid, i64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance_read_at: Option<String>,
    /// Latest observation per Dubai day, tied to the account and its own currency.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub balances: std::collections::BTreeMap<String, (Uuid, String, Decimal)>,
}

impl Default for PaymentSettings {
    fn default() -> Self {
        Self {
            provider: "none".into(),
            secret_key: None,
            balance_cursor: None,
            balance_start: None,
            balance_read_at: None,
            balances: Default::default(),
        }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payment-settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/invoices/{id}/payment-link", post(create_link).delete(remove_link))
        .route("/api/companies/{cid}/invoices/{id}/refunds", post(refund))
        .route("/api/companies/{cid}/invoices/{id}/refunds/{refund}/resolve", post(resolve_refund))
        .route("/api/companies/{cid}/invoices/{id}/refunds/{refund}/reverse", post(reverse_refund))
        .route("/api/companies/{cid}/payments/sync", post(sync_all))
        .route("/api/companies/{cid}/payments/balance-sync", post(balance_sync))
}

/// The customer's side of an on-demand provider's stable link (no session: the link is the key).
pub fn public_routes() -> Router<AppState> {
    Router::new().route("/api/pay/{install}/{invoice}/{token}", get(pay_page).post(pay_start))
}

pub async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PaymentSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT payments_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, "companies-payments", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

fn mode(key: &Option<String>) -> Option<&'static str> {
    key.as_deref().map(|k| if k.starts_with("sk_test_") || k.starts_with("rk_test_") { "test" } else { "live" })
}

/// `on_demand`: Stripe links are Fiscenvo's pay page (a grant exists under the current `PLUGIN_KEY`).
async fn settings_out(st: &AppState, ctx: &CompanyCtx, s: &PaymentSettings) -> AppResult<Value> {
    Ok(json!({ "provider": s.provider, "has_secret_key": s.secret_key.is_some(), "mode": mode(&s.secret_key),
               "on_demand": stripe_on_demand(st, ctx).await? }))
}

/// Whether Stripe links of this company are on demand: a grant exists and `PLUGIN_KEY` is set.
async fn stripe_on_demand(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    if st.cfg.plugins.key.is_none() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM stripe_grants WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?)
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let s = load_settings(&st, &ctx).await?;
    Ok(Json(settings_out(&st, &ctx, &s).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<PaymentSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut current = load_settings(&st, &ctx).await?;
    let mut e = Errors::default();
    if !["none", "stripe"].contains(&req.provider.as_str()) {
        e.add("provider", "invalid");
    }
    if let Some(k) = &req.secret_key {
        let ok = ["sk_test_", "sk_live_", "rk_test_", "rk_live_"].iter().any(|p| k.starts_with(p)) && k.len() < 300;
        if !ok {
            e.add("secret_key", "invalid");
        }
    }
    if req.provider == "stripe" && req.secret_key.is_none() && current.secret_key.is_none() {
        e.add("secret_key", "required");
    }
    if req.provider == "stripe" && !st.cfg.url_allowed(&st.cfg.stripe_api_url) {
        e.add("provider", "residency_blocked");
    }
    e.finish()?;
    // A new key is tried first with a call the documented restricted-key permissions allow (read prices).
    if let (Some(k), "stripe") = (&req.secret_key, req.provider.as_str()) {
        let asked = [("limit", "1".to_string())];
        if let Err(e) = stripe(&st, k, reqwest::Method::GET, "/v1/prices", &asked, None).await {
            let message = match e {
                AppError::Api { message, .. } => message,
                _ => "Stripe did not accept this key".into(),
            };
            return Err(AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "stripe_key_rejected", message));
        }
    }
    current.provider = req.provider;
    if req.secret_key.is_some() {
        current.secret_key = req.secret_key;
    }
    // Stripe on demand needs the pay page to open the company without a member: a grant under PLUGIN_KEY,
    // made by an owner or admin in a session of their own (an API token leaves it as it is).
    let wants = current.provider == "stripe" && st.cfg.plugins.key.is_some();
    // Exclusive: this may rotate the key, and upgrading `begin`'s shared lock to `team::rotate`'s would deadlock.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    sqlx::query("UPDATE companies SET payments_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-payments", ctx.id, &current))
        .execute(&mut *tx)
        .await?;
    let rotated = if wants && ctx.auth.token.is_some() {
        false
    } else {
        crate::plugins::jobs::sync_company_grant(&mut tx, &st, &ctx, crate::plugins::jobs::Grant::Stripe, wants).await?
    };
    tx.commit().await?;
    let ctx = if rotated { CompanyCtx::load(&st, ctx.auth.clone(), ctx.id).await? } else { ctx };
    let out = settings_out(&st, &ctx, &current).await?;
    ctx.audit(
        &st.db,
        "payments.settings_updated",
        json!({ "provider": current.provider, "mode": mode(&current.secret_key), "on_demand": out["on_demand"] }),
    )
    .await;
    Ok(Json(out))
}

// ---------------------------------------------------------------------------
// Stripe API (form-encoded requests)
// ---------------------------------------------------------------------------

fn stripe_error(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "payment_error", message)
}

async fn stripe(
    st: &AppState,
    key: &str,
    method: reqwest::Method,
    path: &str,
    form: &[(&str, String)],
    idempotency: Option<&str>,
) -> AppResult<Value> {
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
        .finish();
    let get = method == reqwest::Method::GET;
    let url = if get {
        format!("{}{path}?{encoded}", st.cfg.stripe_api_url)
    } else {
        format!("{}{path}", st.cfg.stripe_api_url)
    };
    let mut req = st.outbound(method, &url)?.bearer_auth(key).timeout(std::time::Duration::from_secs(30));
    if !get {
        req = req.header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(encoded);
    }
    if let Some(k) = idempotency {
        req = req.header("Idempotency-Key", k);
    }
    let res = req.send().await.map_err(|e| stripe_error(format!("Stripe unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| stripe_error(format!("Stripe sent invalid JSON: {e}")))?;
    if status.is_success() && !v.is_object() {
        return Err(stripe_error("Stripe sent no answer"));
    }
    if !status.is_success() {
        let message = v["error"]["message"].as_str().unwrap_or("Stripe request failed").to_string();
        // Unknown to this key (another Stripe account or mode since): asking again never helps. A 400 or
        // 402 is Stripe refusing the request: nothing was made.
        let code = match (v["error"]["code"] == "resource_missing", status.as_u16()) {
            (true, _) => "payment_not_found",
            (_, 400 | 402) if v["error"].is_object() => "payment_refused",
            _ => "payment_error",
        };
        return Err(AppError::new(StatusCode::FAILED_DEPENDENCY, code, message));
    }
    Ok(v)
}

/// Currencies Stripe counts in thousandths (amounts must end in 0, as two-decimal ones do here).
const THREE_DECIMAL: [&str; 5] = ["BHD", "JOD", "KWD", "OMR", "TND"];

/// Decimals of a currency's minor unit at Stripe.
fn stripe_scale(currency: &str) -> u32 {
    if THREE_DECIMAL.contains(&currency.to_ascii_uppercase().as_str()) { 3 } else { 2 }
}

/// An amount in the currency's minor unit at Stripe; zero-decimal ones (JPY, KRW…) are refused for simplicity.
fn minor_units(amount: Decimal, currency: &str) -> AppResult<i64> {
    const ZERO_DECIMAL: [&str; 16] = [
        "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "UGX", "VND", "VUV", "XAF", "XOF", "XPF",
    ];
    if ZERO_DECIMAL.contains(&currency) {
        return Err(AppError::conflict("currency_unsupported", "Online payment is not available for this currency"));
    }
    (round2(amount) * Decimal::from(10i64.pow(stripe_scale(currency))))
        .trunc()
        .to_string()
        .parse()
        .map_err(|_| AppError::internal("amount overflow"))
}

fn require_stripe(s: &PaymentSettings) -> AppResult<&str> {
    match (&s.provider[..], &s.secret_key) {
        ("stripe", Some(k)) => Ok(k),
        _ => Err(AppError::conflict("payments_not_configured", "Set up online payments in Settings → Payments")),
    }
}

/// Switches off a Payment Link, or expires an open Checkout Session (an on-demand link's).
async fn deactivate(st: &AppState, key: &str, link_id: &str) {
    let done = if link_id.starts_with("cs_") {
        expire_session(st, key, link_id).await
    } else {
        let path = format!("/v1/payment_links/{link_id}");
        stripe(st, key, reqwest::Method::POST, &path, &[("active", "false".into())], None).await.map(|_| ())
    };
    if let Err(e) = done {
        tracing::warn!("could not switch off Stripe link {link_id}: {e:?}");
    }
}

/// Expires a Checkout Session. One that is not open any more (expired, or completed: the sync records it)
/// or unknown is fine; anything else (Stripe unreachable) is an error, as it may still be payable.
async fn expire_session(st: &AppState, key: &str, id: &str) -> AppResult<()> {
    let path = format!("/v1/checkout/sessions/{id}/expire");
    match stripe(st, key, reqwest::Method::POST, &path, &[], None).await {
        Ok(_) | Err(AppError::Api { code: "payment_refused" | "payment_not_found", .. }) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Creates a Stripe payment link for the amount currently due (replacing any previous link).
pub async fn create_for(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    create_with(st, ctx, id, None).await
}

/// `create_for` with Stripe (`None`) or a payment plugin (its install id, docs/PLUGINS.md).
pub async fn create_with(st: &AppState, ctx: &CompanyCtx, id: Uuid, plugin: Option<&str>) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let settings = load_settings(st, ctx).await?;
    let key = if plugin.is_none() { require_stripe(&settings)? } else { "" };
    if plugin.is_none() {
        st.outbound(reqwest::Method::GET, &st.cfg.stripe_api_url).map(drop)?; // data residency, also on demand
    }
    let mut s = invoices::load(st, ctx, id).await?;
    if !s.issued() || s.kind != "invoice" {
        return Err(AppError::conflict("conflict", "Only issued invoices can be paid online"));
    }
    // The current (or a retired) link may have been paid since the last sync: record that first. It also
    // fills in the provider of links retired before it was kept, before they are carried on below.
    sync_one(st, ctx, &mut s, true).await?;
    if let Some(customer) = s.doc.input.customer_id {
        crate::sanctions::hold_customer(st, ctx, customer).await?;
    }
    let due = s.doc.totals().due;
    if due <= Decimal::ZERO {
        return Err(AppError::conflict("nothing_due", "Nothing is due on this invoice"));
    }
    // The old link is switched off at Stripe only once the new one is saved (a refused save keeps it).
    let (mut retired, mut old_link) = (Vec::new(), None);
    if let Some(old) = s.doc.online_payment.as_mut() {
        if old.active {
            old.retire();
            old_link = (old.provider == "stripe").then(|| old.link_id.clone());
        }
        retired = std::mem::take(&mut old.retired);
    }
    let on_demand = match plugin {
        Some(install) => crate::plugins::payment_provider(st, ctx, install, Some(&s.doc.input.currency))
            .await?
            .manifest
            .provides
            .payment
            .is_some_and(|p| p.on_demand),
        // Refused now, not at the customer's click.
        None => minor_units(due, &s.doc.input.currency).is_ok() && stripe_on_demand(st, ctx).await?,
    };
    let token = if on_demand { crypto::hex(&crypto::random_bytes::<16>()) } else { String::new() };
    let (provider, link_id, url) = match plugin {
        Some(install) => {
            // The parsed form: two spellings of one install must be one provider for receipt identity.
            let parsed = install.parse::<Uuid>().map_err(|_| AppError::field("provider", "invalid"))?;
            if on_demand {
                // No session yet: each click on our link makes one for what is due then.
                (format!("plugin:{parsed}"), String::new(), pay_url(st, parsed, id, &token))
            } else {
                let (reference, url) = crate::plugins::payment_create(st, ctx, install, &s, due, None).await?;
                (format!("plugin:{parsed}"), reference, url)
            }
        }
        // Fiscenvo's pay page, under the company's id: each click opens a Checkout Session for what is due.
        None if on_demand => ("stripe".to_string(), String::new(), pay_url(st, ctx.id, id, &token)),
        None => {
            let (link_id, url) = stripe_link(st, key, &s, due).await?;
            ("stripe".to_string(), link_id, url)
        }
    };
    s.doc.online_payment = Some(OnlinePayment {
        provider: provider.clone(),
        link_id: link_id.clone(),
        url,
        amount: due,
        currency: s.doc.input.currency.clone(),
        active: true,
        created_at: rfc3339(OffsetDateTime::now_utc()),
        last_checked_at: None,
        retired,
        on_demand,
        token,
        ..Default::default()
    });
    if let Err(e) = invoices::save(st, ctx, &mut s).await {
        if provider == "stripe" && !on_demand {
            deactivate(st, key, &link_id).await; // never payable while the invoice does not know it
        }
        return Err(e);
    }
    if let Some(old) = old_link {
        switch_off(st, ctx, Some(old)).await;
    }
    ctx.audit(&st.db, "payments.link_created", json!({ "invoice_id": id, "provider": provider })).await;
    Ok(s)
}

/// The stable link of an on-demand provider's payment on an invoice (the web app's pay page): `install` is
/// the plugin's install, or the company for Stripe. Hex only: providers allow few characters in the
/// return addresses made from it.
fn pay_url(st: &AppState, install: Uuid, invoice: Uuid, token: &str) -> String {
    format!("{}/pay/{install}/{invoice}/{token}", st.cfg.public_url.trim_end_matches('/'))
}

/// A Stripe Checkout Session for `due` on the invoice (one payment, the amount computed here), back to
/// the pay page `back` when done or cancelled. Returns its id and address.
async fn stripe_session(st: &AppState, key: &str, s: &Stored, due: Decimal, back: &str) -> AppResult<(String, String)> {
    let cents = minor_units(due, &s.doc.input.currency)?;
    let seller = s.doc.seller.as_ref().map(|p| p.display_name().to_string()).unwrap_or_default();
    let number = s.number.clone().unwrap_or_default();
    let expires = (OffsetDateTime::now_utc() + STRIPE_SESSION).unix_timestamp();
    let mut form = vec![
        ("mode", "payment".to_string()),
        ("line_items[0][price_data][currency]", s.doc.input.currency.to_ascii_lowercase()),
        ("line_items[0][price_data][unit_amount]", cents.to_string()),
        (
            "line_items[0][price_data][product_data][name]",
            format!("Invoice {number} — {seller}").chars().take(250).collect(),
        ),
        ("line_items[0][quantity]", "1".into()),
        // Cards (with Apple Pay and Google Pay) settle before the session completes: a delayed method
        // (a bank debit) completes it unpaid, and the next click would let a second payment through.
        ("payment_method_types[0]", "card".into()),
        ("client_reference_id", s.id.to_string()),
        ("metadata[invoice_id]", s.id.to_string()),
        ("metadata[invoice_number]", number),
        ("payment_intent_data[metadata][invoice_id]", s.id.to_string()),
        ("expires_at", expires.to_string()),
        ("success_url", format!("{back}?result=success")),
        ("cancel_url", format!("{back}?result=cancel")),
    ];
    if let Some(email) = s.doc.customer.as_ref().and_then(|c| c.data.email.clone()).filter(|e| !e.is_empty()) {
        form.push(("customer_email", email));
    }
    let session = stripe(st, key, reqwest::Method::POST, "/v1/checkout/sessions", &form, None).await?;
    match (session["id"].as_str(), session["url"].as_str()) {
        (Some(id), Some(url)) => Ok((id.into(), url.into())),
        _ => Err(stripe_error("Stripe returned no checkout session")),
    }
}

/// A Stripe payment link (price and link) for `due` on the invoice.
async fn stripe_link(st: &AppState, key: &str, s: &Stored, due: Decimal) -> AppResult<(String, String)> {
    let currency = s.doc.input.currency.to_ascii_lowercase();
    let cents = minor_units(due, &s.doc.input.currency)?;
    let seller = s.doc.seller.as_ref().map(|p| p.display_name().to_string()).unwrap_or_default();
    let number = s.number.clone().unwrap_or_default();
    let price = stripe(
        st,
        key,
        reqwest::Method::POST,
        "/v1/prices",
        &[
            ("currency", currency.clone()),
            ("unit_amount", cents.to_string()),
            ("product_data[name]", format!("Invoice {number} — {seller}").chars().take(250).collect()),
        ],
        None,
    )
    .await?;
    let price_id = price["id"].as_str().ok_or_else(|| stripe_error("Stripe returned no price id"))?;
    let link = stripe(
        st,
        key,
        reqwest::Method::POST,
        "/v1/payment_links",
        &[
            ("line_items[0][price]", price_id.to_string()),
            ("line_items[0][quantity]", "1".into()),
            ("restrictions[completed_sessions][limit]", "1".into()),
            ("metadata[invoice_number]", number.clone()),
            ("metadata[invoice_uuid]", s.doc.uuid.map(|u| u.to_string()).unwrap_or_default()),
            ("after_completion[type]", "hosted_confirmation".into()),
            (
                "after_completion[hosted_confirmation][custom_message]",
                format!("Thank you. Payment for invoice {number} was received."),
            ),
        ],
        None,
    )
    .await?;
    match (link["id"].as_str(), link["url"].as_str()) {
        (Some(link_id), Some(url)) => Ok((link_id.into(), url.into())),
        _ => Err(stripe_error("Stripe returned no payment link")),
    }
}

/// Optional body `{ "provider": "<plugin install id>" }`; empty or `{}` is Stripe.
async fn create_link(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    let req: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body).map_err(|_| AppError::bad_request("Invalid JSON"))?
    };
    let provider = req["provider"].as_str().map(str::trim).filter(|p| !p.is_empty() && *p != "stripe");
    let plugin = provider.map(|p| p.strip_prefix("plugin:").unwrap_or(p));
    Ok(Json(create_with(&st, &ctx, id, plugin).await?.to_json(None)))
}

async fn remove_link(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut s = invoices::load(&st, &ctx, id).await?;
    let Some(link) = s.doc.online_payment.as_mut().filter(|o| o.active) else { return Ok(Json(s.to_json(None))) };
    link.retire();
    let link_id = (link.provider == "stripe").then(|| link.link_id.clone());
    invoices::save(&st, &ctx, &mut s).await?; // first: a refused save must leave the link working
    switch_off(&st, &ctx, link_id).await;
    ctx.audit(&st.db, "payments.link_deactivated", json!({ "invoice_id": id })).await;
    Ok(Json(s.to_json(None)))
}

/// Records receipts from the current link and any earlier links still being reconciled.
/// Returns how many payments were added. `force = false` checks at most once a minute per invoice;
/// `force = true` (before a new link is offered) also fails, after recording what it found, while an
/// earlier link could not be checked, so the amount due is never taken from an inconclusive check. An
/// active Stripe link that cannot be read fails it either way, also after recording what the others found.
/// A visit (`force = false`) asks and captures nothing while the company's automatic work is paused.
pub async fn sync_one(st: &AppState, ctx: &CompanyCtx, s: &mut Stored, force: bool) -> AppResult<usize> {
    let before = (s.doc.online_payment.clone(), s.doc.payments.len());
    let Some(link) = s.doc.online_payment.as_mut() else { return Ok(0) };
    link.fill_providers();
    let link = link.clone();
    // (provider, link id): each link is checked with the provider that made it; link ids and receipt
    // references are only unique per provider.
    let mut links: Vec<(String, String)> =
        link.retired.iter().map(|r| (r.provider.clone(), r.link_id.clone())).collect();
    // An on-demand link has no session to check before its first click.
    if link.active && !link.link_id.is_empty() {
        links.push((link.provider.clone(), link.link_id.clone()));
    }
    if links.is_empty() {
        return Ok(0);
    }
    let recent = link
        .last_checked_at
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|t| (OffsetDateTime::now_utc() - t).whole_seconds() < 60);
    if !force && (recent || crate::registry::paused(&st.db, ctx.id).await?) {
        return Ok(0);
    }
    // Paid (or authorised) receipts, from Stripe or a plugin.
    let started = OffsetDateTime::now_utc();
    let mut found: Vec<Receipt> = Vec::new();
    let (mut unread, mut gone, mut finished) = (HashSet::new(), HashSet::new(), HashSet::new());
    // An unread link that may still have been paid: a new link must wait for it.
    let mut inconclusive = false;
    // A provider or receipt error, returned once what the other links reported is saved.
    let mut failed = None;
    // The active on-demand session ended at the provider (rejected, expired…): never offered again.
    let mut closed = false;
    // What the first failed check said, shown to staff until a check succeeds.
    let mut problem: Option<String> = None;
    let mut currency_mismatch = 0usize;
    let said = |e: &AppError| match e {
        AppError::Api { message, .. } => message.clone(),
        _ => "The payment provider could not be checked".to_string(),
    };
    let stripe_key = if links.iter().any(|(p, _)| !p.starts_with("plugin:")) {
        require_stripe(&load_settings(st, ctx).await?).ok().map(str::to_string)
    } else {
        None
    };
    if stripe_key.is_none() && links.iter().all(|(p, _)| !p.starts_with("plugin:")) {
        return Ok(0); // Stripe switched off and nothing else to ask
    }
    for (provider, link_id) in links {
        if let Some(install) = provider.strip_prefix("plugin:") {
            match crate::plugins::payment_status(st, ctx, install, &link_id, &s.doc.input.currency).await {
                Ok((status, ..)) if status == "partially_captured" => {
                    // The final captured amount is not known yet. Reopening checkout for the
                    // whole balance could charge the customer twice.
                    inconclusive = true;
                    problem.get_or_insert_with(|| "A partial capture awaits settlement at the provider".into());
                    unread.insert((provider, link_id));
                }
                Ok((status, paid, settlement)) => {
                    let terminal = matches!(
                        status.as_str(),
                        "expired" | "cancelled" | "canceled" | "rejected" | "closed" | "voided" | "declined" | "failed"
                    );
                    if terminal || paid.as_ref().is_some_and(|p| !p.3) {
                        finished.insert((provider.clone(), link_id.clone()));
                    }
                    closed |= link.on_demand
                        && terminal
                        && paid.is_none()
                        && (&provider, &link_id) == (&link.provider, &link.link_id);
                    found.extend(paid.map(|(reference, amount, date, authorized)| Receipt {
                        payout: if authorized {
                            None
                        } else {
                            payout(&settlement, &s.doc.input.currency, amount, &date)
                        },
                        provider: provider.clone(),
                        link: link_id.clone(),
                        reference,
                        amount,
                        date,
                        authorized,
                    }))
                }
                Err(e) => {
                    tracing::warn!("payments: plugin link {link_id} of invoice {} not checked: {e:?}", s.id);
                    // A plugin switched off or uninstalled is the admin's choice and must not block the
                    // invoice; its links are checked again once it runs.
                    let off = matches!(e, AppError::Validation(_) | AppError::Api { code: "provider_unavailable", .. });
                    inconclusive |= !off;
                    if !off {
                        problem.get_or_insert_with(|| said(&e));
                    }
                    unread.insert((provider, link_id));
                }
            }
            continue;
        }
        // Stripe switched off is the admin's choice too: its links wait until it is set up again.
        let Some(key) = stripe_key.as_deref() else {
            unread.insert((provider, link_id));
            continue;
        };
        // The charge is expanded: a payment is dated when it was paid, not when its session opened.
        let checked = if link_id.starts_with("cs_") {
            // An on-demand click's Checkout Session.
            let path = format!("/v1/checkout/sessions/{link_id}");
            let asked = [("expand[]", "payment_intent.latest_charge".to_string())];
            stripe(st, key, reqwest::Method::GET, &path, &asked, None).await.map(|v| vec![v])
        } else {
            let asked = [
                ("payment_link", link_id.clone()),
                ("status", "complete".into()),
                ("limit", "100".into()),
                ("expand[]", "data.payment_intent.latest_charge".into()),
            ];
            let list = stripe(st, key, reqwest::Method::GET, "/v1/checkout/sessions", &asked, None).await;
            list.map(|v| v["data"].as_array().cloned().unwrap_or_default())
        };
        match checked {
            Ok(sessions) => {
                let current = (&provider, &link_id) == (&link.provider, &link.link_id);
                closed |= link.on_demand
                    && current
                    && sessions.iter().any(|x| x["status"] != "open" && x["payment_status"] != "paid");
                for session in &sessions {
                    match stripe_paid(session, &s.doc.input.currency) {
                        Ok(Some((reference, amount, date))) => found.push(Receipt {
                            provider: "stripe".into(),
                            link: link_id.clone(),
                            reference,
                            amount,
                            date,
                            authorized: false,
                            payout: None,
                        }),
                        Ok(None) => {}
                        Err(actual) => {
                            let got = actual
                                .as_deref()
                                .map(str::to_ascii_uppercase)
                                .unwrap_or_else(|| "an unknown currency".into());
                            tracing::warn!(
                                "payments: Stripe session for link {link_id} of invoice {} paid in {got}, expected {}; not recorded",
                                s.id,
                                s.doc.input.currency
                            );
                            let why = format!(
                                "Stripe recorded a payment in {got} for this {} invoice; reconcile it manually.",
                                s.doc.input.currency
                            );
                            problem.get_or_insert_with(|| why.clone());
                            failed.get_or_insert_with(|| AppError::conflict("payment_currency_mismatch", why));
                            inconclusive = true;
                            unread.insert((provider.clone(), link_id.clone()));
                            currency_mismatch += 1;
                        }
                    }
                }
            }
            Err(e) if link.active && (&provider, &link_id) == (&link.provider, &link.link_id) => {
                problem.get_or_insert_with(|| said(&e));
                failed = Some(e)
            }
            // A retired link Stripe no longer knows (another account or mode since) is never readable
            // again: stop asking, and leave it to the audit trail for reconciliation.
            Err(AppError::Api { code: "payment_not_found", .. }) => {
                tracing::warn!("payments: retired link {link_id} of invoice {} is unknown to Stripe", s.id);
                gone.insert((provider, link_id));
            }
            Err(e) => {
                tracing::warn!("payments: retired link {link_id} of invoice {} not checked: {e:?}", s.id);
                problem.get_or_insert_with(|| said(&e));
                inconclusive = true;
                unread.insert((provider, link_id));
            }
        }
    }
    // A receipt is recorded once per provider, whichever link it came through. Payments without a provider
    // (manual ones, and online ones recorded before it was kept) match any provider's reference.
    let mut known: HashSet<(Option<String>, String)> = s
        .doc
        .payments
        .iter()
        .filter_map(|p| Some((p.provider.as_deref().map(canonical_provider), p.reference.clone()?)))
        .collect();
    // Receipts stored without a provider (manual ones, online ones from before it was kept) are the same
    // receipt only for the same amount: a smaller manual entry must not hide a larger collected payment.
    let unattributed: HashSet<(String, Decimal)> = s
        .doc
        .payments
        .iter()
        .filter(|p| p.provider.is_none())
        .filter_map(|p| Some((p.reference.clone()?, p.amount)))
        .collect();
    let (mut added, mut over, mut misdated) = (Vec::new(), 0, 0);
    // A charge dated in a closed period (its return filed before the sync saw it) is booked on the first open
    // day after it, as a refund confirmed then is: the filed period's books stay as they were filed.
    let locked = if found.is_empty() { Vec::new() } else { crate::filings::filed_vat_periods(&st.db, ctx.id).await? };
    // From its switch date a provider's receipts go to its clearing account (B062), paid out net of fees later.
    let clearing = if found.is_empty() { None } else { Some(crate::bank::Clearing::load(st, ctx).await?) };
    // A plugin reports dates itself: as for a manual payment, after any import cut-over (the opening
    // balance holds what came before), and from the issue date to today.
    let issued = crate::validate::parse_date(&s.doc.input.issue_date);
    let date_ok = |d: &str| {
        crate::validate::parse_date(d).is_some_and(|d| {
            s.imported.is_none_or(|c| d > c) && issued.is_none_or(|i| d >= i) && d <= invoices::today()
        })
    };
    let was_paid = !found.is_empty() && s.payment_status(&s.doc.totals()) == "paid";
    for Receipt { provider, link, reference, mut amount, mut date, authorized, payout } in found {
        let provider = canonical_provider(&provider);
        let plugin = provider.starts_with("plugin:");
        if reference.is_empty()
            || unattributed.contains(&(reference.clone(), amount))
            || !known.insert((Some(provider.clone()), reference.clone()))
        {
            continue;
        }
        if date.is_empty() {
            // The provider gives no date (Adyen): the UAE date of this check, which sees it paid and records it.
            date = invoices::today().to_string();
        }
        // Check the actual receipt before capture or a move to the next open day.
        // Leave this link for reconciliation without losing the other links' payments.
        if let Some(day) = crate::validate::parse_date(&date)
            && let Err(error) = invoices::check_receipt_date(st, ctx, s, day, amount).await
        {
            let why = if s.imported.is_some_and(|cut| day <= cut) {
                "This receipt is on or before the import cut-over. Check the opening balance."
            } else {
                "This receipt predates the tax point. Record an advance and correct the invoice before matching it."
            };
            problem.get_or_insert_with(|| why.to_string());
            failed.get_or_insert(error);
            unread.insert((provider, link));
            misdated += 1;
            continue;
        }
        if plugin && !date_ok(&date) {
            tracing::warn!(
                "payments: plugin payment {reference} on invoice {} has a date out of range; not recorded",
                s.id
            );
            misdated += 1;
            continue;
        }
        // A plugin reports amounts itself: never more than is still owed. A fixed link may ask for retention that is
        // released on a later day.
        if plugin && amount > s.doc.totals_on(time::Date::MAX).due {
            tracing::warn!(
                "payments: plugin payment {reference} on invoice {} exceeds the amount due; not recorded",
                s.id
            );
            over += 1;
            continue;
        }
        if let (Some(install), true) = (provider.strip_prefix("plugin:"), authorized) {
            // Only authorised, the money is still the customer's: on hold for a sanctions match, it is not taken.
            if let Some(customer) = s.doc.input.customer_id
                && crate::sanctions::on_hold(st, ctx, customer).await?
            {
                inconclusive = true;
                unread.insert((provider, link));
                continue;
            }
            // Captured only now that it passed the checks: never more than is due. Until it is, the
            // amount stays due and no new link or session is offered (a second payment).
            let currency = &s.doc.input.currency;
            match crate::plugins::payment_capture(st, ctx, install, &reference, amount, currency).await {
                Ok(Some((_, a, d))) if a <= amount && (d.is_empty() || date_ok(&d)) => {
                    (amount, date) = (a, if d.is_empty() { date } else { d })
                }
                other => {
                    tracing::warn!("payments: plugin payment {reference} of invoice {} not captured: {other:?}", s.id);
                    inconclusive = true;
                    unread.insert((provider, link));
                    continue;
                }
            }
        }
        let (rate, rate_missing) = if let Some(d) = crate::validate::parse_date(&date) {
            date = crate::filings::first_open_day(&locked, d).to_string();
            crate::fx::payment_rate(st, ctx, &s.doc.input.currency, d).await
        } else {
            (None, None)
        };
        let id = Uuid::now_v7();
        let account = clearing.as_ref().and_then(|c| c.code(&provider, &date));
        s.doc.payments.push(Payment {
            id,
            date,
            amount,
            method: "54".into(),
            reference: Some(reference),
            online: true,
            provider: Some(provider),
            payout: payout.map(Box::new),
            applied_with: None,
            account,
            rate,
            rate_missing,
            deposit: None,
            cheque: None,
            reverse_settlement: false,
            voucher: None,
            voucher_balance: None,
        });
        added.push(id);
    }
    if let Some(l) = s.doc.online_payment.as_mut() {
        // A failed or inconclusive read is not a check: the next open asks again at once.
        if failed.is_none() && !inconclusive {
            l.last_checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
        }
        if closed {
            l.end_session();
        }
        l.last_error = problem;
        // Forgotten only after a read that started once its payment window had closed.
        l.retired.retain(|r| {
            let key = (r.provider.clone(), r.link_id.clone());
            // Keep the first day for additional receipts even after a paid answer. A plugin
            // link can remain payable for weeks, so a pending answer extends that window.
            !gone.contains(&key)
                && (retired_recently(r, started)
                    || unread.contains(&key)
                    || (r.provider.starts_with("plugin:") && !finished.contains(&key)))
        });
    }
    // The amount due changed (or the link was paid): switch off a link that no longer matches it.
    let stale = retire_stale_link(s);
    // Nothing found and nothing to note (e.g. the provider could not be read): no write, so opening the
    // invoice during an outage does not keep bumping its revision under other writers.
    if stale.is_some() || (s.doc.online_payment.clone(), s.doc.payments.len()) != before {
        let mut tx = ctx.begin(&st.db).await?;
        invoices::save_in(&mut tx, ctx, &mut [&mut *s]).await?;
        if !added.is_empty() {
            let details = json!({ "invoice_id": s.id, "count": added.len() });
            ctx.audit_tx(&mut tx, "payments.online_recorded", details).await?;
            invoices::queue_payments(st, &mut tx, ctx, s, &added, was_paid).await?;
            if overpaid(s) > Decimal::ZERO {
                // Money Stripe took beyond the total (a link paid after a manual payment): recorded, as it is in
                // the bank, and left as a credit on the customer to refund (owners and admins are emailed).
                ctx.audit_tx(&mut tx, "payments.overpaid", json!({ "invoice_id": s.id })).await?;
            }
        }
        tx.commit().await?;
        invoices::touch_portals(st, ctx, &[&mut *s]).await;
    }
    switch_off(st, ctx, stale).await;
    if !gone.is_empty() {
        // Provider link ids are identifiers, not amounts or names: they let an accountant reconcile them.
        let links: Vec<&String> = gone.iter().map(|(_, l)| l).collect();
        let event = json!({ "invoice_id": s.id, "count": gone.len(), "links": links });
        ctx.audit(&st.db, "payments.link_unreadable", event).await;
    }
    if over > 0 {
        // Money the provider took beyond what is due: left for the admin to reconcile and refund.
        ctx.audit(&st.db, "payments.overpayment_skipped", json!({ "invoice_id": s.id, "count": over })).await;
    }
    if misdated > 0 {
        ctx.audit(&st.db, "payments.misdated_skipped", json!({ "invoice_id": s.id, "count": misdated })).await;
    }
    if currency_mismatch > 0 {
        ctx.audit(
            &st.db,
            "payments.currency_mismatch_skipped",
            json!({ "invoice_id": s.id, "count": currency_mismatch }),
        )
        .await;
    }
    if let Some(e) = failed {
        // A replacement link must wait for the active link's check; a plain sync still reports what it saved.
        if force || added.is_empty() {
            return Err(e);
        }
        tracing::warn!("payments: active link of invoice {} not checked: {e:?}", s.id);
    }
    if force && inconclusive {
        return Err(stripe_error("An earlier payment link of this invoice could not be checked; try again shortly"));
    }
    Ok(added.len())
}

/// Optional settlement information for exporting a clearing statement. It is
/// never authority to move money or charge VAT on the difference.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Payout {
    pub date: String,
    pub net: Decimal,
    pub reference: Option<String>,
}

pub(crate) fn payout(v: &Value, currency: &str, gross: Decimal, paid: &str) -> Option<Payout> {
    let p: Payout = serde_json::from_value(v.clone()).ok()?;
    if v["currency"].as_str()?.eq_ignore_ascii_case(currency)
        && crate::validate::parse_date(&p.date)? >= crate::validate::parse_date(paid)?
        && p.net > Decimal::ZERO
        && p.net <= gross
        && p.net.normalize().scale() <= 2
        && p.reference
            .as_ref()
            .is_none_or(|r| !r.is_empty() && r.len() <= 100 && r.bytes().all(|b| b.is_ascii_graphic()))
    {
        Some(p)
    } else {
        None
    }
}

/// A payment found at a provider: the provider and link it came through, its reference, amount and date,
/// and whether it waits for a capture (an on-demand plugin's authorised payment).
struct Receipt {
    provider: String,
    link: String,
    reference: String,
    amount: Decimal,
    date: String,
    authorized: bool,
    payout: Option<Payout>,
}

/// One spelling per provider: plugin install ids as parsed UUIDs (links stored before this used the
/// caller's spelling).
fn canonical_provider(p: &str) -> String {
    match p.strip_prefix("plugin:").and_then(|i| i.parse::<Uuid>().ok()) {
        Some(install) => format!("plugin:{install}"),
        None => p.to_string(),
    }
}

/// A paid Checkout Session as (payment reference, amount, date in UAE time), or `Err(actual_currency)` when a paid
/// session's currency is missing or does not match `expected_currency` (case-insensitive, e.g. Stripe Adaptive Pricing
/// presenting another currency). The date is the charge's (when it was paid) when the payment intent is expanded, else
/// the session's; the amount is kept at the invoices' two decimals (thousandths currencies end in 0).
fn stripe_paid(session: &Value, expected_currency: &str) -> Result<Option<(String, Decimal, String)>, Option<String>> {
    if session["payment_status"] != "paid" {
        return Ok(None);
    }
    let currency = session["currency"].as_str().map(str::trim).filter(|c| !c.is_empty());
    if !currency.is_some_and(|c| c.eq_ignore_ascii_case(expected_currency)) {
        return Err(currency.map(str::to_string));
    }
    let intent = &session["payment_intent"];
    let reference = intent.as_str().or(intent["id"].as_str()).or(session["id"].as_str()).unwrap_or_default();
    let paid_at = intent["latest_charge"]["created"]
        .as_i64()
        .or(session["created"].as_i64())
        .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
        .map(|t| t.to_offset(time::macros::offset!(+4)).date().to_string())
        .unwrap_or_else(|| invoices::today().to_string());
    let scale = stripe_scale(expected_currency);
    Ok(Some((
        reference.to_string(),
        round2(Decimal::new(session["amount_total"].as_i64().unwrap_or(0), scale)),
        paid_at,
    )))
}

/// What was paid on an invoice beyond its total and not refunded to the customer yet (a credit on them).
pub fn overpaid(s: &Stored) -> Decimal {
    if s.kind != "invoice" {
        return Decimal::ZERO;
    }
    let t = s.doc.totals();
    round2((t.paid - t.tax_inclusive).max(Decimal::ZERO))
}

/// Removing a payment must leave enough receipts for both paid and pending overpayment refunds.
pub fn ensure_refunds_covered(s: &Stored) -> AppResult<()> {
    let refunds = s.doc.online_refunds.iter().filter(|r| r.credit_note_id.is_none() && r.status != "failed");
    if refunds.clone().next().is_none() {
        return Ok(());
    }
    let pending: Decimal = refunds.filter(|r| r.status == "pending").map(|r| r.amount).sum();
    let t = s.doc.totals();
    if t.paid - t.tax_inclusive < pending {
        return Err(AppError::conflict(
            "overpayment_refunded",
            "This payment cannot be removed: part of what was paid on this invoice was refunded to the customer as an overpayment",
        ));
    }
    Ok(())
}

/// Asked by the dashboard and the invoice list on every visit, so it is automatic work.
async fn sync_all(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    if crate::registry::paused(&st.db, ctx.id).await? {
        return Ok(Json(json!({ "recorded": 0, "skipped": "restored" })));
    }
    let mut recorded = 0;
    for mut s in invoices::load_all(&st, &ctx).await? {
        if s.doc.online_payment.as_ref().is_some_and(|o| o.active || !o.retired.is_empty()) {
            recorded += sync_one(&st, &ctx, &mut s, false).await.unwrap_or_else(|e| {
                tracing::warn!("payment sync failed for invoice {}: {e:?}", s.id);
                0
            });
        }
        if s.doc.online_refunds.iter().any(asked_again) {
            if let Err(e) = sync_refunds(&st, &ctx, s.id).await {
                tracing::warn!("refund check failed for invoice {}: {e:?}", s.id);
            }
        }
    }
    Ok(Json(json!({ "recorded": recorded })))
}

// ---------------------------------------------------------------------------
// Refunds to the original payment
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct RefundIn {
    payment_id: Option<Uuid>,
    amount: Decimal,
    /// The caller's key for this refund: sending it again never refunds twice (a new one by default).
    refund_id: Option<Uuid>,
}

/// The invoice an issued credit note corrects.
fn corrected(cn: &Stored) -> Option<Uuid> {
    let original = cn.doc.input.credit_note.as_ref().and_then(|c| c.original_invoice_id);
    original.filter(|_| cn.issued() && cn.kind == "credit_note")
}

/// The invoice whose online payment a refund comes from, and the credit note it is booked on: an issued
/// credit note refunds the invoice it corrects; an issued invoice refunds what was paid beyond its total.
fn refund_target(s: &Stored) -> Option<(Uuid, Option<Uuid>)> {
    if s.issued() && s.kind == "invoice" {
        return Some((s.id, None));
    }
    corrected(s).map(|inv| (inv, Some(s.id)))
}

/// `POST …/invoices/:id/refunds`: refunds `amount` of an online payment to where it came from (the card,
/// the wallet), through the provider that took it. On an issued credit note, a payment of the invoice it
/// corrects (recorded on the credit note once the provider confirms it); on an issued invoice, what was
/// paid beyond its total (an overpayment: no credit note, no sales or VAT change).
async fn refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RefundIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let doc = invoices::load(&st, &ctx, id).await?;
    let (inv, cn) = refund_target(&doc).ok_or_else(|| {
        AppError::conflict("conflict", "Only an issued invoice or a credit note for one can refund an online payment")
    })?;
    // One refund at a time per invoice (and no check of one meanwhile): together they never exceed what
    // each payment took, and a provider is never asked about one refund twice at once.
    let lease = crate::try_lock(&st.db, &format!("refund:{inv}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "A refund of this invoice is being made; try again"))?;
    let done = start_refund(&st, &ctx, cn, inv, req).await;
    lease.release().await;
    done?;
    refund_json(&st, &ctx, id, inv, cn).await
}

/// The document with its refunds through a provider (kept on the invoice that holds the payments): a
/// credit note's own, or all of the invoice's.
async fn refund_json(st: &AppState, ctx: &CompanyCtx, id: Uuid, inv: Uuid, cn: Option<Uuid>) -> AppResult<Json<Value>> {
    let mut out = invoices::load(st, ctx, id).await?.to_json(None);
    if cn.is_some() {
        let refunds = invoices::load(st, ctx, inv).await?.doc.online_refunds;
        out["online_refunds"] = json!(refunds.iter().filter(|r| r.credit_note_id == cn).collect::<Vec<_>>());
    }
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ResolveIn {
    /// `refunded` (the provider's dashboard shows it) or `not_refunded`.
    outcome: String,
    /// The provider's refund reference and the date it was made (`refunded` only).
    reference: String,
    date: String,
    note: String,
}

/// `POST …/invoices/:id/refunds/:refund/resolve`: an owner or admin closes a refund that stayed pending
/// for a day (its provider cannot tell whether it happened) after checking the provider's dashboard.
/// `refunded` records it like a confirmed one, with the provider's reference and date; `not_refunded`
/// fails it, releasing the credit it held. Either way it is never asked about again (its refund id is
/// spent: the same request again changes nothing).
async fn resolve_refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, rid)): Path<(Uuid, Uuid, Uuid)>,
    Input(req): Input<ResolveIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let doc = invoices::load(&st, &ctx, id).await?;
    let (inv, cn) = refund_target(&doc).ok_or_else(AppError::not_found)?;
    let (note, reference) = (req.note.trim(), req.reference.trim());
    let mut e = Errors::default();
    e.text("note", note, 1, 500);
    let refunded = match req.outcome.as_str() {
        "refunded" => true,
        "not_refunded" => false,
        _ => {
            e.add("outcome", "invalid");
            false
        }
    };
    let date = crate::validate::parse_date(&req.date);
    if refunded {
        e.text("reference", reference, 1, 200);
        // As a manual refund: after any import cut-over, and not in the future.
        if !date.is_some_and(|d| doc.imported.is_none_or(|c| d > c) && d <= invoices::today()) {
            e.add("date", "invalid_date");
        }
    }
    e.finish()?;
    if let (true, Some(d)) = (refunded, date) {
        // The refund is booked on the date given: never into a VAT period already filed.
        crate::filings::ensure_unlocked(&st.db, ctx.id, d).await?;
    }
    let lease = crate::try_lock(&st.db, &format!("refund:{inv}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "A refund of this invoice is being made; try again"))?;
    let done = async {
        let stored = invoices::load(&st, &ctx, inv).await?.doc.online_refunds;
        let mut r =
            stored.into_iter().find(|r| r.id == rid && r.credit_note_id == cn).ok_or_else(AppError::not_found)?;
        if r.status != "pending" {
            return Err(AppError::conflict("not_pending", "This refund is not pending any more"));
        }
        let made = OffsetDateTime::parse(&r.created_at, &time::format_description::well_known::Rfc3339);
        let made = made.map_err(|_| AppError::internal("refund without a creation time"))?;
        if OffsetDateTime::now_utc() - made < time::Duration::days(1) {
            return Err(AppError::conflict("too_early", "The provider may still answer: wait a day after the refund"));
        }
        // Not before the refund was asked for (UAE date).
        if refunded && date.is_some_and(|d| d < made.to_offset(time::macros::offset!(+4)).date()) {
            return Err(AppError::field("date", "invalid_date"));
        }
        (r.status, r.note) = (if refunded { "refunded" } else { "failed" }.into(), Some(note.to_string()));
        if refunded {
            r.reference = Some(reference.to_string());
        }
        store_refund(&st, &ctx, inv, &r, Some(&req.date)).await
    }
    .await;
    lease.release().await;
    done?;
    let outcome = if refunded { "refunded" } else { "not_refunded" };
    let ids = json!({ "credit_note_id": cn, "invoice_id": inv, "refund_id": rid, "outcome": outcome });
    ctx.audit(&st.db, "payments.refund_resolved", ids).await;
    refund_json(&st, &ctx, id, inv, cn).await
}

/// `POST …/invoices/:id/refunds/:refund/reverse`: an owner or admin takes a refund the provider returned
/// (`returned_at`) back out of the books, on today's date (the first open day): the money is in the provider's balance
/// again and the customer's credit is open, to be refunded another way. Never done by itself: only a person knows
/// whether the customer was paid meanwhile. Asking twice changes nothing.
async fn reverse_refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id, rid)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    crate::integrations::require_full_scope(&ctx.auth)?;
    let doc = invoices::load(&st, &ctx, id).await?;
    let (inv_id, cn_id) = refund_target(&doc).ok_or_else(AppError::not_found)?;
    let work = async {
        let mut inv = invoices::load(&st, &ctx, inv_id).await?;
        let refunds = &mut inv.doc.online_refunds;
        let at = refunds.iter().position(|r| r.id == rid && r.credit_note_id == cn_id);
        let at = at.ok_or_else(AppError::not_found)?;
        if refunds.iter().any(|x| x.reverses == Some(rid)) {
            return Ok(());
        }
        let r = &mut refunds[at];
        if r.returned_at.is_none() || r.status != "refunded" {
            return Err(AppError::conflict("not_returned", "The payment provider did not return this refund"));
        }
        let date = confirmed_on(&st, &ctx, invoices::today()).await?;
        // Both stay at the rate it was booked at: a rate of its day found later (`fx::fill_missing`) would move only
        // the one whose period is open.
        r.rate_missing = None;
        let mut back = OnlineRefund {
            id: Uuid::now_v7(),
            amount: -r.amount,
            date: cn_id.is_none().then(|| date.clone()),
            created_at: rfc3339(OffsetDateTime::now_utc()),
            reverses: Some(rid),
            returned_at: None,
            recorded: None,
            note: None,
            ..r.clone()
        };
        let recorded = r.recorded;
        let (action, ids) =
            ("payments.refund_reversed", json!({ "credit_note_id": cn_id, "invoice_id": inv_id, "refund_id": rid }));
        match cn_id {
            Some(c) => {
                let mut cn = invoices::load(&st, &ctx, c).await?;
                let paid = cn.doc.payments.iter_mut().find(|p| Some(p.id) == recorded);
                let paid = paid.ok_or_else(|| AppError::conflict("conflict", "The refund is no longer recorded"))?;
                paid.rate_missing = None;
                let paid = paid.clone();
                let pid = Uuid::now_v7();
                cn.doc.payments.push(Payment {
                    id: pid,
                    date,
                    amount: -paid.amount,
                    reverse_settlement: true,
                    voucher: None,
                    voucher_balance: None,
                    ..paid
                });
                back.recorded = Some(pid);
                inv.doc.online_refunds.push(back);
                invoices::save_with(&st, &ctx, &mut [&mut inv, &mut cn], action, ids).await
            }
            None => {
                inv.doc.online_refunds.push(back);
                invoices::save_with(&st, &ctx, &mut [&mut inv], action, ids).await
            }
        }
    };
    crate::with_lease(&st.db, &format!("refund:{inv_id}"), work)
        .await?
        .ok_or_else(|| AppError::conflict("busy", "A refund of this invoice is being made; try again"))??;
    refund_json(&st, &ctx, id, inv_id, cn_id).await
}

async fn start_refund(
    st: &AppState,
    ctx: &CompanyCtx,
    cn_id: Option<Uuid>,
    inv_id: Uuid,
    req: RefundIn,
) -> AppResult<()> {
    let mut inv = invoices::load(st, ctx, inv_id).await?;
    let mut cn = match cn_id {
        Some(c) => Some(invoices::load(st, ctx, c).await?),
        None => None,
    };
    let currency = inv.doc.input.currency.clone();
    let id = req.refund_id.unwrap_or_else(Uuid::now_v7);
    if let Some(r) = inv.doc.online_refunds.iter().find(|r| r.id == id) {
        // The same request again: no second refund. A pending one is asked about again.
        if r.credit_note_id != cn_id {
            return Err(AppError::field("refund_id", "invalid"));
        }
        let mut r = r.clone();
        if r.status == "pending" && ask_refund(st, ctx, &currency, None, &mut r, true).await? {
            store_refund(st, ctx, inv_id, &r, None).await?;
        }
        return Ok(());
    }
    let receipt =
        inv.doc.payments.iter().find(|p| Some(p.id) == req.payment_id && p.online && p.applied_with.is_none());
    let Some((receipt, provider, reference)) =
        receipt.and_then(|p| Some((p, canonical_provider(p.provider.as_deref()?), p.reference.clone()?)))
    else {
        return Err(AppError::field("payment_id", "invalid"));
    };
    if inv.kind != "invoice" || cn.as_ref().is_some_and(|c| c.doc.input.currency != currency) {
        return Err(AppError::conflict(
            "currency_mismatch",
            "The credit note and the invoice are in different currencies",
        ));
    }
    if let Some(customer) = inv.doc.input.customer_id {
        crate::sanctions::hold_customer(st, ctx, customer).await?; // before the provider is asked
    }
    // Never more than the payment took less its other refunds, nor than the credit left (on the credit
    // note, or paid beyond the invoice's total) less refunds of it still waiting for their provider.
    let refunds = &inv.doc.online_refunds;
    let taken: Decimal =
        refunds.iter().filter(|r| r.payment_id == receipt.id && r.status != "failed").map(|r| r.amount).sum();
    let held: Decimal =
        refunds.iter().filter(|r| r.credit_note_id == cn_id && r.status == "pending").map(|r| r.amount).sum();
    let credit = cn.as_ref().map_or_else(|| overpaid(&inv), |c| c.doc.totals().due);
    let left = (receipt.amount - taken).min(credit - held).max(Decimal::ZERO);
    if req.amount <= Decimal::ZERO || req.amount.normalize().scale() > 2 {
        return Err(AppError::field("amount", "out_of_range"));
    }
    if req.amount > left {
        return Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "refund_exceeds",
            format!("At most {left} {currency} can still be refunded from this payment"),
        ));
    }
    match provider.strip_prefix("plugin:") {
        Some(install) => {
            crate::plugins::refund_provider(st, ctx, install).await?;
        }
        None => {
            require_stripe(&load_settings(st, ctx).await?)?;
            // A Checkout session without a payment intent (older API versions) names no payment to refund.
            if provider != "stripe" || !(reference.starts_with("pi_") || reference.starts_with("ch_")) {
                return Err(AppError::conflict(
                    "refund_unavailable",
                    "This payment cannot be refunded through its provider here; refund it in the provider's dashboard and record the refund",
                ));
            }
        }
    }
    let mut r = OnlineRefund {
        id,
        credit_note_id: cn_id,
        payment_id: receipt.id,
        provider,
        payment_reference: reference,
        amount: round2(req.amount),
        status: "pending".into(),
        created_at: rfc3339(OffsetDateTime::now_utc()),
        ..Default::default()
    };
    inv.doc.online_refunds.push(r.clone());
    // Stored before the provider is asked: no refund the books do not know of. The credit note is written
    // too, so a refund recorded on it by hand meanwhile fails instead of going past its credit.
    let ids = json!({ "credit_note_id": cn_id, "invoice_id": inv_id, "payment_id": r.payment_id, "refund_id": id,
                      "provider": r.provider });
    let mut docs: Vec<&mut Stored> = std::iter::once(&mut inv).chain(cn.as_mut()).collect();
    invoices::save_with(st, ctx, &mut docs, "payments.refund_started", ids).await?;
    let reason = cn.as_ref().and_then(|c| c.doc.input.credit_note.as_ref()).and_then(|c| c.reason.clone());
    match ask_refund(st, ctx, &currency, reason.as_deref(), &mut r, false).await {
        Ok(_) => store_refund(st, ctx, inv_id, &r, None).await,
        Err(e) => {
            // The provider may have accepted it. Hold the amount until the outcome is known.
            tracing::warn!("payments: refund {id} of invoice {inv_id} not confirmed yet: {e:?}");
            Ok(())
        }
    }
}

/// Sends a new refund once, or checks an existing one. Returns whether the answer changed `r`.
async fn ask_refund(
    st: &AppState,
    ctx: &CompanyCtx,
    currency: &str,
    reason: Option<&str>,
    r: &mut OnlineRefund,
    poll: bool,
) -> AppResult<bool> {
    let answer = match r.provider.strip_prefix("plugin:") {
        // A missing reference tells payment plugins to create a refund. Keep an ambiguous result
        // pending for an admin to verify instead of reissuing it when someone views the invoice.
        Some(_) if poll && r.reference.is_none() => return Ok(false),
        Some(install) => {
            let input = json!({ "reference": r.payment_reference, "amount": r.amount.to_string(), "currency": currency,
                                "reason": reason, "refund_id": r.id, "refund_reference": r.reference });
            match crate::plugins::payment_refund(st, ctx, install, &input, poll).await {
                // The plugin never ran: on the member's request nothing was sent, so nothing was refunded.
                Err(AppError::Api { code, message, .. })
                    if !poll
                        && ["not_supported", "plugin_disabled", "provider_unavailable", "refund_unavailable"]
                            .contains(&code) =>
                {
                    ("failed".to_string(), None, Some(message))
                }
                other => other?,
            }
        }
        None => stripe_refund(st, ctx, currency, r, poll).await?,
    };
    let before = r.clone();
    let (status, reference, message) = answer;
    r.status = status;
    r.reference = reference.or(r.reference.take());
    r.message = message;
    Ok(*r != before)
}

/// Stripe can recover a lost answer by the metadata tag. An empty list cannot prove that the
/// first request failed, even after Stripe stops remembering its idempotency key.
async fn stripe_refund(
    st: &AppState,
    ctx: &CompanyCtx,
    currency: &str,
    r: &OnlineRefund,
    poll: bool,
) -> AppResult<(String, Option<String>, Option<String>)> {
    let key = require_stripe(&load_settings(st, ctx).await?)?.to_string();
    let target = if r.payment_reference.starts_with("pi_") { "payment_intent" } else { "charge" };
    let refund = match &r.reference {
        Some(re) => stripe(st, &key, reqwest::Method::GET, &format!("/v1/refunds/{re}"), &[], None).await?,
        None => {
            let asked = [(target, r.payment_reference.clone()), ("limit", "100".into())];
            let list = stripe(st, &key, reqwest::Method::GET, "/v1/refunds", &asked, None).await?;
            let ours = list["data"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x["metadata"]["fiscenvo_refund"] == r.id.to_string());
            match ours {
                Some(x) => x.clone(),
                None if poll => return Ok(("pending".into(), None, r.message.clone())),
                None => {
                    let form = [
                        (target, r.payment_reference.clone()),
                        ("amount", minor_units(r.amount, currency)?.to_string()),
                        ("metadata[fiscenvo_refund]", r.id.to_string()),
                    ];
                    let once = format!("fiscenvo-refund-{}", r.id);
                    match stripe(st, &key, reqwest::Method::POST, "/v1/refunds", &form, Some(&once)).await {
                        Ok(x) => x,
                        Err(AppError::Api { code: "payment_refused", message, .. }) => {
                            return Ok(("failed".into(), None, Some(message)));
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    };
    let status = match refund["status"].as_str() {
        Some("succeeded") => "refunded",
        Some("failed" | "canceled") => "failed",
        _ => "pending", // pending, requires_action
    };
    let message = refund["failure_reason"].as_str().map(str::to_string);
    Ok((status.into(), refund["id"].as_str().map(str::to_string), message))
}

/// The date a refund the provider confirms now is booked on: today (UAE), when the money left as far as
/// the books can tell. If a VAT return covering today was already filed (filed early), the first day after
/// the closed period instead: the refund happened and must be recorded, refusing it would leave it pending
/// for good, and a filed period's books stay as they were filed.
async fn confirmed_on(st: &AppState, ctx: &CompanyCtx, settlement: time::Date) -> AppResult<String> {
    let closed = crate::filings::filed_vat_periods(&st.db, ctx.id).await?;
    Ok(crate::filings::first_open_day(&closed, settlement).to_string())
}

/// Stores the answer about `r` on a fresh copy of its invoice and, once refunded, records the refund on
/// its credit note in the same write, dated `date` (an owner's or admin's resolution, checked against the
/// period lock by the caller) or, for the provider's confirmation, [`confirmed_on`]. A write in between is
/// retried: the answer is already true at the provider. An answer stored meanwhile by another check wins.
async fn store_refund(
    st: &AppState,
    ctx: &CompanyCtx,
    inv_id: Uuid,
    r: &OnlineRefund,
    date: Option<&str>,
) -> AppResult<()> {
    let settlement = date.and_then(crate::validate::parse_date).unwrap_or_else(invoices::today);
    let date = match (date, r.status == "refunded") {
        (Some(d), _) => d.to_string(),
        (None, true) => confirmed_on(st, ctx, settlement).await?,
        (None, false) => String::new(),
    };
    // Paid back out of the provider's clearing account from its switch date (B062).
    let account = match r.status.as_str() {
        "refunded" => crate::bank::Clearing::load(st, ctx).await?.code(&r.provider, &date),
        _ => None,
    };
    for _ in 0..3 {
        let mut inv = invoices::load(st, ctx, inv_id).await?;
        let Some(i) = inv.doc.online_refunds.iter().position(|x| x.id == r.id && x.status == "pending") else {
            return Ok(());
        };
        let (rate, rate_missing) = if r.status == "refunded" {
            crate::fx::payment_rate(st, ctx, &inv.doc.input.currency, settlement).await
        } else {
            (None, None)
        };
        // Missing where it posts: on the credit note's payment, else on the refund itself.
        let on_refund = rate_missing.clone().filter(|_| r.credit_note_id.is_none());
        inv.doc.online_refunds[i] =
            OnlineRefund { account: account.clone(), rate, rate_missing: on_refund, ..r.clone() };
        let mut ids = json!({ "credit_note_id": r.credit_note_id, "invoice_id": inv_id, "refund_id": r.id });
        let mut note = if let (Some(cn_id), "refunded") = (r.credit_note_id, r.status.as_str()) {
            let pid = Uuid::now_v7();
            inv.doc.online_refunds[i].recorded = Some(pid);
            let mut cn = invoices::load(st, ctx, cn_id).await?;
            cn.doc.payments.push(Payment {
                id: pid,
                date: date.clone(),
                amount: r.amount,
                method: "54".into(),
                reference: Some(r.reference.clone().unwrap_or_else(|| r.id.to_string())),
                online: true,
                provider: Some(r.provider.clone()),
                applied_with: None,
                account: account.clone(),
                rate,
                rate_missing,
                deposit: None,
                cheque: None,
                payout: None,
                reverse_settlement: false,
                voucher: None,
                voucher_balance: None,
            });
            ids["payment_id"] = json!(pid);
            Some((pid, cn))
        } else {
            if r.status == "refunded" {
                // An overpayment refunded: booked on the invoice itself (ledger: receivables / bank).
                inv.doc.online_refunds[i].date = Some(date.clone());
            }
            None
        };
        let saved: AppResult<()> = async {
            let mut tx = ctx.begin(&st.db).await?;
            let mut docs: Vec<&mut Stored> = std::iter::once(&mut inv).chain(note.as_mut().map(|(_, cn)| cn)).collect();
            invoices::save_in(&mut tx, ctx, &mut docs).await?;
            match r.status.as_str() {
                "refunded" => ctx.audit_tx(&mut tx, "payments.refund_recorded", ids).await?,
                "failed" => ctx.audit_tx(&mut tx, "payments.refund_failed", ids).await?,
                _ => {}
            }
            if let Some((pid, cn)) = &note {
                invoices::queue_payments(st, &mut tx, ctx, cn, &[*pid], false).await?;
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        match saved {
            Err(AppError::Api { code: "invoice_changed", .. }) => continue,
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        let docs: Vec<&mut Stored> = std::iter::once(&mut inv).chain(note.as_mut().map(|(_, cn)| cn)).collect();
        invoices::touch_portals(st, ctx, &docs).await;
        return Ok(());
    }
    Err(AppError::conflict("invoice_changed", "The invoice changed meanwhile; the refund is checked again shortly"))
}

// ---------------------------------------------------------------------------
// Stripe balance: the statement of the Stripe clearing account (B062)
// ---------------------------------------------------------------------------

/// Stripe Balance is available plus pending, already net of fees. The source_types
/// breakdown repeats those totals. Do not combine currencies or invent a zero for missing data.
pub(crate) fn stripe_total(v: &Value, currency: &str) -> Option<Decimal> {
    let mut total = None;
    for key in ["available", "pending"] {
        for row in v[key].as_array()? {
            if row["currency"].as_str()?.eq_ignore_ascii_case(currency) {
                let x = Decimal::new(row["amount"].as_i64()?, stripe_scale(currency));
                total = Some(total.unwrap_or(Decimal::ZERO).checked_add(x)?);
            }
        }
    }
    total
}

/// How long opening the app waits before reading Stripe's balance transactions again (`automate`).
const BALANCE_EVERY: time::Duration = time::Duration::minutes(10);

/// Stripe balance transactions as statement lines of the Stripe clearing account: each transaction once (its id is
/// the line's key), a charge for its gross with the payment intent as reference (the receipt recorded from the
/// Checkout Session has it: the bank reconciliation matches them), its fee as a line of its own (`<id>:fee`, booked
/// by `bank::book_fees`), refunds, disputes, adjustments and payouts as they are. A malformed entry is skipped.
pub(crate) fn balance_lines(page: &Value) -> Vec<crate::bank::FeedLine> {
    let mut out = Vec::new();
    for x in page["data"].as_array().into_iter().flatten() {
        let (Some(id), Some(created), Some(amount)) = (x["id"].as_str(), x["created"].as_i64(), x["amount"].as_i64())
        else {
            continue;
        };
        let Some(date) = OffsetDateTime::from_unix_timestamp(created).ok().map(|t| t.to_offset(offset!(+4)).date())
        else {
            continue;
        };
        let currency: String =
            x["currency"].as_str().unwrap_or_default().chars().take(3).collect::<String>().to_ascii_uppercase();
        let scale = stripe_scale(&currency);
        let kind: String = x["type"].as_str().unwrap_or("adjustment").chars().take(40).collect();
        let source = &x["source"];
        let source_id = source.as_str().or(source["id"].as_str()).unwrap_or(id);
        // A charge, and a dispute of one (its chargeback reverses the receipt recorded under that intent, B062), go by
        // the payment intent; the rest by their own id.
        let dispute = source["object"] == "dispute" || source_id.starts_with("dp_");
        let reference = match kind.as_str() {
            "charge" | "payment" => source["payment_intent"].as_str().unwrap_or(source_id),
            _ if dispute => source["payment_intent"].as_str().unwrap_or(source_id),
            _ => source_id,
        };
        let line = |key: String, amount: i64, description: String, reference: &str| crate::bank::FeedLine {
            id: key,
            currency: currency.clone(),
            line: crate::bank::Line {
                date,
                amount: Decimal::new(amount, scale),
                description,
                reference: Some(reference.chars().take(200).collect()),
                counterparty: Some("Stripe".into()),
                batch_identity: None,
                fitid: None,
                corrects: None,
                balance: None,
            },
            bank_reference: None,
        };
        let what = match kind.as_str() {
            "charge" | "payment" => "Stripe charge".to_string(),
            "refund" | "payment_refund" => "Stripe refund".to_string(),
            "payout" => "Stripe payout".to_string(),
            "dispute" | "dispute_reversal" => "Stripe dispute".into(),
            "adjustment"
                if dispute || matches!(x["reporting_category"].as_str(), Some("dispute" | "dispute_reversal")) =>
            {
                "Stripe dispute".into()
            }
            // Stripe's fees billed on their own (Billing, Radar, conversion, Stripe Tax) are booked as a charge's fee.
            "stripe_fee" | "stripe_fx_fee" | "tax_fee" => format!("Stripe fee {kind}"),
            other => format!("Stripe {}", other.replace('_', " ")),
        };
        out.push(line(id.into(), amount, what, reference));
        if let Some(fee) = x["fee"].as_i64().and_then(i64::checked_neg).filter(|f| *f != 0) {
            out.push(line(format!("{id}:fee"), fee, format!("Stripe fee {kind}"), id));
        }
    }
    out
}

/// Reads Stripe's balance transactions since the last read into the Stripe clearing account (`balance_lines`, never
/// twice), books its fees (`bank::book_fees`) and reconciles what is clear (`bank::automate`: a charge with its
/// receipt). Only transactions from the account's switch date are read. One read at a time per company; unless
/// `force`, at most every 10 minutes. The restricted key needs "Balance transactions: read".
pub async fn sync_balance(st: &AppState, ctx: &CompanyCtx, force: bool) -> AppResult<Value> {
    if ctx.role < Role::Accountant {
        return Ok(json!({ "skipped": "role" }));
    }
    let settings = load_settings(st, ctx).await?;
    let (Ok(key), Some((account, currency, since))) =
        (require_stripe(&settings), crate::bank::clearing_account(st, ctx, "stripe").await?)
    else {
        return Ok(json!({ "skipped": "not_configured" }));
    };
    let start = since.midnight().assume_offset(offset!(+4)).unix_timestamp();
    let covered = settings.balance_start.is_some_and(|(id, first)| id == account && first <= start);
    let recent = covered
        && settings
            .balance_read_at
            .as_deref()
            .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
            .is_some_and(|t| OffsetDateTime::now_utc() - t < BALANCE_EVERY);
    if recent && !force {
        return Ok(json!({ "skipped": "recent" }));
    }
    let Some(lease) = crate::try_lock(&st.db, &format!("stripe-balance:{}", ctx.id)).await? else {
        return Ok(json!({ "skipped": "busy" }));
    };
    let key = key.to_string();
    let done = async {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        // Stripe lists newest first: the time since the cursor is read a week at a time, oldest week first, each week
        // to its last page, so a read cut short never skips older transactions. At most 26 weeks a read; the rest next
        // time. The last hour is read again each time (a transaction listed late is still found; its key skips it).
        const WEEK: i64 = 7 * 86_400;
        let (mut from, mut lines) = (settings.balance_cursor.filter(|_| covered).unwrap_or(start).max(start), Vec::new());
        for _ in 0..26 {
            if from > now {
                break;
            }
            let mut after = None::<String>;
            loop {
                let mut asked = vec![
                    ("limit", "100".to_string()),
                    ("created[gte]", from.to_string()),
                    ("created[lt]", (from + WEEK).to_string()),
                    ("expand[]", "data.source".into()),
                ];
                if let Some(a) = &after {
                    asked.push(("starting_after", a.clone()));
                }
                let page = stripe(st, &key, reqwest::Method::GET, "/v1/balance_transactions", &asked, None).await?;
                lines.extend(balance_lines(&page));
                after =
                    page["data"].as_array().and_then(|d| d.last()).and_then(|x| x["id"].as_str()).map(str::to_string);
                if page["has_more"] != true || after.is_none() {
                    break;
                }
            }
            from += WEEK;
        }
        let last = from.min(now - 3600).max(start);
        let (imported, duplicates, skipped, _) = crate::bank::feed_import(st, ctx, account, "stripe", &lines, false).await?;
        // Stripe Payments Europe, Limited (Ireland) is the Stripe of UAE accounts (stripe.com/ae/legal/ssa, s. 12).
        let fees = crate::bank::book_fees(st, ctx, account, None, ("Stripe", "IE")).await?;
        let disputes = crate::bank::book_disputes(st, ctx, account).await?;
        // Older restricted keys may only grant balance_transactions. Keep importing.
        let observed = stripe(st, &key, reqwest::Method::GET, "/v1/balance", &[], None)
            .await
            .ok()
            .and_then(|v| stripe_total(&v, &currency));
        let at = OffsetDateTime::now_utc();
        let mut tx = ctx.begin_exclusive(&st.db).await?;
        // Read again under the row's lock: a key saved meanwhile (`put_settings`) is kept, only the cursor moves.
        let mut current = load_settings(st, ctx).await?;
        if !crate::crypto::ct_eq(require_stripe(&current)?.as_bytes(), key.as_bytes()) {
            return Err(AppError::conflict("conflict", "Stripe key changed during sync"));
        }
        if let Some(value) = observed {
            current.balances.insert(at.to_offset(offset!(+4)).date().to_string(), (account, currency, value));
            // shortcut: about 13 months of daily readings ride along with the settings; an older period's close shows
            // no reading. Keep month ends apart if closes that late become common.
            while current.balances.len() > 400 {
                current.balances.pop_first();
            }
        }
        current.balance_start = Some((account, start));
        (current.balance_cursor, current.balance_read_at) = (Some(last), Some(rfc3339(at)));
        sqlx::query("UPDATE companies SET payments_enc = $2 WHERE id = $1")
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "companies-payments", ctx.id, &current))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<_, AppError>(json!({ "imported": imported, "duplicates": duplicates, "skipped": skipped, "fees": fees, "disputes": disputes, "balance":observed }))
    }
    .await;
    lease.release().await;
    let mut out = done?;
    // Automation matches right after this (`registry::automate`); a read a member asked for matches here.
    if force {
        out["matched"] = crate::bank::automate(st, ctx).await?;
    }
    Ok(out)
}

async fn balance_sync(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(sync_balance(&st, &ctx, true).await?))
}

/// A confirmed refund of Stripe's is asked about this long after it was made: a bank may send one back for some 30 days.
const RETURN_WINDOW: time::Duration = time::Duration::days(45);

/// Whether the provider still has something to say about a refund: a pending one, or one confirmed lately.
pub(crate) fn asked_again(r: &OnlineRefund) -> bool {
    let made = || OffsetDateTime::parse(&r.created_at, &time::format_description::well_known::Rfc3339);
    match r.status.as_str() {
        "pending" => true,
        "refunded" => {
            r.provider == "stripe"
                && r.returned_at.is_none()
                && r.reverses.is_none()
                && r.reference.is_some()
                && made().is_ok_and(|at| OffsetDateTime::now_utc() - at < RETURN_WINDOW)
        }
        _ => false,
    }
}

/// Notes on a confirmed refund that its provider returned the money, and tells the owners and admins. The books stay:
/// `reverse_refund` is theirs to decide.
async fn mark_returned(
    st: &AppState,
    ctx: &CompanyCtx,
    inv_id: Uuid,
    id: Uuid,
    message: Option<String>,
) -> AppResult<()> {
    for _ in 0..3 {
        let mut inv = invoices::load(st, ctx, inv_id).await?;
        let Some(r) = inv.doc.online_refunds.iter_mut().find(|r| r.id == id && r.returned_at.is_none()) else {
            return Ok(());
        };
        (r.returned_at, r.message) = (Some(rfc3339(OffsetDateTime::now_utc())), message.clone());
        let ids = json!({ "credit_note_id": r.credit_note_id, "invoice_id": inv_id, "refund_id": id });
        match invoices::save_with(st, ctx, &mut [&mut inv], "payments.refund_returned", ids).await {
            Err(AppError::Api { code: "invoice_changed", .. }) => continue,
            saved => return saved,
        }
    }
    Err(invoices::changed())
}

/// Asks the providers again about the invoice's pending refunds (each at most once a minute) and those confirmed
/// lately (once a day: `asked_again`), and stores their answers, except while the company's automatic work is paused.
/// Returns the invoice's refunds as stored now, and whether any changed.
pub async fn sync_refunds(st: &AppState, ctx: &CompanyCtx, inv_id: Uuid) -> AppResult<(Vec<OnlineRefund>, bool)> {
    let before = invoices::load(st, ctx, inv_id).await?.doc.online_refunds;
    if !before.iter().any(asked_again) || crate::registry::paused(&st.db, ctx.id).await? {
        return Ok((before, false));
    }
    let sync = async {
        // An admin may have closed a refund between the first read and taking the lease.
        let inv = invoices::load(st, ctx, inv_id).await?;
        let mut refunds = inv.doc.online_refunds;
        for r in refunds.iter_mut().filter(|r| asked_again(r)) {
            if r.status == "refunded" {
                if st.guard.hit(&format!("refund-recheck:{}", r.id), 1, 86_400).await.is_err() {
                    continue;
                }
                let mut said = r.clone();
                match ask_refund(st, ctx, &inv.doc.input.currency, None, &mut said, true).await {
                    Ok(_) if said.status == "failed" => {
                        mark_returned(st, ctx, inv_id, r.id, said.message).await?;
                        r.returned_at = Some(String::new()); // read again below
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("payments: refund {} of invoice {inv_id} not checked: {e:?}", r.id),
                }
                continue;
            }
            if st.guard.hit(&format!("refund-check:{}", r.id), 1, 60).await.is_err() {
                continue;
            }
            match ask_refund(st, ctx, &inv.doc.input.currency, None, r, true).await {
                Ok(true) => store_refund(st, ctx, inv_id, r, None).await?,
                Ok(false) => {}
                Err(e) => tracing::warn!("payments: refund {} of invoice {inv_id} not checked: {e:?}", r.id),
            }
        }
        if refunds != before {
            return Ok((invoices::load(st, ctx, inv_id).await?.doc.online_refunds, true));
        }
        Ok((refunds, false))
    };
    crate::with_lease(&st.db, &format!("refund:{inv_id}"), sync).await?.unwrap_or(Ok((before, false)))
}

/// The refunds of a credit note through the provider of its invoice's payments, after asking again about
/// pending ones; `true` when one changed (the credit note may have a new refund recorded: reload it).
pub async fn credit_note_refunds(st: &AppState, ctx: &CompanyCtx, cn: &Stored) -> AppResult<(Vec<OnlineRefund>, bool)> {
    let Some(inv) = corrected(cn) else { return Ok((Vec::new(), false)) };
    let (all, changed) = sync_refunds(st, ctx, inv).await?;
    Ok((all.into_iter().filter(|r| r.credit_note_id == Some(cn.id)).collect(), changed))
}

/// The part of a credit note's credit that refunds waiting for their provider hold: refunding or
/// applying it otherwise meanwhile would go past the credit once they are confirmed.
pub async fn held_by_refunds(st: &AppState, ctx: &CompanyCtx, cn: &Stored) -> AppResult<Decimal> {
    let Some(inv) = corrected(cn) else { return Ok(Decimal::ZERO) };
    let refunds = match invoices::load(st, ctx, inv).await {
        Ok(i) => i.doc.online_refunds,
        // An original that is gone (an import's dangling reference) holds no refunds.
        Err(AppError::Api { code: "not_found", .. }) => return Ok(Decimal::ZERO),
        Err(e) => return Err(e),
    };
    Ok(refunds.iter().filter(|r| r.credit_note_id == Some(cn.id) && r.status == "pending").map(|r| r.amount).sum())
}

/// Retires the fixed links whose amount a release of retention reaching its day changed (nothing saved the invoice).
pub(crate) async fn retire_stale_links(st: &AppState, ctx: &CompanyCtx) -> AppResult<()> {
    for mut s in invoices::load_all(st, ctx).await? {
        let asks = |o: &OnlinePayment| o.asks(s.doc.totals().due);
        if s.doc.retention_events.is_empty() || s.doc.online_payment.as_ref().is_none_or(|o| !o.active || asks(o)) {
            continue;
        }
        let stale = retire_stale_link(&mut s);
        match invoices::save(st, ctx, &mut s).await {
            Ok(()) => switch_off(st, ctx, stale).await,
            Err(e) => tracing::warn!("payments: link of invoice {} not retired: {e:?}", s.id),
        }
    }
    Ok(())
}

/// After a manual payment the link amount no longer matches what is due: switch it off.
/// Before a save that changes the amount due: retires a link that no longer matches it. Returns the link
/// to switch off at Stripe, which the caller does with [`switch_off`] only after the save succeeded, so
/// a refused save leaves the invoice and Stripe agreeing.
pub fn retire_stale_link(s: &mut Stored) -> Option<String> {
    let due = s.doc.totals().due;
    let link = s.doc.online_payment.as_mut().filter(|o| o.active && o.amount != due)?;
    if link.on_demand {
        // The link asks for what is due at each click: only the session made for the old amount ends, and
        // Stripe's is expired at once (a plugin's has no cancel export yet).
        let session = link.link_id.clone();
        link.end_session();
        link.amount = due;
        return (link.provider == "stripe" && session.starts_with("cs_")).then_some(session);
    }
    link.retire();
    // Plugins have no cancel export. Keep polling their links until the provider confirms closure.
    (link.provider == "stripe").then(|| link.link_id.clone())
}

pub async fn switch_off(st: &AppState, ctx: &CompanyCtx, link_id: Option<String>) {
    let Some(link_id) = link_id.filter(|l| !l.is_empty()) else { return };
    if let Ok(settings) = load_settings(st, ctx).await {
        if let Ok(key) = require_stripe(&settings) {
            deactivate(st, key, &link_id).await;
        }
    }
}

// ---------------------------------------------------------------------------
// On-demand providers: the customer's pay page
// ---------------------------------------------------------------------------

/// Requests per address and hour to the pay page (both calls), and new provider sessions per invoice
/// and hour.
const PAY_HITS: u32 = 60;
const PAY_SESSIONS: u32 = 10;
/// Checks with the provider the pay page may force per invoice and hour (beyond them: once a minute).
const PAY_CHECKS: u32 = 30;
/// A click this soon after a plugin's last session, for the same amount, gets that session again (an
/// on-demand provider's sessions must stay open longer: 20 and 30 minutes at the providers known). Stripe's
/// is expired and replaced on every click instead.
const SESSION_REUSE: time::Duration = time::Duration::minutes(10);

fn link_gone() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "not_found", "This payment link is not valid any more")
}

/// A Checkout Session stays payable this long (Stripe allows 30 minutes to a day); each click expires the
/// invoice's earlier open ones anyway.
const STRIPE_SESSION: time::Duration = time::Duration::hours(1);

/// The company (opened with the provider plugin's background grant, or Stripe's for a link under the
/// company's id), the invoice and the provider's name behind a pay link. Anything that does not match is
/// the same 404: a guessed address learns nothing.
async fn pay_link(st: &AppState, install: Uuid, invoice: Uuid, token: &str) -> AppResult<(CompanyCtx, Stored, String)> {
    let (ctx, provider, name) =
        match crate::plugins::jobs::company_ctx(st, crate::plugins::jobs::Grant::Stripe, install).await {
            Ok(ctx) => {
                require_stripe(&load_settings(st, &ctx).await?).map_err(|_| link_gone())?;
                (ctx, "stripe".to_string(), "Stripe".to_string())
            }
            Err(_) => {
                let ctx = crate::plugins::jobs::plugin_ctx(st, install).await.map_err(|_| link_gone())?;
                let i = crate::plugins::payment_provider(st, &ctx, &install.to_string(), None)
                    .await
                    .map_err(|_| link_gone())?;
                if !i.manifest.provides.payment.as_ref().is_some_and(|p| p.on_demand) {
                    return Err(link_gone());
                }
                (ctx, format!("plugin:{install}"), i.manifest.name)
            }
        };
    let s = invoices::load(st, &ctx, invoice).await.map_err(|_| link_gone())?;
    let ok = s.issued()
        && s.kind == "invoice"
        && s.doc.online_payment.as_ref().is_some_and(|o| {
            o.active
                && o.on_demand
                && o.provider == provider
                && !o.token.is_empty()
                && crypto::ct_eq(o.token.as_bytes(), token.as_bytes())
        });
    if !ok {
        return Err(link_gone());
    }
    Ok((ctx, s, name))
}

/// `GET /api/pay/:install/:invoice/:token`: what the customer is asked to pay. A customer back from
/// the provider's page finds the payment recorded (and captured) here.
async fn pay_page(
    State(st): State<AppState>,
    meta: ReqMeta,
    Path((install, invoice, token)): Path<(Uuid, Uuid, String)>,
) -> AppResult<Response> {
    st.guard.hit(&format!("pay:{}", meta.network()), PAY_HITS, 3600).await?;
    let (ctx, mut s, provider) = pay_link(&st, install, invoice, &token).await?;
    // Checked now even right after the click (a fast checkout), within a budget per invoice.
    let force = st.guard.hit(&format!("pay-check:{invoice}"), PAY_CHECKS, 3600).await.is_ok();
    if let Err(e) = sync_one(&st, &ctx, &mut s, force).await {
        tracing::warn!("payments: pay page check of invoice {invoice} failed: {e:?}");
        s = invoices::load(&st, &ctx, invoice).await?; // without what the failed check added
    }
    let seller = match &s.doc.seller {
        Some(p) => p.display_name().to_string(),
        None => ctx.profile(&st.db).await?.display_name().to_string(),
    };
    let t = s.doc.totals();
    let body = json!({ "seller": seller, "number": s.number, "currency": s.doc.input.currency,
                       "total": t.tax_inclusive, "due": t.due.max(Decimal::ZERO), "provider": provider });
    Ok((
        [(header::CACHE_CONTROL, "no-store"), (header::HeaderName::from_static("x-robots-tag"), "noindex")],
        Json(body),
    )
        .into_response())
}

/// `POST /api/pay/:install/:invoice/:token` `{ lang? }` → `{ url }`: the provider's page for what is due
/// now, a fresh session unless a plugin's last one (same amount) is younger than [`SESSION_REUSE`].
async fn pay_start(
    State(st): State<AppState>,
    meta: ReqMeta,
    Path((install, invoice, token)): Path<(Uuid, Uuid, String)>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    st.guard.hit(&format!("pay:{}", meta.network()), PAY_HITS, 3600).await?;
    let lang = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["lang"].as_str().map(str::to_string));
    let lang = if lang.as_deref() == Some("ar") { "ar" } else { "en" };
    pay_link(&st, install, invoice, &token).await?;
    // One click at a time per invoice: a second one meanwhile is told to try again, and then gets the
    // session the first one made instead of a second payable one.
    let lease = crate::try_lock(&st.db, &format!("pay:{invoice}"))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "A payment page is being prepared for this invoice; try again"))?;
    let url = start_session(&st, install, invoice, &token, lang).await;
    lease.release().await;
    Ok(Json(json!({ "url": url? })))
}

async fn start_session(st: &AppState, install: Uuid, invoice: Uuid, token: &str, lang: &str) -> AppResult<String> {
    let (ctx, mut s, _) = pay_link(st, install, invoice, token).await?; // as it is under the lock
    // What was paid (or authorised and now captured) first: the amount due must be today's. An earlier
    // session that could not be checked refuses a new one.
    sync_one(st, &ctx, &mut s, true).await?;
    let due = s.doc.totals().due;
    if due <= Decimal::ZERO {
        return Err(AppError::conflict("nothing_due", "Nothing is due on this invoice"));
    }
    let failed = |e: AppError| {
        tracing::warn!("payments: no session for invoice {invoice}: {e:?}");
        AppError::new(
            StatusCode::BAD_GATEWAY,
            "provider_failed",
            "The payment provider could not open a payment page. Try again later or pay another way.",
        )
    };
    // On hold for a sanctions match: who pays is not told why.
    if let Some(customer) = s.doc.input.customer_id {
        crate::sanctions::hold_customer(st, &ctx, customer).await.map_err(failed)?;
    }
    let link = s.doc.online_payment.clone().ok_or_else(link_gone)?;
    let recent = link
        .session_at
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|t| OffsetDateTime::now_utc() - t < SESSION_REUSE);
    let reuse = link.provider != "stripe" && recent && link.amount == due;
    if reuse && !link.link_id.is_empty() && !link.session_url.is_empty() {
        return Ok(link.session_url);
    }
    st.guard.hit(&format!("pay-session:{invoice}"), PAY_SESSIONS, 3600).await?;
    let (reference, url, due) = if link.provider == "stripe" {
        let key = require_stripe(&load_settings(st, &ctx).await?)?.to_string();
        // The invoice's earlier sessions that may still be open are closed first, then counted again: none
        // can be paid after this point, so a declined card never blocks the next attempt and two paid
        // sessions never coexist.
        let window = OffsetDateTime::now_utc() - STRIPE_SESSION - time::Duration::minutes(5);
        let open = link.retired.iter().filter(|r| {
            r.provider == "stripe"
                && OffsetDateTime::parse(&r.at, &time::format_description::well_known::Rfc3339)
                    .is_ok_and(|t| t > window)
        });
        for id in open.map(|r| r.link_id.as_str()).chain([link.link_id.as_str()]).filter(|i| i.starts_with("cs_")) {
            expire_session(st, &key, id).await.map_err(failed)?;
        }
        sync_one(st, &ctx, &mut s, true).await?;
        let due = s.doc.totals().due;
        if due <= Decimal::ZERO {
            return Err(AppError::conflict("nothing_due", "Nothing is due on this invoice"));
        }
        let (reference, url) = stripe_session(st, &key, &s, due, &link.url).await.map_err(failed)?;
        (reference, url, due)
    } else {
        let session = crate::plugins::Session { return_url: &link.url, lang };
        let (reference, url) = crate::plugins::payment_create(st, &ctx, &install.to_string(), &s, due, Some(session))
            .await
            .map_err(failed)?;
        (reference, url, due)
    };
    let o = s.doc.online_payment.as_mut().ok_or_else(link_gone)?;
    o.end_session();
    (o.link_id, o.session_url, o.amount) = (reference, url.clone(), due);
    o.session_at = Some(rfc3339(OffsetDateTime::now_utc()));
    // A refused save hands out nothing: the session expires unpaid at the provider.
    invoices::save(st, &ctx, &mut s).await?;
    ctx.audit(&st.db, "payments.session_created", json!({ "invoice_id": s.id, "provider": link.provider })).await;
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn settlement_bounds_and_balance_currencies() {
        let v = json!({"available":[{"currency":"usd","amount":900},{"currency":"aed","amount":-1}],"pending":[{"currency":"aed","amount":2}]});
        assert_eq!(stripe_total(&v, "AED"), Some(Decimal::new(1, 2)));
        assert_eq!(stripe_total(&v, "EUR"), None);
        for (net, day, valid) in [
            ("1", "2026-12-01", true),
            ("1.01", "2026-12-01", false),
            ("0.001", "2026-12-01", false),
            ("0.01", "2026-11-30", false),
            ("0.01", "2026-12-01", true),
        ] {
            let v = json!({"currency":"AED","date":day,"net":net});
            assert_eq!(payout(&v, "AED", Decimal::ONE, "2026-12-01").is_some(), valid);
        }
    }

    #[test]
    fn amounts_in_minor_units() {
        assert_eq!(minor_units(Decimal::from_str("1050.5").unwrap(), "AED").unwrap(), 105050);
        assert_eq!(minor_units(Decimal::from_str("1050.5").unwrap(), "KWD").unwrap(), 1050500, "thousandths");
        assert!(minor_units(Decimal::ONE, "JPY").is_err());
        let session = |currency: &str, minor: i64| json!({ "payment_status": "paid", "id": "cs_1", "currency": currency, "amount_total": minor, "created": 1_765_000_000 });
        assert_eq!(
            stripe_paid(&session("kwd", 1050500), "KWD").unwrap().unwrap().1,
            Decimal::from_str("1050.5").unwrap()
        );
        assert_eq!(
            stripe_paid(&session("aed", 105050), "AED").unwrap().unwrap().1,
            Decimal::from_str("1050.5").unwrap()
        );
        assert_eq!(
            stripe_paid(&session("AED", 105050), "aed").unwrap().unwrap().1,
            Decimal::from_str("1050.5").unwrap()
        );
        assert_eq!(
            stripe_paid(&session("kwd", 10500), "KWD").unwrap().unwrap().1.to_string(),
            "10.50",
            "the invoice's two decimals"
        );
        assert_eq!(stripe_paid(&session("usd", 105050), "AED"), Err(Some("usd".into())));
        let mut missing = session("aed", 105050);
        missing.as_object_mut().unwrap().remove("currency");
        assert_eq!(stripe_paid(&missing, "AED"), Err(None));
        let unpaid = json!({ "payment_status": "unpaid", "id": "cs_2", "currency": "usd", "amount_total": 100 });
        assert_eq!(stripe_paid(&unpaid, "AED"), Ok(None));
        // Dated when the charge was made (expanded), not when the session opened.
        let mut paid = session("aed", 10000);
        paid["payment_intent"] = json!({ "id": "pi_9", "latest_charge": { "created": 1_765_200_000 } });
        let (reference, _, date) = stripe_paid(&paid, "AED").unwrap().unwrap();
        assert_eq!((reference.as_str(), date.as_str()), ("pi_9", "2025-12-08"));
        assert!(matches!(minor_units(Decimal::ONE, "JPY"), Err(AppError::Api { code: "currency_unsupported", .. })));
        assert_eq!(mode(&Some("rk_test_x".into())), Some("test"));
        assert_eq!(mode(&Some("sk_live_x".into())), Some("live"));
    }

    #[test]
    fn links_retired_before_their_provider_was_kept_are_stripes() {
        let retired =
            |provider: &str| RetiredLink { link_id: "l".into(), provider: provider.into(), ..Default::default() };
        let mut link = OnlinePayment {
            provider: "plugin:b".into(),
            retired: vec![retired(""), retired("plugin:a")],
            ..Default::default()
        };
        link.fill_providers();
        assert_eq!(link.retired.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>(), ["stripe", "plugin:a"]);
    }

    #[test]
    fn retired_link_window_is_judged_when_the_sync_started() {
        let started = OffsetDateTime::now_utc();
        let r = RetiredLink {
            link_id: "plink_1".into(),
            at: rfc3339(started - time::Duration::seconds(86_395)),
            ..Default::default()
        };
        assert!(retired_recently(&r, started), "read before its window closed: kept for one more read");
        assert!(!retired_recently(&r, started + time::Duration::seconds(10)));
    }
}
