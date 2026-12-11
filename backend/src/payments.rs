//! Online payments for issued invoices through Stripe Payment Links.
//!
//! The company's Stripe key is encrypted with the company key, so it is only usable inside a member's
//! session. Instead of webhooks (which would need a server-readable secret), paid Checkout Sessions are
//! pulled and recorded whenever a member opens the invoice, the invoice list or the dashboard.

use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, Payment, Stored};
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

/// Stored on the invoice document (encrypted with it).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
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
    /// Links switched off in the last day: a Checkout session opened on one before can still be paid
    /// (sessions live 24 h), so they are still reconciled.
    pub retired: Vec<RetiredLink>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct RetiredLink {
    pub link_id: String,
    pub at: String,
}

impl OnlinePayment {
    fn retire(&mut self) {
        self.active = false;
        self.retired.push(RetiredLink { link_id: self.link_id.clone(), at: rfc3339(OffsetDateTime::now_utc()) });
    }
}

/// Whether a retired link could still receive a payment at `at`. A link past that window is still
/// checked once more by a sync that starts after it closed, and only then forgotten.
fn retired_recently(r: &RetiredLink, at: OffsetDateTime) -> bool {
    OffsetDateTime::parse(&r.at, &time::format_description::well_known::Rfc3339)
        .is_ok_and(|t| at - t < time::Duration::hours(24))
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PaymentSettings {
    pub provider: String,
    pub secret_key: Option<String>,
}

impl Default for PaymentSettings {
    fn default() -> Self {
        Self { provider: "none".into(), secret_key: None }
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payment-settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/invoices/{id}/payment-link", post(create_link).delete(remove_link))
        .route("/api/companies/{cid}/payments/sync", post(sync_all))
}

pub async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PaymentSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT payments_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, "companies-payments", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

fn mode(key: &Option<String>) -> Option<&'static str> {
    key.as_deref().map(|k| if k.starts_with("sk_test_") || k.starts_with("rk_test_") { "test" } else { "live" })
}

fn settings_out(s: &PaymentSettings) -> Value {
    json!({ "provider": s.provider, "has_secret_key": s.secret_key.is_some(), "mode": mode(&s.secret_key) })
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(settings_out(&load_settings(&st, &ctx).await?)))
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
    current.provider = req.provider;
    if req.secret_key.is_some() {
        current.secret_key = req.secret_key;
    }
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET payments_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-payments", ctx.id, &current))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "payments.settings_updated",
        json!({ "provider": current.provider, "mode": mode(&current.secret_key) }),
    )
    .await;
    Ok(Json(settings_out(&current)))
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
    let res = req.send().await.map_err(|e| stripe_error(format!("Stripe unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| stripe_error(format!("Stripe sent invalid JSON: {e}")))?;
    if !status.is_success() {
        let message = v["error"]["message"].as_str().unwrap_or("Stripe request failed").to_string();
        // Unknown to this key (another Stripe account or mode since): asking again never helps.
        let code = if v["error"]["code"] == "resource_missing" { "payment_not_found" } else { "payment_error" };
        return Err(AppError::new(StatusCode::FAILED_DEPENDENCY, code, message));
    }
    Ok(v)
}

/// Currencies Stripe treats with two decimals; zero-decimal ones (JPY, KRW…) are refused for simplicity.
fn minor_units(amount: Decimal, currency: &str) -> AppResult<i64> {
    const ZERO_DECIMAL: [&str; 16] = [
        "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA", "PYG", "RWF", "UGX", "VND", "VUV", "XAF", "XOF", "XPF",
    ];
    if ZERO_DECIMAL.contains(&currency) {
        return Err(AppError::conflict("conflict", "Online payment is not available for this currency"));
    }
    (round2(amount) * Decimal::ONE_HUNDRED)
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

async fn deactivate(st: &AppState, key: &str, link_id: &str) {
    let path = format!("/v1/payment_links/{link_id}");
    if let Err(e) = stripe(st, key, reqwest::Method::POST, &path, &[("active", "false".into())]).await {
        tracing::warn!("could not deactivate Stripe payment link {link_id}: {e:?}");
    }
}

/// Creates a Stripe payment link for the amount currently due (replacing any previous link).
pub async fn create_for(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Stored> {
    ctx.require(Role::Accountant)?;
    let settings = load_settings(st, ctx).await?;
    let key = require_stripe(&settings)?;
    let mut s = invoices::load(st, ctx, id).await?;
    if !s.issued() || s.kind != "invoice" {
        return Err(AppError::conflict("conflict", "Only issued invoices can be paid online"));
    }
    // The current (or a retired) link may have been paid since the last sync: record that first.
    sync_one(st, ctx, &mut s, true).await?;
    let due = s.doc.totals().due;
    if due <= Decimal::ZERO {
        return Err(AppError::conflict("conflict", "Nothing is due on this invoice"));
    }
    let currency = s.doc.input.currency.to_ascii_lowercase();
    let cents = minor_units(due, &s.doc.input.currency)?;
    // The old link is switched off at Stripe only once the new one is saved (a refused save keeps it).
    let (mut retired, mut old_link) = (Vec::new(), None);
    if let Some(old) = s.doc.online_payment.as_mut() {
        if old.active {
            old.retire();
            old_link = Some(old.link_id.clone());
        }
        retired = std::mem::take(&mut old.retired);
    }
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
    )
    .await?;
    let (link_id, url) = (link["id"].as_str(), link["url"].as_str());
    let (Some(link_id), Some(url)) = (link_id, url) else {
        return Err(stripe_error("Stripe returned no payment link"));
    };
    s.doc.online_payment = Some(OnlinePayment {
        provider: "stripe".into(),
        link_id: link_id.into(),
        url: url.into(),
        amount: due,
        currency: s.doc.input.currency.clone(),
        active: true,
        created_at: rfc3339(OffsetDateTime::now_utc()),
        last_checked_at: None,
        retired,
    });
    if let Err(e) = invoices::save(st, ctx, &mut s).await {
        deactivate(st, key, link_id).await; // never payable while the invoice does not know it
        return Err(e);
    }
    if let Some(old) = old_link {
        deactivate(st, key, &old).await;
    }
    ctx.audit(&st.db, "payments.link_created", json!({ "invoice_id": id })).await;
    Ok(s)
}

async fn create_link(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(create_for(&st, &ctx, id).await?.to_json(None)))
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
    let link_id = link.link_id.clone();
    invoices::save(&st, &ctx, &mut s).await?; // first: a refused save must leave the link working
    switch_off(&st, &ctx, Some(link_id)).await;
    ctx.audit(&st.db, "payments.link_deactivated", json!({ "invoice_id": id })).await;
    Ok(Json(s.to_json(None)))
}

/// Records paid Checkout Sessions of the invoice's active link and of links retired in the last day.
/// Returns how many payments were added. `force = false` checks at most once a minute per invoice;
/// `force = true` (before a new link is offered) also fails, after recording what it found, while an
/// earlier link could not be checked, so the amount due is never taken from an inconclusive check.
pub async fn sync_one(st: &AppState, ctx: &CompanyCtx, s: &mut Stored, force: bool) -> AppResult<usize> {
    let Some(link) = s.doc.online_payment.clone() else { return Ok(0) };
    let mut links: Vec<String> = link.retired.iter().map(|r| r.link_id.clone()).collect();
    if link.active {
        links.push(link.link_id.clone());
    }
    if links.is_empty() {
        return Ok(0);
    }
    let recent = link
        .last_checked_at
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok())
        .is_some_and(|t| (OffsetDateTime::now_utc() - t).whole_seconds() < 60);
    if recent && !force {
        return Ok(0);
    }
    let settings = load_settings(st, ctx).await?;
    let Ok(key) = require_stripe(&settings) else { return Ok(0) };
    let (started, mut sessions) = (OffsetDateTime::now_utc(), Vec::new());
    let (mut unread, mut gone) = (HashSet::new(), HashSet::new());
    for link_id in links {
        let asked = [("payment_link", link_id.clone()), ("status", "complete".into()), ("limit", "100".into())];
        match stripe(st, key, reqwest::Method::GET, "/v1/checkout/sessions", &asked).await {
            Ok(found) => sessions.extend(found["data"].as_array().cloned().unwrap_or_default()),
            Err(e) if link.active && link_id == link.link_id => return Err(e),
            // A retired link Stripe no longer knows (another account or mode since) is never readable
            // again: stop asking, and leave it to the audit trail for reconciliation.
            Err(AppError::Api { code: "payment_not_found", .. }) => {
                tracing::warn!("payments: retired link {link_id} of invoice {} is unknown to Stripe", s.id);
                gone.insert(link_id);
            }
            Err(e) => {
                tracing::warn!("payments: retired link {link_id} of invoice {} not checked: {e:?}", s.id);
                unread.insert(link_id);
            }
        }
    }
    // A receipt is recorded once, whichever link it came through.
    let mut known: HashSet<String> = s.doc.payments.iter().filter_map(|p| p.reference.clone()).collect();
    let mut added = Vec::new();
    for session in &sessions {
        if session["payment_status"] != "paid" {
            continue;
        }
        let reference = session["payment_intent"].as_str().or(session["id"].as_str()).unwrap_or_default().to_string();
        if reference.is_empty() || !known.insert(reference.clone()) {
            continue;
        }
        let cents = session["amount_total"].as_i64().unwrap_or(0);
        let paid_at = session["created"]
            .as_i64()
            .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
            .map(|t| t.to_offset(time::macros::offset!(+4)).date().to_string())
            .unwrap_or_else(|| invoices::today().to_string());
        let id = Uuid::now_v7();
        s.doc.payments.push(Payment {
            id,
            date: paid_at,
            amount: Decimal::new(cents, 2),
            method: "54".into(),
            reference: Some(reference),
            online: true,
            applied_with: None,
        });
        added.push(id);
    }
    if let Some(l) = s.doc.online_payment.as_mut() {
        l.last_checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
        // Forgotten only after a read that started once its payment window had closed.
        l.retired
            .retain(|r| !gone.contains(&r.link_id) && (retired_recently(r, started) || unread.contains(&r.link_id)));
    }
    // The amount due changed (or the link was paid): switch off a link that no longer matches it.
    let stale = retire_stale_link(s);
    invoices::save(st, ctx, s).await?;
    switch_off(st, ctx, stale).await;
    if !added.is_empty() {
        ctx.audit(&st.db, "payments.online_recorded", json!({ "invoice_id": s.id, "count": added.len() })).await;
        for id in &added {
            invoices::emit_payment(st, ctx, s, *id).await;
        }
    }
    if !gone.is_empty() {
        let event = json!({ "invoice_id": s.id, "count": gone.len() });
        ctx.audit(&st.db, "payments.link_unreadable", event).await;
    }
    if force && !unread.is_empty() {
        return Err(stripe_error("An earlier payment link of this invoice could not be checked; try again shortly"));
    }
    Ok(added.len())
}

async fn sync_all(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let mut recorded = 0;
    for mut s in invoices::load_all(&st, &ctx).await? {
        if s.doc.online_payment.as_ref().is_some_and(|o| o.active || !o.retired.is_empty()) {
            recorded += sync_one(&st, &ctx, &mut s, false).await.unwrap_or_else(|e| {
                tracing::warn!("payment sync failed for invoice {}: {e:?}", s.id);
                0
            });
        }
    }
    Ok(Json(json!({ "recorded": recorded })))
}

/// After a manual payment the link amount no longer matches what is due: switch it off.
/// Before a save that changes the amount due: retires a link that no longer matches it. Returns the link
/// to switch off at Stripe, which the caller does with [`switch_off`] only after the save succeeded, so
/// a refused save leaves the invoice and Stripe agreeing.
pub fn retire_stale_link(s: &mut Stored) -> Option<String> {
    let due = s.doc.totals().due;
    let link = s.doc.online_payment.as_mut().filter(|o| o.active && o.amount != due)?;
    link.retire();
    Some(link.link_id.clone())
}

pub async fn switch_off(st: &AppState, ctx: &CompanyCtx, link_id: Option<String>) {
    let Some(link_id) = link_id else { return };
    if let Ok(settings) = load_settings(st, ctx).await {
        if let Ok(key) = require_stripe(&settings) {
            deactivate(st, key, &link_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn amounts_in_minor_units() {
        assert_eq!(minor_units(Decimal::from_str("1050.5").unwrap(), "AED").unwrap(), 105050);
        assert!(minor_units(Decimal::ONE, "JPY").is_err());
        assert_eq!(mode(&Some("rk_test_x".into())), Some("test"));
        assert_eq!(mode(&Some("sk_live_x".into())), Some("live"));
    }

    #[test]
    fn retired_link_window_is_judged_when_the_sync_started() {
        let started = OffsetDateTime::now_utc();
        let r = RetiredLink { link_id: "plink_1".into(), at: rfc3339(started - time::Duration::seconds(86_395)) };
        assert!(retired_recently(&r, started), "read before its window closed: kept for one more read");
        assert!(!retired_recently(&r, started + time::Duration::seconds(10)));
    }
}
