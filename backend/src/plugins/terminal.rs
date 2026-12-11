//! Card terminals at the till (docs/PLUGINS.md "Card terminals"): plugins that declare
//! `provides.terminal` and hold `pos.terminal`. The till lists their terminals, starts a sale, polls it,
//! cancels it and refunds it. Every answer is plugin output: it is checked and bounded here before the
//! till sees it, and a card number never gets through.
//!
//! The member at the till is often a cashier: the terminal exports may use the plugin's own sites and
//! keys (`http`, `secret`) below the accountant role (`runtime::dispatch`). Listing and polling are
//! read-only (`Trigger::View`); a sale, a cancel and a refund are the member's own action
//! (`Trigger::Member`, never confirmed: the till has no confirmation step, so a plugin that reaches a
//! critical change to the books stops there and the call fails).

use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::runtime::{self, Trigger};
use super::{Install, audit_ids, provider, runnable};
use crate::AppState;
use crate::company::CompanyCtx;
use crate::error::{AppError, AppResult};
use crate::validate::is_currency;

/// A transaction's state. `pending` until the terminal reports one of the others.
pub const STATUSES: [&str; 5] = ["pending", "approved", "declined", "cancelled", "failed"];

/// A terminal the company can use: `install` is the plugin install, `id` the plugin's terminal id.
#[derive(Serialize, Clone, Debug)]
pub struct Terminal {
    pub install: String,
    pub id: String,
    pub name: String,
    pub refunds: bool,
    pub currencies: Vec<String>,
}

/// A terminal transaction as the plugin reports it, checked. `transaction_id` is what `status`,
/// `cancel` and `refund` take; an answer may name the transaction anew (a provider that names a payment
/// only once it ends), so keep the id of the latest answer.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct TerminalTx {
    pub status: String,
    pub transaction_id: String,
    /// What the terminal charged or refunded (a partial approval may be less than asked).
    pub amount: Option<Decimal>,
    pub currency: Option<String>,
    /// The provider's reference (e.g. a PSP reference).
    pub reference: Option<String>,
    /// Masked only: `VISA •••• 1234`.
    pub card: Option<String>,
    pub message: Option<String>,
}

fn failed(message: &str) -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "plugin_failed", message)
}

/// A string of 1 to `max` characters without control characters.
fn text(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)).then(|| s.to_string())
}

/// Seven or more digits in a row, ignoring spaces, dots and dashes between them: a card number.
fn has_pan(s: &str) -> bool {
    let mut run = 0;
    for c in s.chars().filter(|c| !matches!(c, ' ' | '.' | '-')) {
        run = if c.is_numeric() { run + 1 } else { 0 };
        if run >= 7 {
            return true;
        }
    }
    false
}

/// A transaction answer, checked: `None` without a known status or a transaction id; optional fields
/// that fail their check are dropped (an approved sale must not be lost over a malformed extra).
pub fn tx(v: &Value) -> Option<TerminalTx> {
    let status = v["status"].as_str().filter(|s| STATUSES.contains(s))?;
    let amount = match &v["amount"] {
        Value::String(s) => s.trim().parse::<Decimal>().ok(),
        Value::Number(n) => n.to_string().parse::<Decimal>().ok(),
        _ => None,
    };
    Some(TerminalTx {
        status: status.to_string(),
        transaction_id: text(&v["transaction_id"], 200)?,
        amount: amount.filter(|a| *a > Decimal::ZERO && a.normalize().scale() <= 2),
        currency: v["currency"].as_str().map(str::to_ascii_uppercase).filter(|c| is_currency(c)),
        reference: text(&v["reference"], 100),
        card: text(&v["card"], 40).filter(|c| !has_pan(c)),
        message: v["message"]
            .as_str()
            .map(|m| m.chars().filter(|c| !c.is_control()).take(300).collect::<String>().trim().to_string())
            .filter(|m| !m.is_empty()),
    })
}

/// The current time for the plugin (the sandbox has no clock): providers want time stamps and ids
/// unique per terminal.
fn now() -> String {
    crate::rfc3339(time::OffsetDateTime::now_utc())
}

/// A runnable install granted `pos.terminal` that provides a terminal; unknown ones are unavailable too.
async fn terminal_install(st: &AppState, ctx: &CompanyCtx, install: &str) -> AppResult<Install> {
    provider(st, ctx, install, "pos.terminal").await.map_err(|e| match e {
        AppError::Validation(_) => {
            AppError::conflict("provider_unavailable", "This plugin cannot do this (switched off or not permitted)")
        }
        e => e,
    })
}

fn id_arg(field: &'static str, v: &str, max: usize) -> AppResult<()> {
    if v.trim().is_empty() || v.chars().count() > max { Err(AppError::field(field, "invalid")) } else { Ok(()) }
}

/// Amount, currency (one the plugin takes) and our reference of a sale or refund.
fn money_args(i: &Install, amount: Decimal, currency: &str, reference: &str) -> AppResult<()> {
    if amount <= Decimal::ZERO || amount.normalize().scale() > 2 {
        return Err(AppError::field("amount", "invalid"));
    }
    id_arg("reference", reference, 64)?;
    if !i.manifest.provides.terminal.as_ref().is_some_and(|t| t.currencies.iter().any(|c| c == currency)) {
        return Err(AppError::conflict("conflict", "This terminal plugin does not take this currency"));
    }
    Ok(())
}

/// Runs a terminal export and checks its answer. Actions (not polling) are audited: ids and status only.
async fn run(st: &AppState, ctx: &CompanyCtx, i: &Install, export: &str, input: Value) -> AppResult<TerminalTx> {
    let action = export != "terminal_status";
    let trigger = if action { Trigger::Member { confirmed: false } } else { Trigger::View };
    let out = runtime::call(st, ctx, i, export, &input, trigger, None).await.and_then(|o| match o.confirm {
        Some(_) => Err(failed("The terminal plugin tried to change the books")),
        None => tx(&o.value).ok_or_else(|| failed("The terminal plugin returned no valid answer")),
    });
    if action {
        let mut d = audit_ids(i);
        d["export"] = json!(export);
        d["status"] = json!(out.as_ref().map_or("error", |t| t.status.as_str()));
        ctx.audit(&st.db, "plugin.terminal", d).await;
    }
    out
}

/// The terminals of every runnable install that provides them and holds `pos.terminal`. A plugin that
/// fails is left out (and logged); it never fails the list.
pub async fn terminals(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Terminal>> {
    let mut out = Vec::new();
    for i in runnable(st, ctx.id).await?.into_iter().filter(|i| i.has("pos.terminal")) {
        let Some(t) = &i.manifest.provides.terminal else { continue };
        let listed = match runtime::call(st, ctx, &i, "terminal_list", &json!({}), Trigger::View, None).await {
            Ok(o) if o.value.is_array() => o.value,
            Ok(_) => {
                tracing::warn!("plugin {} terminal_list returned no list", i.plugin_id);
                continue;
            }
            Err(e) => {
                tracing::warn!("plugin {} terminal_list failed: {e:?}", i.plugin_id);
                continue;
            }
        };
        for v in listed.as_array().into_iter().flatten().take(50) {
            let Some(id) = text(&v["id"], 64) else { continue };
            out.push(Terminal {
                install: i.id.to_string(),
                name: text(&v["name"], 100).unwrap_or_else(|| id.clone()),
                id,
                refunds: t.refunds,
                currencies: t.currencies.clone(),
            });
        }
    }
    Ok(out)
}

/// Starts a card payment of `amount` (major units) on a terminal. Usually answers `pending`: poll
/// [`status`]. `reference` is ours, unique (at most 64 characters): the same reference again does not
/// charge twice.
pub async fn sale(
    st: &AppState,
    ctx: &CompanyCtx,
    install: &str,
    terminal: &str,
    amount: Decimal,
    currency: &str,
    reference: &str,
) -> AppResult<TerminalTx> {
    let i = terminal_install(st, ctx, install).await?;
    id_arg("terminal", terminal, 64)?;
    money_args(&i, amount, currency, reference)?;
    let input = json!({ "terminal": terminal, "amount": amount.to_string(), "currency": currency,
                        "reference": reference, "now": now() });
    run(st, ctx, &i, "terminal_sale", input).await
}

/// Where a transaction stands now (read-only).
pub async fn status(
    st: &AppState,
    ctx: &CompanyCtx,
    install: &str,
    terminal: &str,
    transaction_id: &str,
) -> AppResult<TerminalTx> {
    let i = terminal_install(st, ctx, install).await?;
    id_arg("terminal", terminal, 64)?;
    id_arg("transaction_id", transaction_id, 200)?;
    let input = json!({ "terminal": terminal, "transaction_id": transaction_id, "now": now() });
    run(st, ctx, &i, "terminal_status", input).await
}

/// Asks the terminal to cancel a transaction in progress; answers its state (`approved` when it was
/// too late, `pending` while the terminal is still stopping it).
pub async fn cancel(
    st: &AppState,
    ctx: &CompanyCtx,
    install: &str,
    terminal: &str,
    transaction_id: &str,
) -> AppResult<TerminalTx> {
    let i = terminal_install(st, ctx, install).await?;
    id_arg("terminal", terminal, 64)?;
    id_arg("transaction_id", transaction_id, 200)?;
    let input = json!({ "terminal": terminal, "transaction_id": transaction_id, "now": now() });
    run(st, ctx, &i, "terminal_cancel", input).await
}

/// Refunds an approved sale, in full or in part, to the card that paid. `reference` is ours, unique for
/// this refund. `409 terminal_refund_unsupported` when the plugin does not refund.
#[allow(clippy::too_many_arguments)]
pub async fn refund(
    st: &AppState,
    ctx: &CompanyCtx,
    install: &str,
    terminal: &str,
    transaction_id: &str,
    amount: Decimal,
    currency: &str,
    reference: &str,
) -> AppResult<TerminalTx> {
    let i = terminal_install(st, ctx, install).await?;
    if !i.manifest.provides.terminal.as_ref().is_some_and(|t| t.refunds) {
        return Err(AppError::conflict("terminal_refund_unsupported", "This terminal plugin does not refund"));
    }
    id_arg("terminal", terminal, 64)?;
    id_arg("transaction_id", transaction_id, 200)?;
    money_args(&i, amount, currency, reference)?;
    let input = json!({ "terminal": terminal, "transaction_id": transaction_id, "amount": amount.to_string(),
                        "currency": currency, "reference": reference, "now": now() });
    run(st, ctx, &i, "terminal_refund", input).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_checked_and_bounded() {
        let ok = json!({ "status": "approved", "transaction_id": "P~1~2", "amount": "105.50", "currency": "aed",
                         "reference": "8515565295894301", "card": "VISA •••• 1234", "message": "OK\u{7}", "x": 1 });
        assert_eq!(
            tx(&ok),
            Some(TerminalTx {
                status: "approved".into(),
                transaction_id: "P~1~2".into(),
                amount: Some("105.50".parse().unwrap()),
                currency: Some("AED".into()),
                reference: Some("8515565295894301".into()),
                card: Some("VISA •••• 1234".into()),
                message: Some("OK".into()),
            })
        );
        assert_eq!(
            tx(&json!({ "status": "approved", "transaction_id": "T", "amount": 10.5 }))
                .unwrap()
                .amount
                .unwrap()
                .to_string(),
            "10.5"
        );
        for bad in [
            json!({ "status": "paid", "transaction_id": "T" }),
            json!({ "status": "approved" }),
            json!({ "status": "approved", "transaction_id": "" }),
            json!({ "status": "approved", "transaction_id": "x".repeat(201) }),
            json!({ "status": "approved", "transaction_id": "a\nb" }),
            json!([1]),
        ] {
            assert_eq!(tx(&bad), None, "{bad}");
        }
        // Extras that fail their check are dropped, the answer stays.
        let odd = tx(&json!({ "status": "approved", "transaction_id": "T", "amount": "1.005", "currency": "AE",
                              "reference": "r".repeat(101), "message": "m".repeat(400) }))
        .unwrap();
        assert_eq!((odd.amount, odd.currency, odd.reference), (None, None, None));
        assert_eq!(odd.message.unwrap().chars().count(), 300);
        assert_eq!(tx(&json!({ "status": "failed", "transaction_id": "T", "amount": "-1" })).unwrap().amount, None);
    }

    #[test]
    fn a_card_number_never_gets_through() {
        for pan in ["4111111111111111", "VISA 4111 1111 1111 1111", "4111-1111-1111-1111", "٤١١١١١١١١١١١", "1234567"]
        {
            let v = json!({ "status": "approved", "transaction_id": "T", "card": pan });
            assert_eq!(tx(&v).unwrap().card, None, "{pan}");
        }
        for masked in ["VISA •••• 1234", "MC 411111 **** 1111", "AMEX", "123456"] {
            let v = json!({ "status": "approved", "transaction_id": "T", "card": masked });
            assert_eq!(tx(&v).unwrap().card.as_deref(), Some(masked));
        }
    }
}
