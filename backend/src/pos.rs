//! Point of sale (docs/POS.md): register sessions, sales and refunds at a shop counter.
//!
//! A sale is an ordinary invoice built from catalogue items and issued through the invoice engine (in the
//! POS number series), with its payments already in the document; a refund is a credit note against the
//! sale with the money paid back. The ledger, the VAT return and stock therefore follow from the documents
//! as for any invoice. Only what documents cannot carry lives here: which session took the money, the change
//! handed back, the drawer's float, cash in and out, and the count at closing, whose difference posts to cash
//! over and short.
use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::calc::{self, round2};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::{self, CustomerData};
use crate::error::{AppError, AppResult};
use crate::invoices::{self, InvoiceDoc, InvoiceInput, Line, Payment, Stored};
use crate::ledger::{PostLine, Posting, acct};
use crate::plugins::terminal::{self, Terminal, TerminalTx};
use crate::registry::Rotated;
use crate::sales::grouped;
use crate::validate::{self as v, Edit, Errors, Input};
use crate::{AppState, inventory, items, pdf, pint_ae, rfc3339};

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "pos_settings.data",
        aad: "pos_settings",
        select: "SELECT company_id AS id, data FROM pos_settings WHERE company_id = $1",
        update: "UPDATE pos_settings SET data = $2 WHERE company_id = $1",
    },
    Rotated {
        column: "pos_sessions.data",
        aad: "pos_sessions",
        select: "SELECT id, data FROM pos_sessions WHERE company_id = $1",
        update: "UPDATE pos_sessions SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "pos_sales.data",
        aad: "pos_sales",
        select: "SELECT invoice_id AS id, data FROM pos_sales WHERE company_id = $1",
        update: "UPDATE pos_sales SET data = $2 WHERE invoice_id = $1",
    },
    Rotated {
        column: "pos_loyalty.data",
        aad: "pos_loyalty",
        select: "SELECT company_id AS id, data FROM pos_loyalty WHERE company_id = $1",
        update: "UPDATE pos_loyalty SET data = $2 WHERE company_id = $1",
    },
];

const MAX: i64 = 1_000_000_000;
const TENDERS: [&str; 3] = ["cash", "card", "loyalty"];

/// The UNTDID 4461 code a tender's payment is recorded with: 10 cash (posts to 1000 Cash), 48 bank card (1010 Bank, or
/// the acquirer's clearing account, `payments`); points redeemed are `loyalty`, paid out of the points' liability (2400,
/// `ledger::payment_account`).
fn means(method: &str) -> &'static str {
    match method {
        "cash" => "10",
        "loyalty" => "loyalty",
        _ => "48",
    }
}

/// Loyalty points (B155, docs/POS.md "Loyalty points"): earned on sales to a named customer, `earn` points per AED paid
/// (points redeemed excluded), worth `value` AED each when redeemed at the till, expiring `expiry_months` after they were
/// earned (oldest first). Points outstanding are a liability, deferred revenue in 2400 (IFRS 15.B39-B43).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Loyalty {
    pub earn: Decimal,
    pub value: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry_months: Option<u32>,
}

/// An award keeps its expiry policy, including an explicit promise of no expiry. Awards that predate
/// per-sale terms follow the policy in force immediately before the first settings change.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct LoyaltyTerms {
    pub expiry_months: Option<u32>,
}

/// PINT AE IBT-081 has no code for points. Use 1 (instrument not defined) for points alone,
/// otherwise the cash or card code, and name every means in IBT-082 when points are involved.
fn document_means(input: &mut InvoiceInput, tenders: &[Tender]) -> Option<String> {
    let has = |method: &str| tenders.iter().any(|t| t.method == method);
    let (cash, card, points) = (has("cash"), has("card"), has("loyalty"));
    input.payment_means = match (cash, card, points) {
        (false, true, _) => "54", // credit card, the UAE list has no general bank card
        (false, false, true) => "1",
        _ => "10",
    }
    .into();
    points.then(|| {
        match (cash, card) {
            (true, true) => "Cash, card and loyalty points",
            (true, false) => "Cash and loyalty points",
            (false, true) => "Card and loyalty points",
            _ => "Loyalty points",
        }
        .into()
    })
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct PosSettings {
    /// Prefix of the POS receipt series, numbered by its own counter (Executive Regulation Art. 59(1)(d)
    /// asks for a sequential number identifying the invoice in its sequence; a shop may keep several).
    pub prefix: String,
    /// Largest discount (percent of a line) a cashier may give; accountants and above give up to 100%.
    pub cashier_max_discount: Decimal,
    /// Cashiers may refund; otherwise refunds need an accountant or above.
    pub cashier_refunds: bool,
    /// The consumer sales go to unless the cashier picks a customer (made on first use).
    pub walk_in_customer_id: Option<Uuid>,
    /// Other currencies the till takes, at the rate the admin enters: the Central Bank's for the day.
    pub currencies: Vec<PosCurrency>,
    /// Rates replaced since (the last 100): a sale sent later from an offline till takes its own day's rate.
    pub earlier_rates: Vec<PosCurrency>,
    /// The shop's registers. Once there are any, a session opens on one of them and sells from its location.
    pub registers: Vec<PosRegister>,
    /// The price list the till sells at when its register has none (B153).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_list_id: Option<Uuid>,
    /// Loyalty points, when the shop runs them (B155).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loyalty: Option<Loyalty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_terms: Option<LoyaltyTerms>,
    /// The version read, which an edit is checked against; before the first save, as old as time.
    #[serde(skip)]
    updated_at: Option<OffsetDateTime>,
}

/// A register and the stock location it sells from (`None`: the default location, `inventory::location_for`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PosRegister {
    pub name: String,
    pub location_id: Option<Uuid>,
    /// The price list it sells at (B153); a customer's own list wins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_list_id: Option<Uuid>,
}

/// A currency the till takes. A sale invoiced in it must use the Central Bank of the UAE's rate on the day
/// of supply (Decree-Law Art. 69; FTA public clarification VATP004: the published rate with its decimals,
/// the previous day's until the day's is out), so it is refused once `date` is older than yesterday. Foreign
/// cash on an AED sale uses the same rate.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PosCurrency {
    pub code: String,
    /// AED per unit.
    pub rate: Decimal,
    /// The day the rate was published.
    pub date: String,
}

impl PosSettings {
    /// The day the rate `rate` of `code` was published, when a till on a session opened on `opened` can have it for a
    /// sale on `day`: one entered for that day or before, and no older than the last one published before the session
    /// opened. Not the till's word alone, which could name any rate.
    fn published(&self, code: &str, rate: Decimal, opened: time::Date, day: time::Date) -> Option<time::Date> {
        let entered: Vec<(time::Date, Decimal)> = self
            .earlier_rates
            .iter()
            .chain(&self.currencies)
            .filter(|c| c.code == code)
            .filter_map(|c| crate::validate::parse_date(&c.date).filter(|d| *d <= day).map(|d| (d, c.rate)))
            .collect();
        let first = entered.iter().map(|(d, _)| *d).filter(|d| *d < opened).max();
        entered.iter().filter(|(d, r)| *r == rate && first.is_none_or(|f| *d >= f)).map(|(d, _)| *d).max()
    }

    /// How the rate `rate` a till printed differs from the one of the sale's day, for the manager.
    fn other_rate(&self, code: &str, rate: Decimal, day: time::Date) -> Option<String> {
        match self.rate_on(code, day) {
            Ok(now) if now == rate => None,
            Ok(now) => Some(format!("{code}: taken at {rate}, the day's rate is {now}")),
            Err(_) => Some(format!("{code}: taken at {rate}, no rate was entered for the day")),
        }
    }

    /// The rate of a configured currency for a supply on `day` (Decree-Law Art. 69: the date of supply): the
    /// latest one entered as published on or before that day, so an offline sale sent later keeps its own
    /// day's rate; refused once it is older than the day before (`409 rate_outdated`).
    fn rate_on(&self, code: &str, day: time::Date) -> AppResult<Decimal> {
        if !self.currencies.iter().any(|c| c.code == code) {
            return Err(AppError::field("currency", "invalid"));
        }
        let entered = self.earlier_rates.iter().chain(&self.currencies).filter(|c| c.code == code);
        let on_day =
            entered.filter_map(|c| crate::validate::parse_date(&c.date).filter(|d| *d <= day).map(|d| (d, c.rate)));
        match on_day.max_by_key(|(d, _)| *d) {
            Some((published, rate)) if published >= day - time::Duration::days(1) => Ok(rate),
            _ => Err(AppError::conflict(
                "rate_outdated",
                format!("Enter the Central Bank's {code} rate of the day of the sale"),
            )),
        }
    }
}

impl PosSettings {
    fn terms(&self) -> LoyaltyTerms {
        LoyaltyTerms { expiry_months: self.loyalty.as_ref().and_then(|l| l.expiry_months) }
    }

    fn legacy_expiry(&self) -> Option<u32> {
        self.legacy_terms.unwrap_or_else(|| self.terms()).expiry_months
    }
}

impl Default for PosSettings {
    fn default() -> Self {
        Self {
            prefix: "POS-".into(),
            cashier_max_discount: Decimal::ZERO,
            cashier_refunds: false,
            walk_in_customer_id: None,
            currencies: Vec::new(),
            earlier_rates: Vec::new(),
            registers: Vec::new(),
            price_list_id: None,
            loyalty: None,
            legacy_terms: None,
            updated_at: None,
        }
    }
}

impl PosSettings {
    /// The price list a session of register `register` sells at: the register's, else the till's.
    fn price_list(&self, register: Option<&str>) -> Option<Uuid> {
        let own = register.and_then(|n| self.registers.iter().find(|r| r.name == n)).and_then(|r| r.price_list_id);
        own.or(self.price_list_id)
    }
}

/// Whether a register or the till sells at price list `id` (`pricing.rs` deletes only lists nobody uses).
pub async fn uses_price_list(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<bool> {
    let s = load_settings(st, ctx).await?;
    Ok(s.price_list_id == Some(id) || s.registers.iter().any(|r| r.price_list_id == Some(id)))
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PosSettings> {
    let row: Option<(Vec<u8>, OffsetDateTime)> =
        sqlx::query_as("SELECT data, updated_at FROM pos_settings WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?;
    let Some((data, at)) = row else { return Ok(PosSettings::default()) };
    Ok(PosSettings { updated_at: Some(at), ..open_doc(&ctx.dek, "pos_settings", ctx.id, &data)? })
}

/// Writes the settings, only over the version `seen` when one is given (`409 record_changed` otherwise).
async fn store_settings(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &mut PosSettings,
    seen: Option<OffsetDateTime>,
) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    let at: Option<OffsetDateTime> = sqlx::query_scalar(
        "INSERT INTO pos_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, \
         updated_at = greatest(now(), pos_settings.updated_at + interval '1 microsecond') \
         WHERE $3::timestamptz IS NULL OR pos_settings.updated_at = $3 RETURNING updated_at",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "pos_settings", ctx.id, s))
    .bind(seen)
    .fetch_optional(&mut *tx)
    .await?;
    s.updated_at = Some(at.ok_or_else(v::record_changed)?);
    tx.commit().await?;
    Ok(())
}

fn max_discount(ctx: &CompanyCtx, s: &PosSettings) -> Decimal {
    if ctx.role >= Role::Accountant { Decimal::ONE_HUNDRED } else { s.cashier_max_discount }
}

fn can_refund(ctx: &CompanyCtx, s: &PosSettings) -> bool {
    ctx.role >= Role::Accountant || (ctx.role == Role::Cashier && s.cashier_refunds)
}

/// Cashiers, accountants and above sell; a viewer only reads.
fn can_sell(ctx: &CompanyCtx) -> AppResult<()> {
    if ctx.role == Role::Cashier || ctx.role >= Role::Accountant { Ok(()) } else { Err(AppError::forbidden()) }
}

/// The company routes a cashier reaches (`CompanyCtx` refuses every other one): the company's name and logo
/// for the app shell, and the point of sale, whose handlers keep a cashier to its own sessions and receipts.
pub fn cashier_route(method: &Method, path: &str) -> bool {
    let tail = path.strip_prefix("/api/companies/").and_then(|r| r.split_once('/')).map_or("", |(_, t)| t);
    (*method == Method::GET && (tail.is_empty() || tail == "logo"))
        || tail == "pos"
        || tail.starts_with("pos/")
        || crate::company::own_time(method, tail)
}

/// The invoice engine asks for an accountant. The POS builds every document itself, from catalogue prices
/// and within its own role rules (cashier discounts and refunds), so a cashier's sale runs the engine at
/// that level; audit entries still name the member.
fn engine(ctx: &CompanyCtx) -> CompanyCtx {
    CompanyCtx { role: ctx.role.max(Role::Accountant), ..ctx.clone() }
}

/// The default buyer: an individual without TRN, TIN or Peppol endpoint, so issuing makes a simplified tax
/// invoice (`pint_ae::consumer`). Its address is the shop's, where a counter sale is supplied.
// shortcut: two first sessions opened at the same moment may each make one; harmless (one is used).
async fn walk_in(st: &AppState, ctx: &CompanyCtx, settings: &mut PosSettings) -> AppResult<Uuid> {
    if let Some(id) = settings.walk_in_customer_id {
        if customers::load(&st.db, ctx, id).await.is_ok() {
            return Ok(id);
        }
    }
    let data = CustomerData {
        kind: "individual".into(),
        name: "Walk-in customer / عميل نقدي".into(),
        address: ctx.profile(&st.db).await?.address,
        ..Default::default()
    };
    let id = customers::insert(st, &engine(ctx), data, true).await?.id;
    settings.walk_in_customer_id = Some(id);
    store_settings(st, ctx, settings, None).await?;
    Ok(id)
}

// ---------------------------------------------------------------------------
// Tenders and session figures (pure)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Tender {
    /// cash | card
    pub method: String,
    pub amount: Decimal,
    /// Cash in another (configured) currency on an AED sale; none: the sale's own currency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// A card paid on a terminal (a terminal plugin); none: a card payment recorded by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalRef>,
}

/// The terminal transaction behind a card tender. The till names only its `operation`; the rest is copied
/// from what the plugin answered the server itself (`TerminalOp`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TerminalRef {
    pub operation: Option<Uuid>,
    pub install: String,
    pub terminal: String,
    pub transaction_id: String,
    /// The provider's reference and the masked card, from the terminal's answer.
    pub reference: Option<String>,
    pub card: Option<String>,
    /// A refund's card tender: the sale's card payment (its `transaction_id`) it paid back. None on refunds recorded
    /// before a sale's cards were told apart: they count against its first card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refunds: Option<String>,
}

/// Foreign cash handed over on an AED sale, valued in AED at the configured rate.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ForeignCash {
    pub currency: String,
    pub amount: Decimal,
    /// AED per unit.
    pub rate: Decimal,
    /// The amount in AED (rounded to fils).
    pub value: Decimal,
}

/// What a sale's tenders come to: the payments on the document (card as given, cash net of change), the
/// change in the sale's currency, and the foreign cash among the cash.
#[derive(Debug, PartialEq)]
pub struct Settled {
    pub tenders: Vec<Tender>,
    pub change: Decimal,
    pub foreign: Vec<ForeignCash>,
}

/// Splits what the customer handed over into payments: card amounts as given (never more than is due: a
/// card gives no change), then cash up to what is left; the rest of the cash is change, in the sale's
/// currency. Cash in another currency is taken only on an AED sale, at `rate` (AED per unit).
pub fn settle(
    total: Decimal,
    given: &[Tender],
    currency: &str,
    rate: impl Fn(&str) -> Option<Decimal>,
) -> AppResult<Settled> {
    let mut e = Errors::default();
    if given.len() > 10 {
        e.add("payments", "too_long");
    }
    let (mut card, mut cash, mut foreign) = (Decimal::ZERO, Decimal::ZERO, Vec::new());
    for (i, t) in given.iter().enumerate() {
        if !TENDERS.contains(&t.method.as_str()) || (t.terminal.is_some() && t.method != "card") {
            e.add(format!("payments.{i}.method"), "invalid");
        }
        if t.amount <= Decimal::ZERO || t.amount > Decimal::from(MAX) {
            e.add(format!("payments.{i}.amount"), "out_of_range");
            continue; // no arithmetic on it: it could overflow
        }
        e.decimal(&format!("payments.{i}.amount"), t.amount, Decimal::ZERO, Decimal::from(MAX), 2);
        let value = match t.currency.as_deref().filter(|c| *c != currency) {
            None => t.amount,
            Some(c) => match rate(c).filter(|_| t.method == "cash" && currency == "AED") {
                Some(r) => {
                    let value = round2(t.amount * r);
                    foreign.push(ForeignCash { currency: c.into(), amount: round2(t.amount), rate: r, value });
                    value
                }
                None => {
                    e.add(format!("payments.{i}.currency"), "invalid");
                    Decimal::ZERO
                }
            },
        };
        // A card or points give no change.
        if t.method == "cash" {
            cash += value;
        } else {
            card += value;
        }
    }
    e.finish()?;
    if card > total {
        return Err(AppError::field("payments", "out_of_range"));
    }
    if card + cash < total {
        return Err(AppError::field("payments", "insufficient"));
    }
    let applied = total - card;
    let mut tenders: Vec<Tender> = given
        .iter()
        .filter(|t| t.method != "cash")
        .map(|t| Tender {
            method: t.method.clone(),
            amount: round2(t.amount),
            currency: None,
            terminal: t.terminal.clone(),
        })
        .collect();
    if applied > Decimal::ZERO {
        tenders.push(Tender { method: "cash".into(), amount: round2(applied), currency: None, terminal: None });
    }
    Ok(Settled { tenders, change: round2(cash - applied), foreign })
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CashMove {
    /// in | out
    pub kind: String,
    pub amount: Decimal,
    pub reason: String,
    pub at: String,
}

/// Cash counted in one currency at closing.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Counted {
    pub currency: String,
    pub amount: Decimal,
}

/// A session's sealed figures (`pos_sessions.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SessionData {
    pub register: Option<String>,
    /// AED: the float, cash in and out are in dirhams.
    pub float: Decimal,
    pub moves: Vec<CashMove>,
    /// AED counted at closing.
    pub counted: Option<Decimal>,
    /// Other currencies counted at closing.
    pub counted_foreign: Vec<Counted>,
    /// The device that opened it: the only one that sells in it (its till numbers sales offline too).
    pub device: Option<String>,
    /// The register's receipt series (`POS-12-`), fixed when it opens.
    pub series: String,
    /// The stock location its sales leave from, fixed when it opens (`None` in sessions opened before
    /// registers had locations: the default location).
    pub location_id: Option<Uuid>,
    /// Receipts issued (the last number of the series).
    pub receipts: u32,
    /// Numbers of the series given up (a sale that failed after a later number was taken).
    pub voided: Vec<u32>,
    /// Card-terminal payments and refunds started at this register: one approval pays one document of it.
    // shortcut: kept in the session blob for its life (about 0.5 KB each, rewritten with it); move them to a
    // table of their own if a register takes thousands of card payments in one session.
    pub terminal_ops: Vec<TerminalOp>,
    pub note: Option<String>,
    pub closed_by: Option<Uuid>,
    /// Frozen when the session closes, so its Z report never changes afterwards.
    pub report: Option<Report>,
}

/// A card-terminal payment or refund as the server started it and the plugin answered the server, so an
/// approval is never taken from the till's word. Its id is the till's (sent again on a retry) and our
/// reference at the provider, so a retry never charges or refunds twice.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TerminalOp {
    pub id: Uuid,
    /// sale | refund
    pub kind: String,
    pub install: String,
    pub terminal: String,
    /// What was asked.
    pub amount: Decimal,
    pub currency: String,
    /// A refund: the sale paid back, and which of its card payments (its `transaction_id`).
    pub sale_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// A refund of an approval no sale recorded: that sale operation (no credit note follows).
    pub approval: Option<Uuid>,
    /// When the till started it (RFC 3339).
    pub at: Option<String>,
    /// The plugin's latest answer; none until it answered.
    pub tx: Option<TerminalTx>,
    /// The receipt or credit note this approval paid (a refund of an unrecorded approval: itself).
    pub used_by: Option<Uuid>,
}

impl TerminalOp {
    fn status(&self) -> &str {
        self.tx.as_ref().map_or("pending", |t| t.status.as_str())
    }
    /// Approved and not yet in a document: money taken (or paid back) that a document still has to record.
    fn open(&self) -> bool {
        self.used_by.is_none() && ["pending", "approved"].contains(&self.status())
    }
    /// Approved and in no document: a card charged (or paid back) that the books do not show yet.
    fn unrecorded(&self) -> bool {
        self.used_by.is_none() && self.status() == "approved"
    }
}

/// A sale's or refund's till record (`pos_sales.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SaleData {
    /// Request that obtained this id, before terminal references and change were resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
    /// What reached the document, in its currency: card as given, cash net of change; on a refund, what was
    /// paid back.
    pub tenders: Vec<Tender>,
    pub change: Decimal,
    /// Foreign cash among the cash of an AED sale.
    pub foreign: Vec<ForeignCash>,
    /// A refund: each returned line of the sale (its index) and quantity.
    pub returned: Vec<(usize, Decimal)>,
    /// When it was sold (an offline sale is issued later).
    pub sold_at: Option<String>,
    /// Made without the network and sent later.
    pub offline: bool,
    /// What an offline sale's prices or items differ in from the catalogue when it arrived.
    pub conflicts: Vec<String>,
    /// A sale: its place in the register's series, taken with the draft (so an interrupted issue resumes).
    pub seq: Option<u32>,
    /// Loyalty (B155): points this sale earned (a refund: negative, those it takes back of its sale), points its
    /// `loyalty` tenders redeemed (a refund paid back as points: negative), and the AED value of a point then.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub points: Decimal,
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub redeemed: Decimal,
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub point_value: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terms: Option<LoyaltyTerms>,
    /// The part of the sale's net price its new points take (IFRS 15.74: by relative stand-alone selling price); sales
    /// recorded without it defer the points' full value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub award: Option<Decimal>,
    /// A refund: the line discounts of the goods it took back, in AED (`discount_back`), whatever its rounding did to
    /// their price. Refunds recorded without it take back what their lines state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discount: Option<Decimal>,
}

/// Takings by tender and currency: physical amounts (cash net of change).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TenderTotal {
    pub method: String,
    pub currency: String,
    pub sales: Decimal,
    pub refunds: Decimal,
}

/// Sales and refunds in one document currency, in that currency.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct CurrencyTotal {
    pub currency: String,
    pub gross_sales: Decimal,
    pub refunded: Decimal,
}

/// The drawer's cash in one currency.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Drawer {
    pub currency: String,
    /// AED per unit, to value a difference (1 for AED; the session's latest rate otherwise).
    pub rate: Decimal,
    pub float: Decimal,
    pub cash_in: Decimal,
    pub cash_out: Decimal,
    /// Cash kept from sales, net of change.
    pub cash_sales: Decimal,
    pub cash_refunds: Decimal,
    pub expected: Decimal,
    pub counted: Option<Decimal>,
    pub difference: Option<Decimal>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct VatTotal {
    pub category: String,
    pub rate: Option<Decimal>,
    /// Net of refunds, in AED.
    pub taxable: Decimal,
    pub tax: Decimal,
}

/// X report (open session) or Z report (closed): totals by currency, tender and VAT rate, and the drawer.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Report {
    pub sales: u32,
    pub refunds: u32,
    /// Including VAT, in AED (foreign-currency documents at their rate).
    pub gross_sales: Decimal,
    pub refunded: Decimal,
    pub net_sales: Decimal,
    /// Line discounts given on sales, less those taken back by refunds (AED).
    pub discounts: Decimal,
    pub by_currency: Vec<CurrencyTotal>,
    pub tenders: Vec<TenderTotal>,
    pub vat: Vec<VatTotal>,
    pub drawers: Vec<Drawer>,
    /// Sales made offline, and those that arrived with prices or items differing from the catalogue.
    pub offline: u32,
    pub conflicts: u32,
    /// Receipt numbers of the series given up.
    pub voided: Vec<String>,
    /// Terminal approvals no document recorded: the till offers to use or refund them, and closing waits for
    /// them unless an admin closes anyway (then the Z report keeps them).
    pub unused_approvals: Vec<TerminalOp>,
    /// The AED drawer, as before currencies.
    pub float: Decimal,
    pub cash_in: Decimal,
    pub cash_out: Decimal,
    pub expected_cash: Decimal,
    pub counted: Option<Decimal>,
    /// Counted minus expected over every drawer, in AED: positive over, negative short.
    pub difference: Option<Decimal>,
}

/// An issued document of a session with its till record.
pub struct SessionDoc {
    pub id: Uuid,
    pub kind: String,
    pub number: Option<String>,
    pub doc: InvoiceDoc,
    pub sale: SaleData,
}

fn entry<T>(list: &mut Vec<T>, found: impl Fn(&T) -> bool, new: impl FnOnce() -> T) -> &mut T {
    match list.iter().position(found) {
        Some(i) => &mut list[i],
        None => {
            list.push(new());
            list.last_mut().expect("just pushed")
        }
    }
}

pub fn report(data: &SessionData, docs: &[SessionDoc]) -> Report {
    let z = round2(Decimal::ZERO);
    let mut r = Report::default();
    let (mut cash_in, mut cash_out) = (z, z);
    for m in &data.moves {
        if m.kind == "in" { cash_in += m.amount } else { cash_out += m.amount }
    }
    let aed = Drawer {
        currency: "AED".into(),
        rate: Decimal::ONE,
        float: round2(data.float),
        cash_in,
        cash_out,
        ..Default::default()
    };
    let mut drawers = vec![aed];
    let drawer = |drawers: &mut Vec<Drawer>, c: &str, rate: Decimal| -> usize {
        let d = entry(drawers, |d| d.currency == c, || Drawer { currency: c.into(), ..Default::default() });
        if c != "AED" {
            d.rate = rate;
        }
        drawers.iter().position(|d| d.currency == c).expect("present")
    };
    let (mut gross, mut refunded, mut discounts) = (z, z, z);
    let (mut tenders, mut vat, mut by_currency) = (Vec::<TenderTotal>::new(), Vec::<VatTotal>::new(), Vec::new());
    let take = |tenders: &mut Vec<TenderTotal>, method: &str, currency: &str, amount: Decimal, refund: bool| {
        let t = entry(
            tenders,
            |t| t.method == method && t.currency == currency,
            || TenderTotal { method: method.into(), currency: currency.into(), ..Default::default() },
        );
        if refund { t.refunds += amount } else { t.sales += amount }
    };
    for d in docs {
        let t = d.doc.totals();
        let (fx, currency) = (d.doc.fx(), d.doc.input.currency.as_str());
        let refund = d.kind == "credit_note";
        let sign = if refund { Decimal::NEGATIVE_ONE } else { Decimal::ONE };
        r.offline += u32::from(d.sale.offline);
        r.conflicts += u32::from(!d.sale.conflicts.is_empty());
        let c = entry(
            &mut by_currency,
            |c: &CurrencyTotal| c.currency == currency,
            || CurrencyTotal { currency: currency.into(), ..Default::default() },
        );
        if refund {
            r.refunds += 1;
            refunded += t.tax_inclusive_aed;
            c.refunded += t.tax_inclusive;
        } else {
            r.sales += 1;
            gross += t.tax_inclusive_aed;
            c.gross_sales += t.tax_inclusive;
        }
        let given = || round2(t.lines.iter().map(|l| l.discount).sum::<Decimal>() * fx);
        discounts += sign * d.sale.discount.unwrap_or_else(given);
        for b in &t.breakdown {
            let row = entry(
                &mut vat,
                |v| v.category == b.category,
                || VatTotal { category: b.category.clone(), rate: b.rate, ..Default::default() },
            );
            row.taxable += sign * round2(b.taxable * fx);
            row.tax += sign * round2(b.tax * fx);
        }
        for p in d.sale.tenders.iter().filter(|p| p.method != "cash") {
            take(&mut tenders, &p.method, currency, p.amount, refund);
        }
        // The drawer of the sale's currency keeps its cash less the change given against foreign cash, even
        // when a card paid the whole sale; a sale without cash opens no drawer.
        let foreign: Decimal = d.sale.foreign.iter().map(|f| f.value).sum();
        let cash: Decimal = d.sale.tenders.iter().filter(|p| p.method == "cash").map(|p| p.amount).sum();
        if !cash.is_zero() || !foreign.is_zero() {
            let amount = if refund { cash } else { cash - foreign };
            take(&mut tenders, "cash", currency, amount, refund);
            let own = drawer(&mut drawers, currency, fx);
            if refund { drawers[own].cash_refunds += amount } else { drawers[own].cash_sales += amount }
        }
        for f in &d.sale.foreign {
            take(&mut tenders, "cash", &f.currency, f.amount, false);
            let i = drawer(&mut drawers, &f.currency, f.rate);
            drawers[i].cash_sales += f.amount;
        }
    }
    vat.sort_by_key(|v| calc::CATEGORIES.iter().position(|c| *c == v.category));
    tenders.sort_by_key(|t| (t.method != "cash", t.currency != "AED", t.currency.clone()));
    // Sums with zero lose the scale (0 × 0.00 is 0): show every figure with two decimals.
    for v in &mut vat {
        (v.taxable, v.tax) = (round2(v.taxable), round2(v.tax));
    }
    for t in &mut tenders {
        (t.sales, t.refunds) = (round2(t.sales), round2(t.refunds));
    }
    for c in &mut by_currency {
        (c.gross_sales, c.refunded) = (round2(c.gross_sales), round2(c.refunded));
    }
    let mut total_difference = z;
    for d in &mut drawers {
        (d.cash_sales, d.cash_refunds) = (round2(d.cash_sales), round2(d.cash_refunds));
        d.expected = d.float + d.cash_in - d.cash_out + d.cash_sales - d.cash_refunds;
        d.counted = if d.currency == "AED" {
            data.counted
        } else {
            data.counted_foreign.iter().find(|c| c.currency == d.currency).map(|c| round2(c.amount))
        };
        d.difference = d.counted.map(|c| c - d.expected);
        total_difference += round2(d.difference.unwrap_or_default() * d.rate);
    }
    let (gross, refunded, discounts) = (round2(gross), round2(refunded), round2(discounts));
    let aed = drawers[0].clone();
    Report {
        gross_sales: gross,
        refunded,
        net_sales: gross - refunded,
        discounts,
        by_currency,
        tenders,
        vat,
        float: aed.float,
        cash_in: aed.cash_in,
        cash_out: aed.cash_out,
        expected_cash: aed.expected,
        counted: aed.counted,
        difference: data.counted.map(|_| total_difference),
        drawers,
        voided: data.voided.iter().map(|n| receipt_number(&data.series, *n)).collect(),
        unused_approvals: data.terminal_ops.iter().filter(|o| o.unrecorded()).cloned().collect(),
        ..r
    }
}

// ---------------------------------------------------------------------------
// Sessions (storage)
// ---------------------------------------------------------------------------

struct Session {
    id: Uuid,
    number: i64,
    user_id: Option<Uuid>,
    cashier: String,
    status: String,
    data: SessionData,
    opened_at: OffsetDateTime,
    closed_at: Option<OffsetDateTime>,
}

/// A session query with the cashier's name: `session_sql!("WHERE …")`.
macro_rules! session_sql {
    ($tail:literal) => {
        concat!(
            "SELECT s.id, s.number, s.user_id, coalesce(u.name, '') AS cashier, s.status, s.data, s.opened_at, \
             s.closed_at FROM pos_sessions s LEFT JOIN users u ON u.id = s.user_id ",
            $tail
        )
    };
}

fn decode_session(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Session> {
    let id: Uuid = r.get("id");
    Ok(Session {
        id,
        number: r.get("number"),
        user_id: r.get("user_id"),
        cashier: r.get("cashier"),
        status: r.get("status"),
        data: open_doc(&ctx.dek, "pos_sessions", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        opened_at: r.get("opened_at"),
        closed_at: r.get("closed_at"),
    })
}

/// This member's open session.
async fn own_session(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Session>> {
    let row = sqlx::query(session_sql!("WHERE s.company_id = $1 AND s.user_id = $2 AND s.status = 'open'"))
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .fetch_optional(&st.db)
        .await?;
    row.map(|r| decode_session(ctx, &r)).transpose()
}

async fn sale_session(st: &AppState, ctx: &CompanyCtx, original: Option<Uuid>) -> AppResult<Session> {
    let Some(id) = original else {
        return own_session(st, ctx).await?.ok_or_else(no_session);
    };
    let row = sqlx::query(session_sql!("WHERE s.company_id = $1 AND s.user_id = $2 AND s.id = $3"))
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(no_session)?;
    decode_session(ctx, &row)
}

fn no_session() -> AppError {
    AppError::conflict("no_open_session", "Open a register session first")
}

/// The session row locked for a change; only its cashier or an accountant and above may change it, and only
/// while it is open.
async fn lock_session(db: &mut PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<Session> {
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2 FOR UPDATE OF s"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = decode_session(ctx, &row)?;
    if s.user_id != Some(ctx.auth.user_id) {
        ctx.require(Role::Accountant)?;
    }
    if s.status != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    Ok(s)
}

async fn save_session(db: &mut PgConnection, ctx: &CompanyCtx, s: &Session, close: bool) -> AppResult<()> {
    sqlx::query(
        "UPDATE pos_sessions SET data = $3, status = CASE WHEN $4 THEN 'closed' ELSE status END, \
         closed_at = CASE WHEN $4 THEN now() ELSE closed_at END WHERE id = $1 AND company_id = $2",
    )
    .bind(s.id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "pos_sessions", s.id, &s.data))
    .bind(close)
    .execute(db)
    .await?;
    Ok(())
}

/// The issued documents of a session, read on `db` (closing reads them after locking the session).
async fn session_docs(db: &mut PgConnection, ctx: &CompanyCtx, session: Uuid) -> AppResult<Vec<SessionDoc>> {
    let rows = sqlx::query(
        "SELECT i.id, i.kind, i.number, i.data, p.data AS sale FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.session_id = $1 AND p.company_id = $2 AND i.status = 'issued' ORDER BY p.created_at",
    )
    .bind(session)
    .bind(ctx.id)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok(SessionDoc {
                id,
                kind: r.get("kind"),
                number: r.get("number"),
                doc: open_doc(&ctx.dek, "invoices", id, r.get::<Vec<u8>, _>("data").as_slice())?,
                sale: open_doc(&ctx.dek, "pos_sales", id, r.get::<Vec<u8>, _>("sale").as_slice())?,
            })
        })
        .collect()
}

fn session_json(s: &Session, report: &Report) -> Value {
    json!({
        "id": s.id, "number": s.number, "status": s.status, "user_id": s.user_id, "cashier": s.cashier,
        "register": s.data.register, "float": round2(s.data.float), "moves": s.data.moves, "note": s.data.note,
        "opened_at": rfc3339(s.opened_at), "closed_at": s.closed_at.map(rfc3339), "report": report,
        "series": s.data.series, "next_receipt": s.data.receipts + 1, "location_id": s.data.location_id,
    })
}

async fn detail(st: &AppState, ctx: &CompanyCtx, s: &Session) -> AppResult<Value> {
    let docs = session_docs(&mut *st.db.acquire().await?, ctx, s.id).await?;
    let mut out = session_json(s, &s.data.report.clone().unwrap_or_else(|| report(&s.data, &docs)));
    if let Some(id) = s.data.location_id {
        let list = inventory::load_locations(st, ctx).await?;
        out["location"] = list.iter().find(|l| l.id == id).map(|l| l.data.name.clone()).into(); // "": the main one
    }
    out["documents"] = docs
        .iter()
        .rev()
        .map(|d| {
            json!({ "id": d.id, "kind": d.kind, "number": d.number, "currency": d.doc.input.currency, "total": d.doc.totals().tax_inclusive,
                    "issued_at": d.doc.issued_at, "tenders": d.sale.tenders })
        })
        .collect();
    Ok(out)
}

// ---------------------------------------------------------------------------
// Handlers: settings and sessions
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/pos", get(state))
        .route("/api/companies/{cid}/pos/settings", put(put_settings))
        .route("/api/companies/{cid}/pos/sessions", get(list_sessions).post(open))
        .route("/api/companies/{cid}/pos/sessions/{id}", get(read_session))
        .route("/api/companies/{cid}/pos/sessions/{id}/cash", post(cash))
        .route("/api/companies/{cid}/pos/sessions/{id}/close", post(close))
        .route("/api/companies/{cid}/pos/sessions/{id}/void", post(void))
        .route("/api/companies/{cid}/pos/sessions/{id}/report", get(report_pdf))
        .route("/api/companies/{cid}/pos/items", get(till_items))
        .route("/api/companies/{cid}/pos/scan", get(till_scan))
        .route("/api/companies/{cid}/pos/terminals", get(list_terminals))
        .route("/api/companies/{cid}/pos/terminal/sale", post(terminal_sale))
        .route("/api/companies/{cid}/pos/terminal/refund", post(terminal_refund))
        .route("/api/companies/{cid}/pos/terminal/status", post(terminal_status))
        .route("/api/companies/{cid}/pos/terminal/cancel", post(terminal_cancel))
        .route("/api/companies/{cid}/pos/customers", get(till_customers))
        .route("/api/companies/{cid}/pos/loyalty", get(loyalty_balance))
        .route("/api/companies/{cid}/pos/sales", get(find_sale).post(sell))
        .route("/api/companies/{cid}/pos/sales/{id}", get(read_sale))
        .route("/api/companies/{cid}/pos/sales/{id}/refund", post(refund))
}

fn settings_json(ctx: &CompanyCtx, s: &PosSettings) -> Value {
    json!({
        "settings": { "prefix": s.prefix, "cashier_max_discount": s.cashier_max_discount,
                      "cashier_refunds": s.cashier_refunds, "walk_in_customer_id": s.walk_in_customer_id,
                      "currencies": s.currencies, "registers": s.registers, "price_list_id": s.price_list_id,
                      "loyalty": s.loyalty,
                      "updated_at": rfc3339(s.updated_at.unwrap_or(OffsetDateTime::UNIX_EPOCH)) },
        "max_discount": max_discount(ctx, s), "can_refund": can_refund(ctx, s),
    })
}

/// Settings, what this member may do, and this member's open session (with its running X figures).
async fn state(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let settings = load_settings(&st, &ctx).await?;
    let mut out = settings_json(&ctx, &settings);
    out["session"] = match own_session(&st, &ctx).await? {
        Some(s) => detail(&st, &ctx, &s).await?,
        None => Value::Null,
    };
    // The days it may charge VAT on, for a till without the network (`invoices::sale_registration`).
    let cal = crate::filings::settings(&st.db, ctx.id).await?;
    let day = |d: Option<time::Date>| d.map(|d| d.to_string());
    out["vat"] = json!({
        "registered": ctx.profile(&st.db).await?.vat_registered,
        "vat_first_period_start": day(cal.as_ref().map(|c| c.vat_anchor)),
        "vat_first_period_end": day(cal.as_ref().and_then(|c| c.vat_first_end)),
        "vat_final_period_end": day(cal.as_ref().and_then(|c| c.vat_final)),
    });
    // What else such a till has to refuse before it prints a receipt: a tag outside the scheme, cash of nobody named.
    out["tourist_refunds"] = json!(cal.as_ref().is_some_and(|c| c.tourist_refunds));
    out["cash_limit"] = json!(crate::aml::walk_in_cash_limit(&st, &ctx).await?);
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    prefix: String,
    cashier_max_discount: Decimal,
    cashier_refunds: bool,
    currencies: Vec<PosCurrency>,
    registers: Vec<PosRegister>,
    price_list_id: Option<Uuid>,
    loyalty: Option<Loyalty>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Edit(req, seen): Edit<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let profile = ctx.profile(&st.db).await?;
    let mut e = Errors::default();
    if req.prefix.is_empty()
        || req.prefix.len() > 10
        || !req.prefix.chars().all(|c| c.is_ascii_alphanumeric() || "-/_".contains(c))
    {
        e.add("prefix", "invalid");
    } else if [&profile.invoice_prefix, &profile.credit_note_prefix].contains(&&req.prefix) {
        e.add("prefix", "taken"); // a series of its own, so numbers never collide
    }
    e.decimal("cashier_max_discount", req.cashier_max_discount, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    if req.currencies.len() > 10 {
        e.add("currencies", "too_long");
    }
    let mut currencies = req.currencies;
    for (i, c) in currencies.iter_mut().enumerate() {
        c.code = c.code.to_ascii_uppercase();
        if !crate::validate::is_currency(&c.code) || c.code == "AED" {
            e.add(format!("currencies.{i}.code"), "invalid");
        }
        if c.rate <= Decimal::ZERO {
            e.add(format!("currencies.{i}.rate"), "out_of_range");
        } else {
            e.decimal(&format!("currencies.{i}.rate"), c.rate, Decimal::ZERO, Decimal::from(100_000), 6);
        }
        if crate::validate::parse_date(&c.date).is_none() {
            e.add(format!("currencies.{i}.date"), "invalid_date");
        }
    }
    for (i, c) in currencies.iter().enumerate() {
        if currencies[..i].iter().any(|x| x.code == c.code) {
            e.add(format!("currencies.{i}.code"), "duplicate");
        }
    }
    if req.registers.len() > 50 {
        e.add("registers", "too_long");
    }
    let locations = inventory::load_locations(&st, &ctx).await?;
    let mut registers = req.registers;
    for (i, r) in registers.iter_mut().enumerate() {
        r.name = r.name.trim().to_string();
        e.text(&format!("registers.{i}.name"), &r.name, 1, 60);
        if r.location_id.is_some_and(|id| !locations.iter().any(|l| l.id == id && !l.data.archived)) {
            e.add(format!("registers.{i}.location_id"), "invalid");
        }
    }
    for (i, r) in registers.iter().enumerate() {
        if registers[..i].iter().any(|x| x.name.to_lowercase() == r.name.to_lowercase()) {
            e.add(format!("registers.{i}.name"), "duplicate");
        }
    }
    let lists = crate::pricing::load_all(&st, &ctx).await?;
    let known = |id: &Option<Uuid>| id.is_none_or(|id| lists.iter().any(|l| l.id == id));
    for (i, _) in registers.iter().enumerate().filter(|(_, r)| !known(&r.price_list_id)) {
        e.add(format!("registers.{i}.price_list_id"), "invalid");
    }
    if !known(&req.price_list_id) {
        e.add("price_list_id", "invalid");
    }
    if let Some(l) = &req.loyalty {
        e.decimal("loyalty.earn", l.earn, Decimal::new(1, 2), Decimal::ONE_HUNDRED, 2);
        e.decimal("loyalty.value", l.value, Decimal::new(1, 3), Decimal::ONE_HUNDRED, 3);
        if l.expiry_months.is_some_and(|m| !(1..=120).contains(&m)) {
            e.add("loyalty.expiry_months", "out_of_range");
        }
    }
    e.finish()?;
    let mut s = load_settings(&st, &ctx).await?;
    let replaced: Vec<PosCurrency> = s.currencies.iter().filter(|c| !currencies.contains(c)).cloned().collect();
    s.earlier_rates.extend(replaced);
    let over = s.earlier_rates.len().saturating_sub(100);
    s.earlier_rates.drain(..over);
    s.currencies = currencies;
    s.registers = registers;
    s.price_list_id = req.price_list_id;
    if s.legacy_terms.is_none() && s.loyalty != req.loyalty {
        s.legacy_terms = Some(s.terms());
    }
    s.loyalty = req.loyalty;
    s.prefix = req.prefix;
    s.cashier_max_discount = req.cashier_max_discount;
    s.cashier_refunds = req.cashier_refunds;
    store_settings(&st, &ctx, &mut s, seen).await?;
    ctx.audit(&st.db, "pos.settings_updated", json!({ "cashier_refunds": s.cashier_refunds })).await;
    Ok(Json(settings_json(&ctx, &s)))
}

/// A cashier sees only its own sessions.
fn may_see(ctx: &CompanyCtx, s: &Session) -> AppResult<()> {
    if ctx.role < Role::Viewer && s.user_id != Some(ctx.auth.user_id) { Err(AppError::not_found()) } else { Ok(()) }
}

async fn list_sessions(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let only = (ctx.role < Role::Viewer).then_some(ctx.auth.user_id);
    let rows = sqlx::query(session_sql!(
        "WHERE s.company_id = $1 AND ($2::uuid IS NULL OR s.user_id = $2) ORDER BY s.number DESC LIMIT 200"
    ))
    .bind(ctx.id)
    .bind(only)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let s = decode_session(&ctx, r)?;
        let report = s.data.report.as_ref();
        out.push(json!({
            "id": s.id, "number": s.number, "status": s.status, "cashier": s.cashier, "register": s.data.register,
            "opened_at": rfc3339(s.opened_at), "closed_at": s.closed_at.map(rfc3339),
            "net_sales": report.map(|r| r.net_sales), "difference": report.and_then(|r| r.difference),
        }));
    }
    Ok(Json(out))
}

async fn read_session(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = decode_session(&ctx, &row)?;
    may_see(&ctx, &s)?;
    Ok(Json(detail(&st, &ctx, &s).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OpenIn {
    float: Decimal,
    register: Option<String>,
    /// The till's own id (it keeps it); see `SessionData::device`.
    device: Option<String>,
}

async fn open(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<OpenIn>) -> AppResult<Response> {
    can_sell(&ctx)?;
    let mut e = Errors::default();
    e.decimal("float", req.float, Decimal::ZERO, Decimal::from(MAX), 2);
    e.opt_text("register", &req.register, 60);
    e.opt_text("device", &req.device, 64);
    let mut settings = load_settings(&st, &ctx).await?;
    // With registers set up, the session opens on one of them, and its sales leave from its location.
    let name = req.register.as_deref().map(str::trim).unwrap_or_default().to_lowercase();
    let register = settings.registers.iter().find(|r| r.name.to_lowercase() == name).cloned();
    if !settings.registers.is_empty() && register.is_none() {
        e.add("register", if name.is_empty() { "required" } else { "invalid" });
    }
    e.finish()?;
    let location_id = Some(inventory::location_for(&st, &ctx, register.as_ref().and_then(|r| r.location_id)).await?);
    // Made now, so the first sale finds it.
    walk_in(&st, &ctx, &mut settings).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let number: i64 = sqlx::query_scalar(
        "UPDATE companies SET pos_session_seq = pos_session_seq + 1 WHERE id = $1 RETURNING pos_session_seq",
    )
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?;
    let data = SessionData {
        register: register.map(|r| r.name).or(req.register),
        location_id,
        float: round2(req.float),
        device: req.device,
        series: format!("{}{number}-", settings.prefix),
        ..Default::default()
    };
    let inserted = sqlx::query(
        "INSERT INTO pos_sessions (id, company_id, user_id, number, status, data) VALUES ($1, $2, $3, $4, 'open', $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(number)
    .bind(seal_doc(&ctx.dek, "pos_sessions", id, &data))
    .execute(&mut *tx)
    .await;
    match inserted {
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            return Err(AppError::conflict("session_open", "You already have an open register session"));
        }
        other => other?,
    };
    ctx.audit_tx(&mut tx, "pos.session_opened", json!({ "session_id": id, "number": number })).await?;
    tx.commit().await?;
    let s = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    Ok((StatusCode::CREATED, Json(detail(&st, &ctx, &s).await?)).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CashIn {
    kind: String,
    amount: Decimal,
    reason: String,
}

/// Cash put into or taken out of the drawer (change from the safe, a bank deposit). It moves cash between
/// places the books already count as 1000 Cash, so it posts nothing; it changes the cash expected at closing.
async fn cash(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CashIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let mut e = Errors::default();
    if !["in", "out"].contains(&req.kind.as_str()) {
        e.add("kind", "invalid");
    }
    if req.amount <= Decimal::ZERO {
        e.add("amount", "out_of_range");
    } else {
        e.decimal("amount", req.amount, Decimal::ZERO, Decimal::from(MAX), 2);
    }
    e.text("reason", &req.reason, 1, 200);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    let at = rfc3339(OffsetDateTime::now_utc());
    s.data.moves.push(CashMove { kind: req.kind.clone(), amount: round2(req.amount), reason: req.reason, at });
    save_session(&mut tx, &ctx, &s, false).await?;
    ctx.audit_tx(&mut tx, "pos.cash_moved", json!({ "session_id": id, "kind": req.kind })).await?;
    tx.commit().await?;
    Ok(Json(detail(&st, &ctx, &s).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CloseIn {
    counted: Decimal,
    /// Cash counted in each other currency the drawer took.
    counted_foreign: Vec<Counted>,
    note: Option<String>,
    /// An admin closing while terminal approvals are unrecorded says why (audited; the Z report lists them).
    override_reason: Option<String>,
}

/// Closes the drawer with the counted cash. The figures are frozen in the session (its Z report); the
/// difference from the expected cash posts to 7350 Cash over and short (`postings`).
async fn close(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CloseIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let mut e = Errors::default();
    e.decimal("counted", req.counted, Decimal::ZERO, Decimal::from(MAX), 2);
    for (i, c) in req.counted_foreign.iter().enumerate() {
        e.decimal(&format!("counted_foreign.{i}.amount"), c.amount, Decimal::ZERO, Decimal::from(MAX), 2);
    }
    e.opt_text("note", &req.note, 500);
    e.opt_text("override_reason", &req.override_reason, 500);
    e.finish()?;
    // Cash over and short posts on the closing day (`over_short`), so not into a filed VAT period.
    crate::filings::ensure_unlocked(&st.db, ctx.id, crate::filings::today()).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    // A refund dropped below changes what its sale paid back: under the sale's lock (`lock_refunds`), only tried here
    // (taken after the session, it must not wait), so a refund of that sale being decided elsewhere ends first.
    let refunding: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT p.refund_of FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id WHERE p.session_id = $1 \
         AND p.company_id = $2 AND i.status = 'draft' AND p.refund_of IS NOT NULL",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    for sale in refunding {
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(refund_lock(sale))
            .fetch_one(&mut *tx)
            .await?;
        if !got {
            return Err(AppError::conflict(
                "conflict",
                "A refund of a sale is being recorded; close again in a moment",
            ));
        }
    }
    // A sale still being issued is dropped (it fails) rather than landing after the count: once the session
    // is locked no new one can start, and the documents read below include every one issued meanwhile. What
    // it held goes back (`release`): a number it took is reused or listed as void, never silently skipped.
    // Only what the delete removed is released: a sale whose issue commits meanwhile is no longer a draft
    // when the delete gets its row, so it keeps its number and approvals.
    let drafts = sqlx::query(
        "DELETE FROM invoices i USING pos_sales p WHERE i.company_id = $1 AND i.status = 'draft' \
         AND p.invoice_id = i.id AND p.session_id = $2 RETURNING i.id, p.data",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let mut held = Vec::new();
    for r in &drafts {
        let draft: Uuid = r.get("id");
        held.push((
            draft,
            open_doc::<SaleData>(&ctx.dek, "pos_sales", draft, r.get::<Vec<u8>, _>("data").as_slice())?.seq,
        ));
    }
    held.sort_by_key(|(_, seq)| std::cmp::Reverse(*seq));
    for (draft, seq) in held {
        release(&mut s.data, draft, seq);
    }
    // A card charged or paid back that no document records, or one the terminal has not answered yet (it may still
    // charge or pay back), is used, paid back or answered first: a closed session keeps no answer. Only an admin closes
    // anyway, with a reason (audited with the operations; the Z report lists the approved ones); a card refund left so
    // keeps counting against its sale at the other registers (`open_refunds_elsewhere`).
    let unrecorded: Vec<Uuid> = s.data.terminal_ops.iter().filter(|o| o.open()).map(|o| o.id).collect();
    let overridden = match (&unrecorded[..], req.override_reason.as_deref().map(str::trim)) {
        ([], _) => None,
        (_, Some(why)) if !why.is_empty() => {
            ctx.require(Role::Admin)?;
            Some(why.to_string())
        }
        _ => {
            return Err(AppError::conflict(
                "unused_approvals",
                format!(
                    "{} card payments are not recorded or not answered by the terminal yet: check them, then use them \
                     in a sale or refund them",
                    unrecorded.len()
                ),
            ));
        }
    };
    let docs = session_docs(&mut tx, &ctx, id).await?;
    s.data.counted = Some(round2(req.counted));
    s.data.counted_foreign =
        req.counted_foreign.into_iter().map(|c| Counted { currency: c.currency.to_ascii_uppercase(), ..c }).collect();
    s.data.note = req.note;
    s.data.closed_by = Some(ctx.auth.user_id);
    let r = report(&s.data, &docs);
    // Every currency the drawer holds is counted.
    if let Some(d) = r.drawers.iter().find(|d| d.counted.is_none()) {
        return Err(AppError::field(format!("counted_foreign.{}", d.currency), "required"));
    }
    s.data.report = Some(r);
    save_session(&mut tx, &ctx, &s, true).await?;
    ctx.audit_tx(&mut tx, "pos.session_closed", json!({ "session_id": id, "number": s.number })).await?;
    if let Some(reason) = overridden {
        let audit = json!({ "session_id": id, "operations": unrecorded, "reason": reason });
        ctx.audit_tx(&mut tx, "pos.closed_with_unused_approvals", audit).await?;
    }
    tx.commit().await?;
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    Ok(Json(detail(&st, &ctx, &decode_session(&ctx, &row)?).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VoidIn {
    seq: u32,
    reason: String,
}

/// Gives up the register's next receipt number: an offline sale printed under it that the server refused
/// and a manager dropped, so the sales numbered after it can still be recorded. The Z report lists it.
async fn void(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<VoidIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    e.text("reason", &req.reason, 1, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    // Only the next number: one already used or void has nothing to give up, a later one would leave a gap.
    next_number(&SessionData { device: None, ..s.data.clone() }, None, Some(req.seq))?;
    s.data.receipts = req.seq;
    s.data.voided.push(req.seq);
    save_session(&mut tx, &ctx, &s, false).await?;
    let number = receipt_number(&s.data.series, req.seq);
    let details = json!({ "session_id": id, "number": number, "reason": req.reason });
    ctx.audit_tx(&mut tx, "pos.receipt_voided", details).await?;
    tx.commit().await?;
    Ok(Json(json!({ "number": number, "next_receipt": req.seq + 1 })))
}

/// The X (open) or Z (closed) report as an A4 PDF, English and Arabic.
async fn report_pdf(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let found = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let s = decode_session(&ctx, &found)?;
    may_see(&ctx, &s)?;
    let r = match &s.data.report {
        Some(r) => r.clone(),
        None => report(&s.data, &session_docs(&mut *st.db.acquire().await?, &ctx, id).await?),
    };
    let profile = ctx.profile(&st.db).await?;
    let (closed, number) = (s.status == "closed", format!("Z-{:05}", s.number));
    let title =
        format!("{} {number}", if closed { pdf::bi("Z report", "تقرير Z") } else { pdf::bi("X report", "تقرير X") });
    let gulf = |t: OffsetDateTime| {
        let t = t.to_offset(time::macros::offset!(+4));
        format!("{} {:02}:{:02}", t.date(), t.hour(), t.minute())
    };
    let mut notes = vec![
        format!("{} · TRN {}", profile.display_name(), profile.trn.as_deref().unwrap_or("-")),
        format!(
            "{}: {} · {}: {}",
            pdf::bi("Cashier", "أمين الصندوق"),
            s.cashier,
            pdf::bi("Register", "الصندوق"),
            s.data.register.as_deref().unwrap_or("-")
        ),
        format!("{}: {} → {}", pdf::bi("Opened", "فُتح"), gulf(s.opened_at), s.closed_at.map(gulf).unwrap_or_default()),
    ];
    if !closed {
        notes.push(pdf::bi("Interim figures: the session is still open.", "أرقام مؤقتة: الجلسة ما زالت مفتوحة."));
    }
    let row = |label: String, count: String, amount: Decimal| vec![label, count, grouped(amount)];
    let heading = |label: String| vec![label, String::new(), String::new()];
    let mut rows = vec![
        heading(pdf::bi("Sales", "المبيعات")),
        row(pdf::bi("Sales incl. VAT", "المبيعات شاملة الضريبة"), r.sales.to_string(), r.gross_sales),
        row(pdf::bi("Refunds incl. VAT", "المرتجعات شاملة الضريبة"), r.refunds.to_string(), -r.refunded),
        row(pdf::bi("Net sales", "صافي المبيعات"), String::new(), r.net_sales),
        row(pdf::bi("Discounts given", "الخصومات الممنوحة"), String::new(), r.discounts),
    ];
    // Amounts in another currency show its code; everything else is AED.
    let other = |label: String, c: &str| if c == "AED" { label } else { format!("{label} ({c})") };
    if r.by_currency.iter().any(|c| c.currency != "AED") {
        rows.push(heading(pdf::bi("By currency of the receipt", "حسب عملة الإيصال")));
        for c in &r.by_currency {
            rows.push(row(other(pdf::bi("Sales", "المبيعات"), &c.currency), String::new(), c.gross_sales));
            rows.push(row(other(pdf::bi("Refunds", "المرتجعات"), &c.currency), String::new(), -c.refunded));
        }
    }
    rows.push(heading(pdf::bi("By tender (cash net of change)", "حسب طريقة الدفع (النقد بعد الباقي)")));
    for t in &r.tenders {
        let (en, ar) = crate::vouchers::method(&t.method, false);
        let label = |en: String, ar: String| other(pdf::bi(&en, &ar), &t.currency);
        rows.push(row(label(format!("{en} sales"), format!("مبيعات {ar}")), String::new(), t.sales));
        rows.push(row(label(format!("{en} refunds"), format!("مرتجعات {ar}")), String::new(), -t.refunds));
    }
    rows.push(heading(pdf::bi("By VAT rate in AED (net of refunds)", "حسب نسبة الضريبة بالدرهم (بعد المرتجعات)")));
    for v in &r.vat {
        let rate = v.rate.map(|x| format!("{x}%")).unwrap_or_else(|| v.category.clone());
        rows.push(row(format!("{} {rate}", pdf::bi("Taxable amount", "المبلغ الخاضع")), String::new(), v.taxable));
        rows.push(row(format!("{} {rate}", pdf::bi("VAT", "ضريبة القيمة المضافة")), String::new(), v.tax));
    }
    for d in &r.drawers {
        rows.push(heading(other(pdf::bi("Cash drawer", "درج النقد"), &d.currency)));
        if d.currency == "AED" {
            rows.push(row(pdf::bi("Opening float", "الرصيد الافتتاحي"), String::new(), d.float));
            rows.push(row(pdf::bi("Cash in", "إيداع نقدي"), String::new(), d.cash_in));
            rows.push(row(pdf::bi("Cash out", "سحب نقدي"), String::new(), -d.cash_out));
        }
        rows.push(row(pdf::bi("Cash from sales", "النقد من المبيعات"), String::new(), d.cash_sales));
        rows.push(row(pdf::bi("Cash refunded", "النقد المسترد"), String::new(), -d.cash_refunds));
        rows.push(row(pdf::bi("Expected cash", "النقد المتوقع"), String::new(), d.expected));
        if let (Some(c), Some(diff)) = (d.counted, d.difference) {
            rows.push(row(pdf::bi("Counted cash", "النقد المعدود"), String::new(), c));
            rows.push(row(pdf::bi("Over (+) / short (−)", "زيادة (+) / عجز (−)"), String::new(), diff));
        }
    }
    if let Some(d) = r.difference {
        rows.push(heading(pdf::bi("Over / short posted (AED)", "الزيادة أو العجز المقيد (درهم)")));
        rows.push(row(pdf::bi("7350 Cash over and short", "7350 زيادة وعجز النقدية"), String::new(), d));
    }
    if !r.unused_approvals.is_empty() {
        rows.push(heading(pdf::bi("Card approvals not recorded", "موافقات بطاقة غير مسجلة")));
        for o in &r.unused_approvals {
            let tx = o.tx.clone().unwrap_or_default();
            let what =
                if o.kind == "sale" { pdf::bi("Charged", "مخصوم") } else { pdf::bi("Paid back", "مسترد") };
            let label = [Some(what), o.at.clone(), tx.reference.or(tx.card), Some(o.terminal.clone())];
            let label = label.into_iter().flatten().collect::<Vec<_>>().join(" · ");
            rows.push(vec![label, o.currency.clone(), round2(tx.amount.unwrap_or(o.amount)).to_string()]);
        }
    }
    if r.offline > 0 || !r.voided.is_empty() {
        rows.push(heading(pdf::bi("Register", "الصندوق")));
        let conflicts = format!("{} / {}", r.offline, r.conflicts);
        rows.push(vec![
            pdf::bi("Offline sales / with differences", "مبيعات دون اتصال / مع فروق"),
            conflicts,
            String::new(),
        ]);
        if !r.voided.is_empty() {
            rows.push(vec![pdf::bi("Void numbers", "أرقام ملغاة"), r.voided.join(", "), String::new()]);
        }
    }
    let head = [String::new(), pdf::bi("Count", "العدد"), pdf::bi("AED", "درهم")];
    let bytes = pdf::table(&title, &notes, &head, &rows).map_err(AppError::internal)?;
    let filename = format!("attachment; filename=\"{}-{:05}.pdf\"", if closed { "Z" } else { "X" }, s.number);
    Ok(([(header::CONTENT_TYPE, "application/pdf".to_string()), (header::CONTENT_DISPOSITION, filename)], bytes)
        .into_response())
}

// ---------------------------------------------------------------------------
// Handlers: sales and refunds
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SaleLineIn {
    pub item_id: Option<Uuid>,
    pub quantity: Decimal,
    /// Line and order discount together (the app compounds them); within the member's limit.
    pub discount_percent: Option<Decimal>,
    /// An offline sale only: the unit price (excluding VAT, in the sale's currency) the till charged from its
    /// copy of the catalogue. Online, the price always comes from the catalogue.
    pub unit_price: Option<Decimal>,
    /// VAT printed by the offline till. Only classifications from this session's catalogue are allowed.
    pub tax_category: Option<String>,
    pub exemption_code: Option<String>,
    /// Batches or serials the cashier scanned (docs/ITEMS.md "Batches, serials and bins"); batches not named
    /// are taken first expiry first out.
    pub lots: Vec<crate::items::LotLine>,
}

/// A sale the till made without the network, sent when it is back (docs/POS.md, "Offline sales").
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct OfflineIn {
    /// Its place in the register's series, as the till numbered (and printed) it.
    pub seq: u32,
    /// When it was sold (RFC 3339).
    pub sold_at: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SaleIn {
    /// Default: the walk-in customer (a simplified tax invoice). A business buyer gets a full tax invoice.
    pub customer_id: Option<Uuid>,
    pub lines: Vec<SaleLineIn>,
    /// What the customer hands over: cash beyond what is due is change.
    pub payments: Vec<Tender>,
    pub notes: Option<String>,
    /// The sale's currency: AED (default) or one configured in the settings.
    pub currency: Option<String>,
    /// The till's own id: a register session takes sales from the device that opened it only.
    pub device: Option<String>,
    /// The till's id for this sale, the same on every retry (required offline): see `till_sale_id`.
    pub client_id: Option<Uuid>,
    /// Original register. A retry may find its receipt here even after the cashier has opened another one.
    pub session_id: Option<Uuid>,
    pub offline: Option<OfflineIn>,
    /// The number reserved by the same device counter as an offline sale.
    pub receipt_seq: Option<u32>,
    /// Price the cart for payment without issuing a sale. Return the quote with the final request.
    pub preview: bool,
    pub quote: Option<String>,
    /// The tourist's tax-free tag (Tax Refunds for Tourists Scheme): `InvoiceInput::tax_free_tag`.
    pub tax_free_tag: Option<String>,
    /// AED per unit the till values other currencies at (the sale's, foreign cash), by currency: the change given
    /// follows from it. A sale made without the network keeps them; online another rate of the day refuses the sale.
    pub rates: HashMap<String, Decimal>,
}

/// Authenticated by the company key and bound to the session and client sale id. A price list can
/// change while the terminal is processing the payment. The quoted cart still settles at the amount shown.
#[derive(Serialize, Deserialize)]
struct SaleQuote {
    customer: Uuid,
    currency: String,
    day: String,
    rate: Option<Decimal>,
    lines: Vec<Line>,
}

fn quote_changed() -> AppError {
    AppError::conflict("quote_changed", "Check the cart and request the price again")
}

/// Stores a sale or refund as a draft linked to the session, in a transaction that finds the session still
/// open (closing locks it and drops drafts left behind, so a document lands in exactly one session).
async fn insert_pending(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    doc: &InvoiceDoc,
    session: Uuid,
    refund_of: Option<Uuid>,
    sale: &SaleData,
) -> AppResult<()> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR SHARE")
            .bind(session)
            .bind(ctx.id)
            .fetch_optional(&mut *db)
            .await?;
    if status.as_deref() != Some("open") {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    sqlx::query("INSERT INTO invoices (id, company_id, kind, status, data) VALUES ($1, $2, $3, 'draft', $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(&doc.input.kind)
        .bind(seal_doc(&ctx.dek, "invoices", id, doc))
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO pos_sales (invoice_id, company_id, session_id, refund_of, data) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(session)
    .bind(refund_of)
    .bind(seal_doc(&ctx.dek, "pos_sales", id, sale))
    .execute(&mut *db)
    .await?;
    Ok(())
}

/// The register's series: its own receipt numbers (`POS-12-0001`, …), so a till numbers its sales in order
/// with or without the network and the series has no gaps (Executive Regulation Art. 59(1)(d)).
fn receipt_number(series: &str, seq: u32) -> String {
    format!("{series}{seq:04}")
}

/// The session's data locked for a change in `db`'s transaction, while it is open.
async fn lock_data(db: &mut PgConnection, ctx: &CompanyCtx, session: Uuid) -> AppResult<SessionData> {
    let row = sqlx::query("SELECT status, data FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(session)
        .bind(ctx.id)
        .fetch_one(&mut *db)
        .await?;
    if row.get::<String, _>("status") != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    open_doc(&ctx.dek, "pos_sessions", session, row.get::<Vec<u8>, _>("data").as_slice())
}

async fn store_data(db: &mut PgConnection, ctx: &CompanyCtx, session: Uuid, data: &SessionData) -> AppResult<()> {
    sqlx::query("UPDATE pos_sessions SET data = $3 WHERE id = $1 AND company_id = $2")
        .bind(session)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "pos_sessions", session, data))
        .execute(db)
        .await?;
    Ok(())
}

/// The next number of the session's series: the one an offline till assigned (`want`) only if it is exactly
/// the next. Only the device that opened the session sells in it, and it must say so.
fn next_number(data: &SessionData, device: Option<&str>, want: Option<u32>) -> AppResult<u32> {
    if data.device.as_deref().is_some_and(|bound| device != Some(bound)) {
        return Err(AppError::conflict("other_device", "This register session belongs to another device"));
    }
    let seq = data.receipts + 1;
    match want {
        Some(w) if w < seq => Err(AppError::conflict(
            "number_taken",
            format!("Receipt {} is already used by another sale or void", receipt_number(&data.series, w)),
        )),
        Some(w) if w > seq => {
            Err(AppError::conflict("out_of_order", format!("The register's next receipt is number {seq}")))
        }
        _ => Ok(seq),
    }
}

/// A refund of the unrecorded approval `id` is under way (or approved): it pays nothing else meanwhile.
fn being_refunded(ops: &[TerminalOp], id: Uuid) -> bool {
    ops.iter().any(|o| o.approval == Some(id) && o.open())
}

fn not_approved(message: &str) -> AppError {
    AppError::conflict("terminal_not_approved", message.to_string())
}

/// Marks the terminal approvals that pay document `id` as used, one per tender: an approval of this register
/// (a `kind` operation, of `sale` for a refund) that the plugin reported to the server, for exactly the
/// tender's amount and currency, never used before. Each tender gets the plugin's reference and card.
fn use_ops(
    data: &mut SessionData,
    tenders: &mut [Tender],
    kind: &str,
    sale: Option<Uuid>,
    currency: &str,
    id: Uuid,
) -> AppResult<()> {
    for t in tenders.iter_mut() {
        let Some(r) = t.terminal.as_mut() else { continue };
        let op = r.operation.and_then(|o| data.terminal_ops.iter_mut().find(|x| x.id == o));
        let Some(op) = op.filter(|o| o.kind == kind && o.sale_id == sale) else {
            return Err(not_approved("No terminal payment of this register under this operation"));
        };
        let Some(tx) = op.tx.clone().filter(|tx| tx.status == "approved") else {
            return Err(not_approved("The terminal has not approved this card payment"));
        };
        if op.used_by.is_some() {
            return Err(AppError::conflict("terminal_used", "This terminal payment already paid a document"));
        }
        let op_id = op.id;
        if being_refunded(&data.terminal_ops, op_id) {
            return Err(AppError::conflict("terminal_refund_open", "This card payment is being refunded"));
        }
        let op = data.terminal_ops.iter_mut().find(|x| x.id == op_id).expect("found above");
        // A partial approval is for less than was asked, never more.
        let approved = tx.amount.unwrap_or(op.amount);
        if op.currency != currency || tx.currency.as_deref().is_some_and(|c| c != currency) || approved > op.amount {
            return Err(not_approved("The terminal approved another currency or amount"));
        }
        if round2(approved) != round2(t.amount) {
            return Err(not_approved(&format!("The terminal approved {}", round2(approved))));
        }
        op.used_by = Some(id);
        *r = TerminalRef {
            operation: Some(op.id),
            install: op.install.clone(),
            terminal: op.terminal.clone(),
            transaction_id: tx.transaction_id,
            reference: tx.reference,
            card: tx.card,
            refunds: op.card.clone(),
        };
    }
    Ok(())
}

/// What a dropped draft held goes back: its terminal approvals pay again, and its number is taken again by
/// the next sale when it was the last one taken, else it is listed as void (the Z report shows it).
fn release(data: &mut SessionData, id: Uuid, seq: Option<u32>) {
    for op in data.terminal_ops.iter_mut().filter(|o| o.used_by == Some(id)) {
        op.used_by = None;
    }
    match seq {
        Some(n) if n == data.receipts => data.receipts -= 1,
        Some(n) => data.voided.push(n),
        None => {}
    }
}

/// Drops a document that could not be issued, with what it held (`release`), under the session lock.
/// `false` when it is no longer a draft: issued meanwhile (the same sale sent again) or dropped at closing.
async fn drop_pending(st: &AppState, ctx: &CompanyCtx, session: Uuid, id: Uuid) -> AppResult<bool> {
    let mut tx = ctx.begin(&st.db).await?;
    // A refund dropped changes what its sale paid back (its card operation is open again): under the sale's lock.
    let refunds: Option<Uuid> =
        sqlx::query_scalar("SELECT refund_of FROM pos_sales WHERE invoice_id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    if let Some(sale) = refunds {
        lock_refunds(&mut tx, sale).await?;
    }
    let blob: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(session)
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let held: Option<Vec<u8>> = sqlx::query_scalar(
        "DELETE FROM invoices i USING pos_sales p WHERE i.id = $1 AND i.company_id = $2 AND i.status = 'draft' \
         AND p.invoice_id = i.id RETURNING p.data",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(held) = held else { return Ok(false) };
    let sale: SaleData = open_doc(&ctx.dek, "pos_sales", id, &held)?;
    let mut data: SessionData = open_doc(&ctx.dek, "pos_sessions", session, &blob)?;
    release(&mut data, id, sale.seq);
    store_data(&mut tx, ctx, session, &data).await?;
    tx.commit().await?;
    Ok(true)
}

/// Issues a pending document through the invoice engine. One that cannot be issued was never a sale: it is
/// dropped with what it held (`drop_pending`), so it neither lingers as a draft nor counts in the session.
async fn issue(st: &AppState, ctx: &CompanyCtx, id: Uuid, session: Uuid, number: Option<&str>) -> AppResult<Stored> {
    match invoices::issue_in_series(st, &engine(ctx), id, number).await {
        Ok(s) => Ok(s),
        Err(e) => {
            if drop_pending(st, ctx, session, id).await? {
                return Err(e);
            }
            match invoices::load(st, ctx, id).await {
                Ok(s) if s.issued() => Ok(s),
                _ => Err(e),
            }
        }
    }
}

/// The document id of the till's sale `client` in `session`: the same sale sent again (an answer lost, an
/// offline sale synced twice, a restart before it was issued) finds its document, never another sale's.
fn till_sale_id(session: Uuid, client: Uuid) -> Uuid {
    let hash = crate::crypto::sha256(&[session.as_bytes().as_slice(), client.as_bytes()].concat());
    uuid::Builder::from_random_bytes(hash[..16].try_into().expect("16 bytes")).into_uuid()
}

fn request_hash(body: &impl Serialize) -> String {
    crate::crypto::hex(&crate::crypto::sha256(&serde_json::to_vec(body).expect("POS requests serialize")))
}

/// A sale sent again (`id`, see `till_sale_id`): its receipt once issued, its issue resumed when an earlier
/// attempt stopped after taking its number. `None`: a new sale. An offline sale must come back under the number
/// it was given (`409 sale_conflict`).
async fn replay(
    st: &AppState,
    ctx: &CompanyCtx,
    session: &Session,
    id: Uuid,
    want: Option<u32>,
    refund_of: Option<Uuid>,
    hash: &str,
) -> AppResult<Option<Value>> {
    let row = sqlx::query(
        "SELECT i.status, p.refund_of, p.data FROM invoices i JOIN pos_sales p ON p.invoice_id = i.id \
         WHERE i.id = $1 AND i.company_id = $2 AND p.session_id = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(session.id)
    .fetch_optional(&st.db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let sale: SaleData = open_doc(&ctx.dek, "pos_sales", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    if row.get::<Option<Uuid>, _>("refund_of") != refund_of || sale.request_hash.as_deref().is_some_and(|h| h != hash) {
        return Err(AppError::conflict("sale_conflict", "This id already belongs to a different transaction"));
    }
    if want.is_some_and(|w| sale.seq != Some(w)) {
        return Err(AppError::conflict("sale_conflict", "This sale was recorded under another receipt number"));
    }
    if row.get::<String, _>("status") == "draft" {
        let number = sale.seq.map(|n| receipt_number(&session.data.series, n));
        issue(st, ctx, id, session.id, number.as_deref()).await?;
    }
    // The first attempt may have stopped after the issue: its cash is recorded once whoever comes first.
    let cash: Decimal = sale.tenders.iter().filter(|t| t.method == "cash").map(|t| t.amount).sum();
    if refund_of.is_none() && cash > Decimal::ZERO {
        let doc = invoices::load(st, ctx, id).await?.doc;
        let walk_in = load_settings(st, ctx).await?.walk_in_customer_id;
        record_cash(st, ctx, &cash_event(id, &doc.input, cash, walk_in)).await?;
    }
    Ok(Some(receipt(st, ctx, id).await?))
}

/// The cash a sale took, for the AML thresholds (docs/COMPLIANCE.md "AML").
fn cash_event(id: Uuid, input: &InvoiceInput, cash: Decimal, walk_in: Option<Uuid>) -> crate::aml::Event {
    crate::aml::Event {
        // The walk-in customer is everyone without a name: identified by nobody, linked to nobody.
        contact_id: input.customer_id.filter(|c| Some(*c) != walk_in),
        amount: round2(cash * input.exchange_rate.unwrap_or(Decimal::ONE)),
        method: "cash".into(),
        source_kind: "pos".into(),
        source_id: id,
        on: crate::validate::parse_date(&input.issue_date).unwrap_or_else(invoices::today),
        entity: false,
        foreign: false,
    }
}

/// Records it once the sale is issued: a return filed or books closed since must not fail it.
async fn record_cash(st: &AppState, ctx: &CompanyCtx, ev: &crate::aml::Event) -> AppResult<()> {
    let mut tx = ctx.refreshed(&st.db).await?.begin(&st.db).await?;
    crate::aml::after_save(&mut tx, ctx, ev).await?;
    tx.commit().await?;
    Ok(())
}

/// The payments of a sale's (or refund's) tenders. From its switch date a card tender goes to the till's clearing
/// account (`pos`, B062: card payments at the till, by terminal or by hand) until the acquirer pays it out net of fees.
// shortcut: one clearing account for all card payments at the till; one per terminal provider if shops use several.
fn payments(tenders: &[Tender], foreign: &[ForeignCash], date: &str, clearing: &crate::bank::Clearing) -> Vec<Payment> {
    let note =
        foreign.iter().map(|f| format!("{} {} at {}", f.currency, f.amount, f.rate)).collect::<Vec<_>>().join(", ");
    tenders
        .iter()
        .map(|t| Payment {
            id: Uuid::now_v7(),
            date: date.into(),
            amount: t.amount,
            method: means(&t.method).into(),
            account: (t.method == "card").then(|| clearing.code("pos", date)).flatten(),
            reference: match &t.terminal {
                Some(r) => r.reference.clone().or_else(|| r.card.clone()).or_else(|| Some(r.transaction_id.clone())),
                None => (t.method == "cash" && !note.is_empty()).then(|| note.clone()),
            },
            ..Default::default()
        })
        .collect()
}

/// The rate of a sale's currency (AED per unit), refused once older than the day before the sale.
fn sale_rate(settings: &PosSettings, currency: &str, day: time::Date) -> AppResult<Option<Decimal>> {
    if currency == "AED" {
        return Ok(None);
    }
    settings.rate_on(currency, day).map(Some)
}

/// A catalogue price in the sale's currency: as is in its own currency, converted from AED at the sale's rate
/// (to 4 decimals, as invoice prices are kept).
fn price_in(price: Decimal, item_currency: &str, currency: &str, rate: Option<Decimal>) -> Option<Decimal> {
    match rate {
        _ if item_currency == currency => Some(price),
        Some(r) if item_currency == "AED" => {
            Some((price / r).round_dp_with_strategy(4, rust_decimal::RoundingStrategy::MidpointAwayFromZero))
        }
        _ => None,
    }
}

/// How items `ids` were before each change since `since` (their revisions): prices an offline till that copied
/// the catalogue then may still charge.
async fn earlier_items(
    st: &AppState,
    ctx: &CompanyCtx,
    ids: &[Uuid],
    since: OffsetDateTime,
) -> AppResult<HashMap<Uuid, Vec<items::ItemData>>> {
    let rows = sqlx::query(
        "SELECT id, record_id, data FROM revisions WHERE company_id = $1 AND kind = 'items' AND record_id = ANY($2) \
         AND created_at >= $3",
    )
    .bind(ctx.id)
    .bind(ids)
    .bind(since)
    .fetch_all(&st.db)
    .await?;
    let mut out: HashMap<Uuid, Vec<items::ItemData>> = HashMap::new();
    for r in &rows {
        let doc: Value = open_doc(&ctx.dek, "revisions", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        if let Ok(before) = serde_json::from_value(doc["before"].clone()) {
            out.entry(r.get("record_id")).or_default().push(before);
        }
    }
    Ok(out)
}

/// Rings up a sale: catalogue prices, the member's discount limit, tenders; issues the receipt. An offline
/// sale (`offline`) is the same sale made earlier without the network: it keeps its number, time and the
/// prices the till charged; differences from today's catalogue are kept on it and reported, not refused.
async fn sell(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SaleIn>) -> AppResult<Response> {
    can_sell(&ctx)?;
    let session = sale_session(&st, &ctx, req.session_id).await?;
    let mut settings = load_settings(&st, &ctx).await?;
    let mut e = Errors::default();
    e.opt_text("device", &req.device, 64);
    let want = req.offline.as_ref().map(|o| o.seq).or(req.receipt_seq);
    if req.receipt_seq.is_some() && req.receipt_seq != want {
        return Err(AppError::field("receipt_seq", "invalid"));
    }
    // The same sale sent again finds its document: an offline one must say which sale it is.
    if (want.is_some() || req.preview || req.quote.is_some()) && req.client_id.is_none() {
        return Err(AppError::field("client_id", "required"));
    }
    let id = req.client_id.map_or_else(Uuid::now_v7, |c| till_sale_id(session.id, c));
    let hash = request_hash(&(
        req.customer_id,
        &req.currency,
        &req.lines,
        &req.payments,
        &req.notes,
        &req.tax_free_tag,
        &req.quote,
    ));
    if req.preview {
        if req.offline.is_some() || req.quote.is_some() {
            return Err(AppError::field("preview", "invalid"));
        }
        next_number(&session.data, req.device.as_deref(), None)?;
    } else if let Some(done) = replay(&st, &ctx, &session, id, want, None, &hash).await? {
        return Ok(Json(done).into_response());
    }
    if session.status != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    let sold_at = match &req.offline {
        None => OffsetDateTime::now_utc(),
        Some(o) => {
            let at = OffsetDateTime::parse(&o.sold_at, &time::format_description::well_known::Rfc3339).ok();
            let slack = time::Duration::minutes(5);
            match at.filter(|t| *t >= session.opened_at - slack && *t <= OffsetDateTime::now_utc() + slack) {
                Some(t) => t,
                None => return Err(AppError::field("offline.sold_at", "out_of_range")),
            }
        }
    };
    // Without the network: the walk-in customer only, no terminal.
    if req.offline.is_some() && req.customer_id.is_some() {
        e.add("customer_id", "invalid");
    }
    // Before any money is taken; what a card terminal took already is recorded.
    if let Some(c) = req.customer_id.filter(|_| !req.payments.iter().any(|t| t.terminal.is_some())) {
        crate::sanctions::hold_customer(&st, &ctx, c).await?;
    }
    let customer_id = match req.customer_id {
        Some(id) => id,
        None => walk_in(&st, &ctx, &mut settings).await?,
    };
    let day = sold_at.to_offset(time::macros::offset!(+4)).date();
    let opened = session.opened_at.to_offset(time::macros::offset!(+4)).date();
    let currency = req.currency.as_deref().unwrap_or("AED").to_ascii_uppercase();
    let (rate, lines, mut conflicts) = if let Some(quote) = &req.quote {
        e.finish()?;
        let bytes = crate::crypto::b64u_decode(quote).ok_or_else(quote_changed)?;
        let q: SaleQuote = open_doc(&ctx.dek, "pos_quote", id, &bytes).map_err(|_| quote_changed())?;
        if q.customer != customer_id
            || q.currency != currency
            || q.day != day.to_string()
            || q.lines.len() != req.lines.len()
            || !q.lines.iter().zip(&req.lines).all(|(line, requested)| {
                line.item_id == requested.item_id
                    && line.quantity == requested.quantity
                    && line.discount_percent.unwrap_or_default() == requested.discount_percent.unwrap_or_default()
                    && line.lots == requested.lots
            })
        {
            return Err(quote_changed());
        }
        (q.rate, q.lines, Vec::new())
    } else {
        // Without the network the receipt states the tax at the rate it was printed with: kept while the law allows it
        // for that day (Decree-Law Art. 69; VATP004: the day's, or the day before's until that is out).
        let printed = req.rates.get(&currency).copied().filter(|r| {
            let published = settings.published(&currency, *r, opened, day);
            req.offline.is_some() && published.is_some_and(|d| d >= day - time::Duration::days(1))
        });
        let rate = match printed {
            Some(r) => Some(r),
            None => sale_rate(&settings, &currency, day)?,
        };
        if req.lines.is_empty() || req.lines.len() > 200 {
            e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
        }
        let catalogue: HashMap<Uuid, items::Item> =
            items::load_items(&st, &ctx).await?.into_iter().map(|i| (i.id, i)).collect();
        // The customer's price list, else the register's (B153).
        let lists = crate::pricing::load_all(&st, &ctx).await?;
        let customer_list = match req.customer_id {
            Some(c) => crate::customers::load(&st.db, &ctx, c).await.ok().and_then(|c| c.data.price_list_id),
            None => None,
        };
        let list = customer_list.or_else(|| settings.price_list(session.data.register.as_deref()));
        let limit = max_discount(&ctx, &settings);
        // The offline flag is the till's word, not proof: a cashier's offline price must be one the item had since
        // the session opened (the till's copy of the catalogue is from then), within the discount limit.
        let checked = req.offline.is_some() && limit < Decimal::ONE_HUNDRED;
        let earlier = if req.offline.is_some() {
            let ids: Vec<Uuid> = req.lines.iter().filter_map(|l| l.item_id).collect();
            earlier_items(&st, &ctx, &ids, session.opened_at).await?
        } else {
            HashMap::new()
        };
        let mut lines = Vec::new();
        let mut conflicts: Vec<String> =
            printed.and_then(|r| settings.other_rate(&currency, r, day)).into_iter().collect();
        for (i, l) in req.lines.iter().enumerate() {
            // Online the price is the catalogue's, never the request's. Offline, archived items still count (they
            // were sold), at the price the till charged.
            let item =
                l.item_id.and_then(|id| catalogue.get(&id)).filter(|it| req.offline.is_some() || !it.data.archived);
            let listed = |it: &items::Item| {
                let (price, of, _) = crate::pricing::price_for(&lists, list, it, l.quantity, day);
                price_in(price, &of, &currency, rate)
            };
            // The price is now in a currency the till has no rate of: a sale without the network has one it had then.
            let was = |it: &items::Item, d: &items::ItemData| listed(&items::Item { data: d.clone(), ..it.clone() });
            let item = item.map(|it| (it, listed(it))).filter(|(it, now)| {
                let had = || earlier.get(&it.id).into_iter().flatten().any(|d| was(it, d).is_some());
                now.is_some() || (l.unit_price.is_some() && had())
            });
            let Some((item, now)) = item else {
                e.add(format!("lines.{i}.item_id"), "invalid");
                continue;
            };
            let charged = match (&req.offline, l.unit_price) {
                (Some(_), Some(p)) => {
                    e.decimal(&format!("lines.{i}.unit_price"), p, Decimal::ZERO, Decimal::from(MAX), 4);
                    if now != Some(p) {
                        let now = now
                            .map_or_else(|| format!("{} {}", item.data.currency, item.data.price), |x| x.to_string());
                        conflicts.push(format!("{}: sold at {p}, catalogue now {now}", item.data.name));
                    }
                    p
                }
                _ => now.unwrap_or_default(),
            };
            if req.offline.is_some() && item.data.archived {
                conflicts.push(format!("{}: archived since", item.data.name));
            }
            let discount = l.discount_percent.filter(|d| !d.is_zero());
            if discount.is_some_and(|d| d > limit) {
                e.add(format!("lines.{i}.discount_percent"), "discount_limit");
            }
            // Out-of-range input is refused by its own check (here or on validation), never overflows here.
            if checked
                && (Decimal::ZERO..=Decimal::from(MAX)).contains(&charged)
                && discount.is_none_or(|d| (Decimal::ZERO..=limit).contains(&d))
            {
                let net = charged * (Decimal::ONE_HUNDRED - discount.unwrap_or_default());
                let mut had = std::iter::once(&item.data).chain(earlier.get(&item.id).into_iter().flatten());
                // Its price list's price counts as a catalogue price (the till priced it so), each time on the
                // catalogue price it had.
                let at = |c: Decimal| net >= c * (Decimal::ONE_HUNDRED - limit);
                let sold = |d: &items::ItemData| {
                    price_in(d.price, &d.currency, &currency, rate).is_some_and(at) || was(item, d).is_some_and(at)
                };
                if !had.any(|d| !d.archived && sold(d)) {
                    e.add(format!("lines.{i}.unit_price"), "discount_limit");
                }
            }
            let mut d = &item.data;
            if req.offline.is_some() {
                let mut previous = earlier.get(&item.id).into_iter().flatten().filter(|v| !v.archived);
                if let Some(category) = &l.tax_category {
                    let matches =
                        |v: &items::ItemData| v.tax_category == *category && v.exemption_code == l.exemption_code;
                    if !matches(d) {
                        let Some(before) = previous.find(|v| matches(v)) else {
                            e.add(format!("lines.{i}.tax_category"), "invalid");
                            continue;
                        };
                        conflicts.push(format!(
                            "{}: sold with VAT category {}, catalogue now {}",
                            d.name, category, d.tax_category
                        ));
                        d = before;
                    }
                } else if previous.any(|v| v.tax_category != d.tax_category || v.exemption_code != d.exemption_code) {
                    // Older tills did not send the classification. Do not guess if it changed.
                    e.add(format!("lines.{i}.tax_category"), "required");
                }
            }
            lines.push(Line {
                description: d.description.clone().unwrap_or_else(|| d.name.clone()),
                name: Some(d.name.clone()),
                item_type: d.item_type.clone(),
                hs_code: d.hs_code.clone(),
                service_code: d.service_code.clone(),
                quantity: l.quantity,
                unit_code: d.unit_code.clone(),
                unit_price: charged,
                discount_percent: discount,
                tax_category: d.tax_category.clone(),
                exemption_code: d.exemption_code.clone(),
                item_id: Some(item.id),
                lots: l.lots.clone(),
                ..Default::default()
            });
        }
        e.finish()?;
        (rate, lines, conflicts)
    };
    let date = day.to_string();
    let mut input = InvoiceInput {
        customer_id: Some(customer_id),
        issue_date: date.clone(),
        // Paid at the counter: due on the day of supply.
        due_date: Some(date.clone()),
        currency: currency.clone(),
        exchange_rate: rate,
        lines,
        notes: req.notes,
        location_id: session.data.location_id, // the register's
        tax_free_tag: req.tax_free_tag,
        ..Default::default()
    };
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    invoices::sale_registration(&st, &ctx, &input).await?; // before any money is taken
    let totals = calc::compute(&input.lines, &[], rate.unwrap_or(Decimal::ONE));
    let total = totals.tax_inclusive;
    if req.preview {
        let q = SaleQuote { customer: customer_id, currency, day: date, rate, lines: input.lines };
        let quote = crate::crypto::b64u(&seal_doc(&ctx.dek, "pos_quote", id, &q));
        return Ok(
            Json(json!({"quote": quote, "total": total, "lines": q.lines, "exchange_rate": rate})).into_response()
        );
    }
    // Foreign cash at the rate of the sale's day too, never a stale one (an unknown currency: `settle` refuses). Taken
    // without the network, it was valued and changed at the rate printed on the receipt: that one is booked, or the
    // drawer would lack the difference, and the day's is told beside it.
    let mut cash_rates = HashMap::new();
    for c in req.payments.iter().filter_map(|t| t.currency.as_deref()).filter(|c| *c != currency) {
        let printed = req.rates.get(c).copied();
        let kept = printed.filter(|r| req.offline.is_some() && settings.published(c, *r, opened, day).is_some());
        if let Some(r) = kept {
            conflicts.extend(settings.other_rate(c, r, day));
            cash_rates.insert(c.to_string(), r);
        } else if settings.currencies.iter().any(|x| x.code == c) {
            let now = settings.rate_on(c, day)?;
            if req.offline.is_none() && printed.is_some_and(|r| r != now) {
                return Err(quote_changed()); // the change on the till's screen is not what would be booked
            }
            cash_rates.insert(c.to_string(), now);
        }
    }
    let Settled { mut tenders, change, foreign } =
        settle(total, &req.payments, &currency, |c| cash_rates.get(c).copied())?;
    if req.offline.is_some() && tenders.iter().any(|t| t.terminal.is_some()) {
        return Err(AppError::field("payments", "invalid")); // a terminal needs the network
    }
    // The number, the terminal approvals and the draft are taken together under the session lock.
    let mut tx = ctx.begin(&st.db).await?;
    // Loyalty (B155): points redeemed by `loyalty` tenders, within the named customer's points (its row locked, so two
    // tills never spend the same points), and points earned on what it paid otherwise, in whole points.
    let named = Some(customer_id).filter(|c| Some(*c) != settings.walk_in_customer_id);
    let used: Decimal = tenders.iter().filter(|t| t.method == "loyalty").map(|t| t.amount).sum();
    let (mut points, mut redeemed, mut point_value) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    match (&settings.loyalty, named) {
        (Some(l), Some(c)) if currency == "AED" => {
            if !used.is_zero() {
                if req.offline.is_some() {
                    return Err(AppError::field("payments", "invalid")); // points are checked online
                }
                lock_points(&mut tx, &ctx, c).await?;
                redeemed = (used / l.value).round_dp(4);
                if redeemed > points_left(&mut tx, &ctx, &settings, c).await? {
                    return Err(AppError::field("payments", "loyalty_balance"));
                }
            }
            (points, point_value) = (((total - used) * l.earn).floor(), l.value);
        }
        _ if !used.is_zero() => return Err(AppError::field("payments", "invalid")),
        _ => {}
    }
    let mut data = lock_data(&mut tx, &ctx, session.id).await?;
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM invoices WHERE id = $1)").bind(id).fetch_one(&mut *tx).await?;
    if taken {
        // The same sale, sent twice at once: the first one took the lock.
        drop(tx);
        let done = replay(&st, &ctx, &session, id, want, None, &hash)
            .await?
            .ok_or_else(|| AppError::conflict("sale_conflict", "Send the sale again"))?;
        return Ok(Json(done).into_response());
    }
    let cash: Decimal = tenders.iter().filter(|t| t.method == "cash").map(|t| t.amount).sum();
    let cash_ev = cash_event(id, &input, cash, settings.walk_in_customer_id);
    if cash > Decimal::ZERO {
        crate::aml::before_save(&st, &ctx, &cash_ev).await?;
    }
    let seq = next_number(&data, req.device.as_deref(), want)?;
    if data.series.is_empty() {
        data.series = format!("{}{}-", settings.prefix, session.number); // a session opened before registers had series
    }
    use_ops(&mut data, &mut tenders, "sale", None, &currency, id)?;
    data.receipts = seq;
    store_data(&mut tx, &ctx, session.id, &data).await?;
    let number = receipt_number(&data.series, seq);
    let clearing = crate::bank::Clearing::load(&st, &ctx).await?;
    let doc = InvoiceDoc {
        payment_means_text: document_means(&mut input, &tenders),
        payments: payments(&tenders, &foreign, &date, &clearing),
        input,
        created_by: Some(ctx.auth.user_id),
        // Sold without the network: batches and serials gone meanwhile are left unassigned, not refused; it was
        // issued when it was sold (its e-invoice's IssueTime, `invoices::issue_in_series`).
        offline: req.offline.is_some(),
        issued_at: req.offline.is_some().then(|| rfc3339(sold_at)),
        ..Default::default()
    };
    let sale = SaleData {
        tenders,
        change,
        foreign,
        sold_at: Some(rfc3339(sold_at)),
        offline: req.offline.is_some(),
        conflicts,
        request_hash: Some(hash),
        seq: Some(seq),
        points,
        redeemed,
        point_value,
        terms: (!points.is_zero() || !redeemed.is_zero()).then(|| settings.terms()),
        award: (points > Decimal::ZERO).then(|| award(totals.tax_exclusive, points * point_value)),
        ..Default::default()
    };
    insert_pending(&mut tx, &ctx, id, &doc, session.id, None, &sale).await?;
    tx.commit().await?;
    issue(&st, &ctx, id, session.id, Some(&number)).await?;
    if cash > Decimal::ZERO {
        record_cash(&st, &ctx, &cash_ev).await?;
    }
    // Beside `invoice.issued`, which the issue wrote with the posting.
    ctx.audit(&st.db, "pos.sale", json!({ "invoice_id": id, "session_id": session.id, "offline": sale.offline })).await;
    Ok((StatusCode::CREATED, Json(receipt(&st, &ctx, id).await?)).into_response())
}

/// What points worth `worth` take of a sale's `net` price, the goods and the points each at its own selling price
/// (IFRS 15.74, B42).
fn award(net: Decimal, worth: Decimal) -> Decimal {
    round2((net * worth).checked_div(net + worth).unwrap_or_default())
}

/// Quantities already returned per line of `sale`, by refunds issued or still being issued.
async fn returned(db: &mut PgConnection, ctx: &CompanyCtx, sale: Uuid) -> AppResult<HashMap<usize, Decimal>> {
    let rows = sqlx::query("SELECT invoice_id, data FROM pos_sales WHERE refund_of = $1 AND company_id = $2")
        .bind(sale)
        .bind(ctx.id)
        .fetch_all(db)
        .await?;
    let mut out: HashMap<usize, Decimal> = HashMap::new();
    for r in rows {
        let data: SaleData =
            open_doc(&ctx.dek, "pos_sales", r.get("invoice_id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        for (line, qty) in data.returned {
            *out.entry(line).or_default() += qty;
        }
    }
    Ok(out)
}

/// The receipt: the issued document (with the seller as issued), its tenders and change, and for a sale the
/// refunds made against it.
async fn receipt(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Value> {
    let row =
        sqlx::query("SELECT session_id, refund_of, data FROM pos_sales WHERE invoice_id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    let (session, refund_of): (Uuid, Option<Uuid>) = (row.get("session_id"), row.get("refund_of"));
    // A cashier reads its own sessions' receipts (to print again) and, when it may refund, any POS sale.
    if ctx.role < Role::Viewer {
        let own: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pos_sessions WHERE id = $1 AND user_id = $2)")
            .bind(session)
            .bind(ctx.auth.user_id)
            .fetch_one(&st.db)
            .await?;
        if !own && !(refund_of.is_none() && can_refund(ctx, &load_settings(st, ctx).await?)) {
            return Err(AppError::not_found());
        }
    }
    let sale: SaleData = open_doc(&ctx.dek, "pos_sales", id, row.get::<Vec<u8>, _>("data").as_slice())?;
    let s = invoices::load(st, ctx, id).await?;
    if !s.issued() {
        return Err(AppError::not_found());
    }
    let mut doc = s.to_json(None);
    doc["seller"] = json!(s.doc.seller);
    let back = returned(&mut *st.db.acquire().await?, ctx, id).await?;
    let refunds: Vec<Value> = sqlx::query(
        "SELECT i.id, i.number FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.refund_of = $1 AND p.company_id = $2 AND i.status = 'issued' ORDER BY p.created_at",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?
    .iter()
    .map(|r| json!({ "id": r.get::<Uuid, _>("id"), "number": r.get::<Option<String>, _>("number") }))
    .collect();
    Ok(json!({
        "document": doc, "session_id": session, "refund_of": refund_of,
        "tenders": sale.tenders, "change": sale.change, "foreign": sale.foreign, "sold_at": sale.sold_at,
        "offline": sale.offline, "conflicts": sale.conflicts,
        "returned": (0..s.doc.input.lines.len()).map(|i| back.get(&i).copied().unwrap_or_default()).collect::<Vec<_>>(),
        "refunds": refunds,
        // The cards it was paid with on terminals and what each has left to pay back.
        "cards": match refund_of {
            None if sale.tenders.iter().any(|t| t.terminal.is_some()) => json!(paid_on_terminal(st, ctx, id).await?.0),
            _ => json!([]),
        },
    }))
}

async fn read_sale(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    Ok(Json(receipt(&st, &ctx, id).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SaleQuery {
    number: String,
}

/// A receipt by its number (typed or scanned at the till, for a refund).
async fn find_sale(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<SaleQuery>) -> AppResult<Json<Value>> {
    let id: Uuid = sqlx::query_scalar(
        "SELECT p.invoice_id FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.company_id = $1 AND upper(i.number) = upper($2)",
    )
    .bind(ctx.id)
    .bind(q.number.trim())
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Json(receipt(&st, &ctx, id).await?))
}

/// The catalogue as the till needs it: what sells, at what price, and how many are in stock; never cost or
/// stock value. Active AED items only.
async fn till_items(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let all = items::load_items(&st, &ctx).await?;
    let stock = items::valuations(&st, &ctx, &all).await?;
    // At the price list of the member's open session's register (B153), for one unit today.
    let settings = load_settings(&st, &ctx).await?;
    let session = own_session(&st, &ctx).await?;
    let list = settings.price_list(session.as_ref().and_then(|s| s.data.register.as_deref()));
    let lists = crate::pricing::load_all(&st, &ctx).await?;
    let used = list.and_then(|id| lists.iter().find(|l| l.id == id)).map(|l| &l.data).filter(|l| !l.archived);
    let today = crate::invoices::today();
    Ok(Json(
        all.iter()
            .filter(|i| !i.data.archived && i.data.currency == "AED")
            .map(|i| {
                let d = &i.data;
                let (price, currency, _) = crate::pricing::price_for(&lists, list, i, Decimal::ONE, today);
                let price = if currency == "AED" { price } else { d.price };
                // The list's prices by quantity and its days, to price a cart without the network as `sell` does.
                let by_quantity = used.map(|l| {
                    let steps =
                        l.steps(i).into_iter().map(|b| json!({ "min_quantity": b.min_quantity, "price": b.price }));
                    json!({ "currency": l.currency, "valid_from": l.valid_from, "valid_to": l.valid_to,
                            "prices": steps.collect::<Vec<_>>() })
                });
                json!({ "id": i.id, "name": d.name, "description": d.description, "sku": d.sku, "barcode": d.barcode,
                        "category": d.category, "item_type": d.item_type, "unit_code": d.unit_code, "price": price,
                        "currency": d.currency, "tax_category": d.tax_category, "exemption_code": d.exemption_code,
                        "catalogue_price": d.price, "list": by_quantity,
                        "tourist_refund_excluded": d.tourist_refund_excluded,
                        "on_hand": stock.get(&i.id).map(|v| v.on_hand), "tracking": d.tracking })
            })
            .collect(),
    ))
}

/// What a scanned code is at the till: an item, with the batch or serial a GS1 code or a serial names.
async fn till_scan(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<crate::lots::CodeQuery>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    Ok(Json(json!({ "matches": crate::lots::lookup(&st, &ctx, &q.code, true).await? })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CustomerQuery {
    q: String,
}

/// Customers to sell to by name: searched by name or TRN (at least 2 characters), at most 20, with only what
/// choosing one needs (no contact details, no balances).
async fn till_customers(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<CustomerQuery>,
) -> AppResult<Json<Vec<Value>>> {
    let q = q.q.trim().to_lowercase();
    if q.chars().count() < 2 {
        return Ok(Json(Vec::new()));
    }
    let hit = |c: &customers::Customer| {
        [Some(&c.data.name), c.data.legal_name.as_ref(), c.data.trn.as_ref()]
            .into_iter()
            .flatten()
            .any(|f| f.to_lowercase().contains(&q))
    };
    Ok(Json(
        customers::load_all(&st.db, &ctx)
            .await?
            .iter()
            .filter(|c| hit(c))
            .take(20)
            .map(|c| {
                let consumer = pint_ae::consumer(&InvoiceInput::default(), &c.data);
                json!({ "id": c.id, "name": c.data.name, "trn": c.data.trn, "consumer": consumer })
            })
            .collect(),
    ))
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RefundLine {
    /// Index of the line on the sale.
    pub line: usize,
    pub quantity: Decimal,
    /// The serials or batches that come back (of those sold on the line); default: the first ones sold.
    pub lots: Vec<crate::items::LotLine>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RefundIn {
    pub lines: Vec<RefundLine>,
    /// A card refund already approved on a terminal (`POST /pos/terminal/refund`); none: refunded by hand.
    pub terminal: Option<TerminalRef>,
    /// Card refunds approved on terminals, one per card of a sale paid on several (B156): each pays back its approved
    /// amount, the rest goes back as `method` says.
    pub terminals: Vec<TerminalRef>,
    /// How the money goes back: cash (from this drawer), card or loyalty points.
    pub method: String,
    pub reason: Option<String>,
    /// The till's id for this refund, the same on every retry (as a sale's `client_id`).
    pub client_id: Option<Uuid>,
    /// Original register. A retry may find its receipt here even after the cashier has opened another one.
    pub session_id: Option<Uuid>,
    /// Only work out the refund (its lines and total, what a terminal is asked to pay back); nothing is kept.
    pub preview: bool,
}

/// Allocates the rounding of a sale's refunds so that they add up to the sale exactly. VAT is worked out per
/// document and category (`calc::compute`), so returning two units of AED 0.10 one by one would pay back
/// 0.11 twice for a sale of 0.21. Per VAT category: a refund that returns the rest of the category takes
/// exactly the net that is left (`rest`), and so the VAT that is left; a partial one moves its net by a few
/// fils at most, toward less, so that the rest still carries the VAT that is left (`tax_rest`); goods given free come
/// back for nothing. The fils go on the largest line if it had no discount and its unit precision permits it, otherwise
/// on a separate allowance or charge in the same VAT category. Keeping the original lines preserves return quantities,
/// discounts and lot allocations.
pub fn allocate_rounding(
    lines: &mut [Line],
    rest: impl Fn(&str) -> (Decimal, Decimal),
    complete: impl Fn(&str) -> bool,
) -> AppResult<Vec<calc::Adjustment>> {
    let mut adjustments = Vec::new();
    let cent = Decimal::new(1, 2);
    let now = calc::compute(lines, &[], Decimal::ONE);
    for b in &now.breakdown {
        let cat = b.category.as_str();
        let tax = |n: Decimal| round2(n * calc::charged_rate(cat) / Decimal::ONE_HUNDRED);
        let (rest, tax_rest) = rest(cat);
        let n = if complete(cat) {
            rest
        } else if b.taxable.is_zero() {
            b.taxable
        } else {
            (0..=20i64)
                .flat_map(|k| [b.taxable - cent * Decimal::from(k), b.taxable + cent * Decimal::from(k)])
                .find(|n| *n > Decimal::ZERO && *n < rest && tax(*n) + tax(rest - *n) == tax_rest)
                .unwrap_or(b.taxable.min(rest))
        };
        // VAT Executive Regulation Art. 61. Ten fils at 5% carry one fil, yet
        // every split into two positive amounts would round both taxes to zero.
        if tax(n) + tax(rest - n) != tax_rest {
            return Err(AppError::field("lines", "refund_together"));
        }
        let shift = n - b.taxable;
        let line = (0..lines.len()).filter(|i| lines[*i].tax_category == cat).max_by_key(|i| now.lines[*i].net);
        let Some(i) = line.filter(|_| !shift.is_zero()) else { continue };
        let (target, quantity) = (now.lines[i].net + shift, lines[i].quantity);
        let price = (target / quantity).round_dp_with_strategy(4, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
        let discounted = !lines[i].discount_percent.unwrap_or_default().is_zero();
        if !discounted && target > Decimal::ZERO && round2(quantity * price) == target {
            lines[i] = Line { unit_price: price, discount_percent: None, ..lines[i].clone() };
        } else {
            adjustments.push(calc::Adjustment {
                charge: shift > Decimal::ZERO,
                reason: Some("Refund rounding".into()),
                amount: Some(shift.abs()),
                tax_category: cat.into(),
                exemption_code: lines[i].exemption_code.clone(),
                ..Default::default()
            });
        }
    }
    Ok(adjustments)
}

/// The line discounts of the `units` (by line) of a sale that came back, in AED: each line's share of its discount is
/// rounded on all of its units returned so far, so the parts of a full return add up to the discount given.
fn discount_back(sale: &InvoiceDoc, units: impl Fn(usize) -> Decimal) -> Decimal {
    let totals = sale.totals();
    let lines = sale.input.lines.iter().zip(&totals.lines).enumerate();
    let back = lines.map(|(j, (l, t))| round2(t.discount * units(j) / l.quantity)).sum::<Decimal>();
    round2(back * sale.fx())
}

/// Returns goods of a POS sale: a credit note for the returned quantities at the sale's prices and
/// discounts (reason DL8.61.1.D, goods returned: VAT law Art. 61(1)(d)), with the refund paid.
async fn refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RefundIn>,
) -> AppResult<Response> {
    can_sell(&ctx)?;
    if !can_refund(&ctx, &load_settings(&st, &ctx).await?) {
        return Err(AppError::forbidden());
    }
    let session = sale_session(&st, &ctx, req.session_id).await?;
    // The same refund sent again (an answer lost, a restart before it was issued) finds its credit note. A
    // preview has no side effects: it never replays (which may issue an interrupted refund) and keeps nothing.
    let hash = request_hash(&req);
    let cn = req.client_id.filter(|_| !req.preview).map_or_else(Uuid::now_v7, |c| till_sale_id(session.id, c));
    if !req.preview {
        if let Some(done) = replay(&st, &ctx, &session, cn, None, Some(id), &hash).await? {
            return Ok(Json(done).into_response());
        }
    }
    if session.status != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    let orig = invoices::load(&st, &ctx, id).await?;
    if !orig.issued() || orig.kind != "invoice" {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    let mut e = Errors::default();
    if req.lines.is_empty() || req.lines.len() > 200 {
        e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
    }
    if !TENDERS.contains(&req.method.as_str()) || (req.method == "loyalty" && orig.doc.input.currency != "AED") {
        e.add("method", "invalid");
    }
    e.opt_text("reason", &req.reason, 500);
    e.finish()?;
    // Before any money is given back; what a terminal gave back already is recorded.
    if let Some(c) = orig.doc.input.customer_id.filter(|_| req.terminal.is_none() && req.terminals.is_empty()) {
        crate::sanctions::hold_customer(&st, &ctx, c).await?;
    }
    let locations = inventory::load_locations(&st, &ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_refunds(&mut tx, id).await?;
    // Locks the sale, so two refunds of it never both pass the quantity check below.
    let linked: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM pos_sales WHERE invoice_id = $1 AND company_id = $2 AND refund_of IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(till) = linked else {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    };
    let till: SaleData = open_doc(&ctx.dek, "pos_sales", id, &till)?;
    // The same refund sent twice at once: the first one took the lock.
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM invoices WHERE id = $1)").bind(cn).fetch_one(&mut *tx).await?;
    if taken {
        drop(tx);
        let done = replay(&st, &ctx, &session, cn, None, Some(id), &hash).await?;
        return Ok(
            Json(done.ok_or_else(|| AppError::conflict("sale_conflict", "Send the refund again"))?).into_response()
        );
    }
    let back = returned(&mut tx, &ctx, id).await?;
    // What the earlier refunds of the sale (issued or being issued) took, per VAT category, and the batches and
    // serials each sold line already brought back.
    let earlier = sqlx::query(
        "SELECT i.id, i.data, p.data AS sale FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.refund_of = $1 AND p.company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?;
    let mut taken_before: Vec<calc::Totals> = Vec::new();
    let mut lots_back: HashMap<usize, Vec<crate::items::LotLine>> = HashMap::new();
    // Points the sale earned that its earlier refunds already took back (negative).
    let mut points_back = Decimal::ZERO;
    for r in &earlier {
        let doc: InvoiceDoc = open_doc(&ctx.dek, "invoices", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        let sale: SaleData = open_doc(&ctx.dek, "pos_sales", r.get("id"), r.get::<Vec<u8>, _>("sale").as_slice())?;
        points_back += sale.points;
        // A refund's lines follow its `returned` entries (`taken` below).
        for ((line, _), l) in sale.returned.iter().zip(&doc.input.lines) {
            lots_back.entry(*line).or_default().extend(l.lots.iter().cloned());
        }
        taken_before.push(doc.totals());
    }
    let mut e = Errors::default();
    let mut lines = Vec::new();
    let mut taken: Vec<(usize, Decimal)> = Vec::new();
    for (i, r) in req.lines.iter().enumerate() {
        let Some(sold) = orig.doc.input.lines.get(r.line) else {
            e.add(format!("lines.{i}.line"), "invalid");
            continue;
        };
        let left = sold.quantity
            - back.get(&r.line).copied().unwrap_or_default()
            - taken.iter().filter(|(l, _)| *l == r.line).map(|(_, q)| *q).sum::<Decimal>();
        if r.quantity <= Decimal::ZERO || r.quantity > left {
            e.add(format!("lines.{i}.quantity"), "out_of_range");
            continue;
        }
        taken.push((r.line, r.quantity));
        // What comes back is what the line sold and did not bring back yet: by default its first batches or
        // serials left.
        let back_now = lots_back.entry(r.line).or_default();
        let open = crate::items::LotLine::minus(&sold.lots, back_now);
        let units = |ls: &[crate::items::LotLine], lot: &Option<String>| {
            crate::items::LotLine::total(ls.iter().filter(|x| x.lot == *lot))
        };
        if r.lots.iter().any(|l| l.lot.is_some() && units(&r.lots, &l.lot) > units(&open, &l.lot)) {
            e.add(format!("lines.{i}.lots"), "invalid");
        }
        let lots = match r.lots.is_empty() {
            true => crate::items::LotLine::first(&open, r.quantity),
            false => r.lots.clone(),
        };
        back_now.extend(lots.iter().cloned());
        lines.push(Line { quantity: r.quantity, lots, ..sold.clone() });
    }
    e.finish()?;
    let sold = orig.doc.totals();
    let of = |t: &calc::Totals, cat: &str| {
        t.breakdown.iter().find(|b| b.category == cat).map_or((Decimal::ZERO, Decimal::ZERO), |b| (b.taxable, b.tax))
    };
    let rest = |cat: &str| {
        let (n, t) = of(&sold, cat);
        taken_before.iter().map(|x| of(x, cat)).fold((n, t), |(n, t), (a, b)| (n - a, t - b))
    };
    let before = |j: usize| back.get(&j).copied().unwrap_or_default();
    let after = |j: usize| before(j) + taken.iter().filter(|(x, _)| *x == j).map(|(_, q)| *q).sum::<Decimal>();
    // A category is returned in full once every line of it is that was not given free.
    let complete = |cat: &str| {
        let mut of_cat = orig.doc.input.lines.iter().enumerate().filter(|(_, l)| l.tax_category == cat);
        of_cat.all(|(j, l)| after(j) == l.quantity || sold.lines[j].net.is_zero())
    };
    let discount = discount_back(&orig.doc, after) - discount_back(&orig.doc, before);
    let adjustments = allocate_rounding(&mut lines, rest, complete)?;
    let mut input = invoices::note_input(&orig, false, Some(lines), Some("DL8.61.1.D".into()), req.reason);
    input.adjustments = adjustments;
    // The goods go back where the sale took them from; once that location is archived, to this register's.
    if input.location_id.is_some_and(|l| !locations.iter().any(|x| x.id == l && !x.data.archived)) {
        input.location_id = session.data.location_id;
    }
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    let total = calc::compute_doc(&input.lines, &input.adjustments, &[], Decimal::ONE).tax_inclusive;
    if req.preview {
        return Ok(
            Json(json!({ "total": total, "lines": input.lines, "adjustments": input.adjustments })).into_response()
        );
    }
    let card_back = req.terminal.clone().filter(|_| req.method == "card");
    let mut tenders: Vec<Tender> = Vec::new();
    // The same lock order as a redemption. Keep the customer's points reserved until the draft commits.
    if let Some(c) = orig.doc.input.customer_id.filter(|_| till.points > Decimal::ZERO) {
        lock_points(&mut tx, &ctx, c).await?;
    }
    // A card refund approved on a terminal (`terminal_refund`) is recorded once, for exactly its amount.
    let mut data = lock_data(&mut tx, &ctx, session.id).await?;
    let approved = |r: &TerminalRef| {
        let op = r.operation.and_then(|o| data.terminal_ops.iter().find(|x| x.id == o));
        round2(op.map(|o| o.tx.as_ref().and_then(|t| t.amount).unwrap_or(o.amount)).unwrap_or_default())
    };
    let mut rest = total;
    for r in &req.terminals {
        let amount = approved(r);
        rest -= amount;
        tenders.push(Tender { method: "card".into(), amount, currency: None, terminal: Some(r.clone()) });
    }
    if rest < Decimal::ZERO || req.terminals.len() > 10 {
        return Err(AppError::field("terminals", "out_of_range"));
    }
    if !rest.is_zero() {
        let terminal = card_back.filter(|_| req.terminals.is_empty());
        tenders.push(Tender { method: req.method.clone(), amount: rest, currency: None, terminal });
    }
    use_ops(&mut data, &mut tenders, "refund", Some(id), &input.currency, cn)?;
    // Card refunds of the sale a terminal approved (or may still approve) that no refund recorded yet, at this register
    // or any other, paid the customer back or may have: this refund pays only what they leave of the sale.
    let others = open_refunds_elsewhere(&mut tx, &ctx, session.id, id).await?;
    let waiting: Decimal = data
        .terminal_ops
        .iter()
        .filter(|o| o.kind == "refund" && o.sale_id == Some(id) && o.open())
        .chain(&others)
        .map(|o| o.amount)
        .sum();
    let refunded: Decimal = taken_before.iter().map(|t| t.tax_inclusive).sum();
    if !waiting.is_zero() && total + refunded + waiting > orig.doc.totals().tax_inclusive {
        return Err(AppError::conflict(
            "terminal_refund_open",
            "A card refund of this sale is waiting to be recorded: record it first",
        ));
    }
    store_data(&mut tx, &ctx, session.id, &data).await?;
    let clearing = crate::bank::Clearing::load(&st, &ctx).await?;
    let doc = InvoiceDoc {
        payment_means_text: document_means(&mut input, &tenders),
        payments: payments(&tenders, &[], &input.issue_date, &clearing),
        input,
        created_by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    // Loyalty (B155): the refund takes back the points its share of the sale earned (never more than are left), and a
    // refund paid back as points gives them back.
    let settings = load_settings(&st, &ctx).await?;
    let sale_total = orig.doc.totals().tax_inclusive;
    let back: Decimal = tenders.iter().filter(|t| t.method == "loyalty").map(|t| t.amount).sum();
    let value = if back.is_zero() {
        till.point_value
    } else {
        // A new award must be spendable for exactly the amount credited at today's redemption rate.
        settings
            .loyalty
            .as_ref()
            .filter(|_| orig.doc.input.customer_id != settings.walk_in_customer_id)
            .ok_or_else(|| AppError::field("method", "invalid"))?
            .value
    };
    // Points already spent cannot come back: never more than the customer has left.
    let take_back = match (till.points > Decimal::ZERO && !sale_total.is_zero(), orig.doc.input.customer_id) {
        // Round the cumulative entitlement once, then deduct withdrawals made by earlier refunds.
        (true, Some(c)) => ((till.points * ((refunded + total) / sale_total)).round() + points_back)
            .min(till.points + points_back)
            .min(points_left(&mut tx, &ctx, &settings, c).await?),
        _ => Decimal::ZERO,
    };
    let sale = SaleData {
        tenders,
        request_hash: Some(hash),
        returned: taken,
        sold_at: Some(rfc3339(OffsetDateTime::now_utc())),
        points: -take_back.max(Decimal::ZERO),
        redeemed: if back.is_zero() { Decimal::ZERO } else { -(back / value).round_dp(4) },
        point_value: value,
        terms: (!take_back.is_zero() || !back.is_zero()).then(|| settings.terms()),
        discount: Some(discount),
        ..Default::default()
    };
    insert_pending(&mut tx, &ctx, cn, &doc, session.id, Some(id), &sale).await?;
    tx.commit().await?;
    issue(&st, &ctx, cn, session.id, None).await?;
    ctx.audit(&st.db, "pos.refund", json!({ "credit_note_id": cn, "invoice_id": id, "session_id": session.id })).await;
    Ok((StatusCode::CREATED, Json(receipt(&st, &ctx, cn).await?)).into_response())
}

// ---------------------------------------------------------------------------
// Card terminals (terminal plugins, `plugins::terminal`)
// ---------------------------------------------------------------------------

async fn list_terminals(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Terminal>>> {
    can_sell(&ctx)?;
    Ok(Json(terminal::terminals(&st, &ctx).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TerminalIn {
    /// The till's id for this payment or refund (`TerminalOp`), the same on every retry.
    operation: Option<Uuid>,
    install: String,
    terminal: String,
    amount: Decimal,
    currency: Option<String>,
    /// A refund: the sale whose card is paid back, and which of its cards (its `transaction_id`; default: the first
    /// with something left).
    sale_id: Option<Uuid>,
    card: Option<String>,
    /// A refund of a terminal approval no sale recorded (instead of `sale_id`): paid back in full.
    approval: Option<Uuid>,
}

/// An operation as the till sees it: the plugin's latest answer and the operation id.
fn op_json(op: &TerminalOp) -> Json<Value> {
    let mut v = json!(op.tx.clone().unwrap_or_else(|| TerminalTx { status: "pending".into(), ..Default::default() }));
    v["operation"] = json!(op.id);
    Json(v)
}

fn amount_ok(amount: Decimal) -> AppResult<()> {
    let mut e = Errors::default();
    if amount <= Decimal::ZERO {
        e.add("amount", "out_of_range");
    } else {
        e.decimal("amount", amount, Decimal::ZERO, Decimal::from(MAX), 2);
    }
    e.finish()
}

/// Finds the operation the till names, or adds it (`admit` checks a new one) before anything reaches the
/// provider. The same id must ask the same thing again (`409 operation_mismatch`).
async fn start_op(
    st: &AppState,
    ctx: &CompanyCtx,
    session: Uuid,
    want: TerminalOp,
    admit: impl FnOnce(&SessionData) -> AppResult<Option<TerminalOp>>,
) -> AppResult<TerminalOp> {
    let mut tx = ctx.begin(&st.db).await?;
    let data = lock_data(&mut tx, ctx, session).await?;
    add_op(tx, ctx, session, data, want, admit).await
}

/// `start_op` on the session's `data` locked in `tx`.
async fn add_op(
    mut tx: crate::db::Tx,
    ctx: &CompanyCtx,
    session: Uuid,
    mut data: SessionData,
    want: TerminalOp,
    admit: impl FnOnce(&SessionData) -> AppResult<Option<TerminalOp>>,
) -> AppResult<TerminalOp> {
    if let Some(op) = data.terminal_ops.iter().find(|o| o.id == want.id) {
        let same = TerminalOp { tx: op.tx.clone(), used_by: op.used_by, at: op.at.clone(), ..want } == *op;
        return if same {
            Ok(op.clone())
        } else {
            Err(AppError::conflict("operation_mismatch", "This operation id was used for another payment"))
        };
    }
    if let Some(op) = admit(&data)? {
        return Ok(op);
    }
    let want = TerminalOp { at: Some(rfc3339(OffsetDateTime::now_utc())), ..want };
    data.terminal_ops.push(want.clone());
    store_data(&mut tx, ctx, session, &data).await?;
    tx.commit().await?;
    Ok(want)
}

/// Where an operation stands, asked by the server itself: sent again under the same reference while the
/// plugin never answered (the provider finds it by that reference, so it never charges twice), else its
/// status. The answer is kept; a final one never changes again.
async fn run_op(st: &AppState, ctx: &CompanyCtx, session: Uuid, op: TerminalOp) -> AppResult<TerminalOp> {
    if op.status() != "pending" {
        return Ok(op);
    }
    let reference = op.id.simple().to_string();
    let answer = match (&op.tx, op.kind.as_str()) {
        (Some(t), _) => terminal::status(st, ctx, &op.install, &op.terminal, &t.transaction_id).await?,
        (None, "sale") => {
            terminal::sale(st, ctx, &op.install, &op.terminal, op.amount, &op.currency, &reference).await?
        }
        (None, _) => {
            // The payment paid back: the sale's terminal tender, or an approval no sale recorded.
            let paid = match op.approval {
                Some(a) => {
                    let blob: Vec<u8> =
                        sqlx::query_scalar("SELECT data FROM pos_sessions WHERE id = $1 AND company_id = $2")
                            .bind(session)
                            .bind(ctx.id)
                            .fetch_one(&st.db)
                            .await?;
                    let data: SessionData = open_doc(&ctx.dek, "pos_sessions", session, &blob)?;
                    let approval = data.terminal_ops.into_iter().find(|o| o.id == a).and_then(|o| o.tx);
                    approval.ok_or_else(AppError::not_found)?.transaction_id
                }
                None => match &op.card {
                    Some(card) => card.clone(),
                    None => paid_on_terminal(st, ctx, op.sale_id.unwrap_or_default()).await?.0[0]
                        .paid
                        .transaction_id
                        .clone(),
                },
            };
            terminal::refund(st, ctx, &op.install, &op.terminal, &paid, op.amount, &op.currency, &reference).await?
        }
    };
    keep_answer(st, ctx, session, op.id, answer).await
}

/// Keeps a plugin's answer on its operation (a final one never changes again; an unchanged poll writes nothing).
async fn keep_answer(
    st: &AppState,
    ctx: &CompanyCtx,
    session: Uuid,
    id: Uuid,
    answer: TerminalTx,
) -> AppResult<TerminalOp> {
    let mut tx = ctx.begin(&st.db).await?;
    let mut data = lock_data(&mut tx, ctx, session).await?;
    let kept = data.terminal_ops.iter_mut().find(|o| o.id == id).ok_or_else(AppError::not_found)?;
    if kept.status() != "pending" || kept.tx.as_ref() == Some(&answer) {
        return Ok(kept.clone());
    }
    kept.tx = Some(answer);
    // An unrecorded approval paid back in full: both are settled, no document follows (nothing was sold).
    if let Some(paid) = kept.approval.filter(|_| kept.status() == "approved") {
        kept.used_by = Some(id);
        if let Some(a) = data.terminal_ops.iter_mut().find(|o| o.id == paid) {
            a.used_by = Some(id);
        }
    }
    let kept = data.terminal_ops.iter().find(|o| o.id == id).cloned().expect("found above");
    store_data(&mut tx, ctx, session, &data).await?;
    tx.commit().await?;
    Ok(kept)
}

/// An operation of this member's open session.
async fn find_op(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<(Uuid, TerminalOp)> {
    let session = own_session(st, ctx).await?.ok_or_else(no_session)?;
    let op = session.data.terminal_ops.iter().find(|o| Some(o.id) == id).cloned().ok_or_else(AppError::not_found)?;
    Ok((session.id, op))
}

/// Sends a card payment to a terminal; the till then polls `status` and may `cancel`, always naming the
/// operation. Only with an open session of this member: the payment is for the sale on the till.
async fn terminal_sale(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    amount_ok(req.amount)?;
    let id = req.operation.ok_or_else(|| AppError::field("operation", "required"))?;
    let currency = req.currency.unwrap_or_else(|| "AED".into()).to_ascii_uppercase();
    let want = TerminalOp {
        id,
        kind: "sale".into(),
        install: req.install,
        terminal: req.terminal,
        amount: req.amount,
        currency,
        ..Default::default()
    };
    let op = start_op(&st, &ctx, session.id, want, |_| Ok(None)).await?;
    Ok(op_json(&run_op(&st, &ctx, session.id, op).await?))
}

async fn terminal_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let (session, op) = find_op(&st, &ctx, req.operation).await?;
    Ok(op_json(&run_op(&st, &ctx, session, op).await?))
}

async fn terminal_cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let (session, op) = find_op(&st, &ctx, req.operation).await?;
    let op = if op.tx.is_none() { run_op(&st, &ctx, session, op).await? } else { op };
    let Some(sent) = op.tx.clone().filter(|t| t.status == "pending") else { return Ok(op_json(&op)) };
    let answer = terminal::cancel(&st, &ctx, &op.install, &op.terminal, &sent.transaction_id).await?;
    Ok(op_json(&keep_answer(&st, &ctx, session, op.id, answer).await?))
}

/// A card payment of a POS sale made on a terminal: its tender, what is left of it to pay back (the card refunds
/// recorded against it taken off) and its place among the sale's cards.
#[derive(Clone, Debug, Serialize)]
struct PaidCard {
    #[serde(flatten)]
    paid: TerminalRef,
    amount: Decimal,
    left: Decimal,
}

/// The cards a POS sale was paid with on terminals, each with what is left to pay back (B156: a sale paid on two cards
/// refunds each its own share), and what all its refunds paid back. A refund recorded before refunds named their card
/// counts against the first.
async fn paid_on_terminal(st: &AppState, ctx: &CompanyCtx, sale: Uuid) -> AppResult<(Vec<PaidCard>, Decimal)> {
    let rows = sqlx::query(
        "SELECT invoice_id, refund_of, data FROM pos_sales WHERE company_id = $1 AND (invoice_id = $2 OR refund_of = $2)",
    )
    .bind(ctx.id)
    .bind(sale)
    .fetch_all(&st.db)
    .await?;
    let (mut cards, mut back, mut refunded) =
        (Vec::<PaidCard>::new(), Vec::<(Option<String>, Decimal)>::new(), Decimal::ZERO);
    for r in &rows {
        let data: SaleData =
            open_doc(&ctx.dek, "pos_sales", r.get("invoice_id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        let card = data.tenders.iter().filter_map(|t| Some((t.terminal.as_ref()?, t.amount)));
        if r.get::<Option<Uuid>, _>("refund_of").is_some() {
            back.extend(card.map(|(t, amount)| (t.refunds.clone(), amount)));
            refunded += data.tenders.iter().map(|t| t.amount).sum::<Decimal>();
        } else {
            cards = card.map(|(t, amount)| PaidCard { paid: t.clone(), amount, left: amount }).collect();
        }
    }
    for (paid, amount) in back {
        let i = cards.iter().position(|c| paid.as_ref() == Some(&c.paid.transaction_id)).unwrap_or(0);
        if let Some(c) = cards.get_mut(i) {
            c.left -= amount;
        }
    }
    if cards.is_empty() {
        return Err(AppError::conflict("no_terminal_payment", "This sale was not paid on a terminal"));
    }
    Ok((cards, refunded))
}

/// Pays back in full, to its card, a terminal approval of this session that no sale recorded (the till was
/// reloaded, or the customer left): no document follows, nothing was sold. Any member who sells may do it,
/// the money never was the company's. Asking again answers the same refund.
async fn pay_back(
    st: &AppState,
    ctx: &CompanyCtx,
    session: &Session,
    id: Uuid,
    approval: Uuid,
) -> AppResult<TerminalOp> {
    let refused = || AppError::conflict("not_refundable", "Only a card approval of this session no sale recorded");
    let op = session.data.terminal_ops.iter().find(|o| o.id == approval && o.kind == "sale").ok_or_else(refused)?;
    let want = TerminalOp {
        id,
        kind: "refund".into(),
        install: op.install.clone(),
        terminal: op.terminal.clone(),
        amount: op.tx.as_ref().and_then(|t| t.amount).unwrap_or(op.amount),
        currency: op.currency.clone(),
        approval: Some(approval),
        ..Default::default()
    };
    let op = start_op(st, ctx, session.id, want, |data| {
        if let Some(open) = data.terminal_ops.iter().find(|o| o.approval == Some(approval) && o.open()) {
            return Ok(Some(open.clone()));
        }
        match data.terminal_ops.iter().find(|o| o.id == approval) {
            Some(a) if a.unrecorded() => Ok(None),
            _ => Err(refused()),
        }
    })
    .await?;
    run_op(st, ctx, session.id, op).await
}

/// Every change of what POS sale `sale` paid back under one lock, taken first: a refund recorded (`refund`), a card
/// refund started (`terminal_refund`), a pending refund dropped with its card operation (`drop_pending`, `close`). A
/// reader holding it sees refunds and open card operations that cannot move between its reads.
async fn lock_refunds(db: &mut PgConnection, sale: Uuid) -> AppResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(refund_lock(sale)).execute(db).await?;
    Ok(())
}

fn refund_lock(sale: Uuid) -> String {
    format!("pos_refund:{sale}")
}

/// The refunds of POS sale `sale` still open (`TerminalOp::open`) at the other register sessions: the open ones, and
/// those an admin closed over them since the sale (the money may have gone back; their answer can no longer be kept).
async fn open_refunds_elsewhere(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    session: Uuid,
    sale: Uuid,
) -> AppResult<Vec<TerminalOp>> {
    let rows = sqlx::query(
        "SELECT id, data FROM pos_sessions WHERE company_id = $1 AND id <> $2 AND (status = 'open' \
         OR closed_at >= (SELECT created_at FROM pos_sales WHERE invoice_id = $3 AND company_id = $1))",
    )
    .bind(ctx.id)
    .bind(session)
    .bind(sale)
    .fetch_all(&mut *db)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let data: SessionData =
            open_doc(&ctx.dek, "pos_sessions", r.get("id"), r.get::<Vec<u8>, _>("data").as_slice())?;
        out.extend(data.terminal_ops.into_iter().filter(|o| o.kind == "refund" && o.sale_id == Some(sale) && o.open()));
    }
    Ok(out)
}

/// Pays `amount` back to the card a POS sale was paid with on a terminal; the refund itself is then recorded
/// with `POST /pos/sales/:id/refund` naming the operation. One card refund of a sale at a time: until it is
/// recorded, asking again for the same amount answers that refund rather than paying back twice.
async fn terminal_refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let id = req.operation.ok_or_else(|| AppError::field("operation", "required"))?;
    if let Some(approval) = req.approval {
        return Ok(op_json(&pay_back(&st, &ctx, &session, id, approval).await?));
    }
    if !can_refund(&ctx, &load_settings(&st, &ctx).await?) {
        return Err(AppError::forbidden());
    }
    amount_ok(req.amount)?;
    let sale = req.sale_id.ok_or_else(|| AppError::field("sale_id", "required"))?;
    let orig = invoices::load(&st, &ctx, sale).await?;
    if !orig.issued() || orig.kind != "invoice" {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    if let Some(c) = orig.doc.input.customer_id {
        crate::sanctions::hold_customer(&st, &ctx, c).await?;
    }
    // One card refund of a sale at a time at every register: under the sale's lock, nothing it paid back moves while the
    // refunds of it still open at the other registers and those recorded are read (`lock_refunds`).
    let mut tx = ctx.begin(&st.db).await?;
    lock_refunds(&mut tx, sale).await?;
    let data = lock_data(&mut tx, &ctx, session.id).await?;
    let others = open_refunds_elsewhere(&mut tx, &ctx, session.id, sale).await?;
    let (cards, refunded) = paid_on_terminal(&st, &ctx, sale).await?;
    let session_ops = &data.terminal_ops;
    // The card named (its `transaction_id`); else the one a refund of this sale is open on (a till that lost the
    // operation asks again), else the first with something left.
    let opened = session_ops.iter().find(|o| o.kind == "refund" && o.sale_id == Some(sale) && o.open());
    let card = match &req.card {
        Some(c) => {
            cards.iter().find(|x| x.paid.transaction_id == *c).ok_or_else(|| AppError::field("card", "invalid"))?
        }
        None => opened
            .and_then(|o| cards.iter().find(|x| o.card.as_ref().is_none_or(|c| *c == x.paid.transaction_id)))
            .or_else(|| cards.iter().find(|x| x.left > Decimal::ZERO))
            .unwrap_or(&cards[0]),
    };
    // Refunds in cash or by hand count too: the card never gets back more than the sale has left, nor more than it paid;
    // refunds approved on its other cards and not yet recorded are taken off as well, and those open at other registers.
    let elsewhere: Decimal = session_ops
        .iter()
        .filter(|o| o.kind == "refund" && o.sale_id == Some(sale) && o.open())
        .filter(|o| o.card.as_deref() != Some(card.paid.transaction_id.as_str()))
        .chain(&others)
        .map(|o| o.amount)
        .sum();
    let to_card: Decimal = others
        .iter()
        .filter(|o| o.card.as_deref().is_none_or(|c| c == card.paid.transaction_id))
        .map(|o| o.amount)
        .sum();
    let left = (card.left - to_card).min(orig.doc.totals().tax_inclusive - refunded - elsewhere);
    let want = TerminalOp {
        id,
        kind: "refund".into(),
        install: card.paid.install.clone(),
        terminal: card.paid.terminal.clone(),
        amount: req.amount,
        currency: orig.doc.input.currency,
        sale_id: Some(sale),
        card: Some(card.paid.transaction_id.clone()),
        ..Default::default()
    };
    let amount = want.amount;
    let paid = card.paid.transaction_id.clone();
    let op = add_op(tx, &ctx, session.id, data, want, |data| {
        let open = data.terminal_ops.iter().find(|o| {
            o.kind == "refund" && o.sale_id == Some(sale) && o.open() && o.card.as_ref().is_none_or(|c| *c == paid)
        });
        match open {
            Some(o) if o.amount == amount => Ok(Some(o.clone())),
            Some(_) => Err(AppError::conflict("terminal_refund_open", "Record the card refund of this sale first")),
            None if amount > left => Err(AppError::field("amount", "out_of_range")),
            None => Ok(None),
        }
    })
    .await?;
    Ok(op_json(&run_op(&st, &ctx, session.id, op).await?))
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Cash over and short of closed sessions (see `registry::module_postings`): the counted cash replaces the
/// expected cash in 1000 Cash, on the closing day (Gulf time).
/// A loyalty movement of one customer's POS document (B155): points earned (or taken back by a refund), points redeemed
/// (or given back), the AED value of a point then.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointsEvent {
    pub id: Uuid,
    pub date: time::Date,
    pub earned: Decimal,
    pub redeemed: Decimal,
    pub value: Decimal,
    #[serde(default)]
    pub terms: Option<LoyaltyTerms>,
    #[serde(default)]
    pub tender: Decimal,
    /// What the points earned deferred (`SaleData::award`); `None`: their full value.
    #[serde(default)]
    pub award: Option<Decimal>,
}

/// A customer's points by date, oldest earned first used and first to expire (`expiry_months` after they were earned):
/// what is left on `today`, and each expiry (its day, points and their value).
pub fn points(
    events: &[PointsEvent],
    expiry_months: Option<u32>,
    today: time::Date,
) -> (Decimal, Vec<(time::Date, Decimal, Decimal)>) {
    point_movements(events, expiry_months, today, |_, _| {})
}

/// Round the liability still outstanding on each lot, so even many partial redemptions release
/// exactly the amount deferred. The ledger also needs the cost of the lots each document consumed.
fn point_movements(
    events: &[PointsEvent],
    legacy_expiry: Option<u32>,
    today: time::Date,
    mut released: impl FnMut(&PointsEvent, Decimal),
) -> (Decimal, Vec<(time::Date, Decimal, Decimal)>) {
    let mut events: Vec<&PointsEvent> = events.iter().collect();
    // Stable: a day's events keep the till's order. Sale ids say nothing of time.
    events.sort_by_key(|e| e.date);
    struct Lot {
        ends: Option<time::Date>,
        left: Decimal,
        value: Decimal,
    }
    let mut lots = Vec::new();
    let mut expired = Vec::new();
    let mut expire = |lots: &mut Vec<Lot>, until: time::Date| {
        lots.retain(|lot| {
            if lot.left.is_zero() {
                return false;
            }
            if let Some(ends) = lot.ends.filter(|day| *day <= until) {
                expired.push((ends, lot.left, lot.value));
                return false;
            }
            true
        });
    };
    for e in events {
        expire(&mut lots, e.date);
        let months = e.terms.map_or(legacy_expiry, |t| t.expiry_months);
        let ends = months.map(|m| crate::expenses::add_months(e.date, m as i32));
        let carried = e.award.and_then(|a| a.checked_div(e.earned)).unwrap_or(e.value);
        for (gained, value) in [(e.earned, carried), (-e.redeemed, e.value)] {
            if gained > Decimal::ZERO {
                lots.push(Lot { ends, left: gained, value });
            }
        }
        let mut used: Decimal = [-e.earned, e.redeemed].into_iter().filter(|p| *p > Decimal::ZERO).sum();
        let mut cost = Decimal::ZERO;
        for lot in &mut lots {
            if used.is_zero() {
                break;
            }
            let take = used.min(lot.left);
            let before = round2(lot.left * lot.value);
            lot.left -= take;
            used -= take;
            cost += before - round2(lot.left * lot.value);
        }
        released(e, cost);
    }
    expire(&mut lots, today);
    (lots.iter().map(|l| l.left).sum(), expired)
}

/// One counted POS document's loyalty movement: its customer, when the till wrote it (`pos_sales.created_at`) and what
/// it moved.
#[derive(Serialize, Deserialize, Clone)]
struct Movement {
    customer: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    event: PointsEvent,
}

/// The loyalty facts of the issued POS documents counted so far, sealed with the company key (`pos_loyalty`): every one
/// up to `last` in the till's order (`created_at`, id) and those after it in `beyond` (issued while an earlier sale was
/// still being issued), `counted` in all. An issued sale or refund never changes (its `pos_sales` row and its
/// customer, date and points are fixed), so a balance opens only the documents written since; one that went (a
/// restore, a damaged row) makes the count differ and everything is counted again.
#[derive(Serialize, Deserialize, Default)]
struct Checkpoint {
    #[serde(with = "time::serde::rfc3339::option")]
    last_at: Option<OffsetDateTime>,
    last_id: Option<Uuid>,
    beyond: std::collections::BTreeSet<Uuid>,
    counted: i64,
    events: Vec<Movement>,
}

/// Every customer's loyalty movements from the POS documents (issued sales and refunds that name one); with
/// `pending`, also the points that sales not issued yet redeem (a sale is issued after its lock is released, so a
/// second till must count them to never spend the same points twice). Decrypts only the documents written since the
/// checkpoint, which it moves on in `db` (the sale's own transaction when a till redeems points).
async fn points_events(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    pending: bool,
) -> AppResult<HashMap<Uuid, Vec<PointsEvent>>> {
    // Every sale not issued yet, whatever the checkpoint: one whose transaction began before another's that moved the
    // checkpoint writes its draft behind it. Read before the count, so one issued meanwhile is in either (once: by id).
    let pending_ids: Vec<Uuid> = if pending {
        sqlx::query_scalar(
            "SELECT p.invoice_id FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
             WHERE p.company_id = $1 AND i.status = 'draft'",
        )
        .bind(ctx.id)
        .fetch_all(&mut *db)
        .await?
    } else {
        Vec::new()
    };
    let stored: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM pos_loyalty WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&mut *db)
        .await?;
    // One sealed under a key rotated meanwhile opens no more: counted again.
    let mut cp: Checkpoint =
        stored.and_then(|d| open_doc(&ctx.dek, "pos_loyalty", ctx.id, &d).ok()).unwrap_or_default();
    let beyond: Vec<Uuid> = cp.beyond.iter().copied().collect();
    let still: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id WHERE p.company_id = $1 \
         AND i.status = 'issued' AND ((p.created_at, p.invoice_id) <= ($2, $3) OR p.invoice_id = ANY($4))",
    )
    .bind(ctx.id)
    .bind(cp.last_at)
    .bind(cp.last_id)
    .bind(&beyond)
    .fetch_one(&mut *db)
    .await?;
    if still != cp.counted {
        cp = Checkpoint::default();
    }
    // Which documents came since and whether each is issued yet: no sealed data.
    let rows: Vec<(Uuid, String, OffsetDateTime)> = sqlx::query_as(
        "SELECT p.invoice_id, i.status, p.created_at FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
         WHERE p.company_id = $1 AND i.status IN ('issued', 'draft') \
         AND ($2::timestamptz IS NULL OR (p.created_at, p.invoice_id) > ($2, $3)) ORDER BY p.created_at, p.invoice_id",
    )
    .bind(ctx.id)
    .bind(cp.last_at)
    .bind(cp.last_id)
    .fetch_all(&mut *db)
    .await?;
    let open: Vec<Uuid> = rows
        .iter()
        .filter(|(id, status, _)| status == "issued" && !cp.beyond.contains(id))
        .map(|r| r.0)
        .chain(pending_ids.iter().copied())
        .collect();
    let mut opened: HashMap<Uuid, Option<Movement>> = HashMap::with_capacity(open.len());
    if !open.is_empty() {
        let found = sqlx::query(
            "SELECT p.invoice_id, p.data, p.created_at, i.data AS doc, i.status FROM pos_sales p \
             JOIN invoices i ON i.id = p.invoice_id WHERE p.company_id = $1 AND p.invoice_id = ANY($2)",
        )
        .bind(ctx.id)
        .bind(&open)
        .fetch_all(&mut *db)
        .await?;
        for r in found {
            let id: Uuid = r.get("invoice_id");
            let mut sale: SaleData = open_doc(&ctx.dek, "pos_sales", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            if r.get::<String, _>("status") != "issued" {
                // A pending return already withdraws earned points. No award or refund tender can be
                // spent before issue.
                sale.points = sale.points.min(Decimal::ZERO);
                sale.redeemed = sale.redeemed.max(Decimal::ZERO);
            }
            let mut counted = None;
            if !(sale.points.is_zero() && sale.redeemed.is_zero()) {
                let doc: InvoiceDoc = open_doc(&ctx.dek, "invoices", id, r.get::<Vec<u8>, _>("doc").as_slice())?;
                if let (Some(customer), Some(date)) =
                    (doc.input.customer_id, crate::validate::parse_date(&doc.input.issue_date))
                {
                    let event = PointsEvent {
                        id,
                        date,
                        earned: sale.points,
                        redeemed: sale.redeemed,
                        value: sale.point_value,
                        terms: sale.terms,
                        tender: sale.tenders.iter().filter(|t| t.method == "loyalty").map(|t| t.amount).sum(),
                        award: sale.award,
                    };
                    counted = Some(Movement { customer, at: r.get("created_at"), event });
                }
            }
            opened.insert(id, counted);
        }
    }
    let (mut moved, mut waiting) = (false, false);
    for (id, status, at) in &rows {
        if status != "issued" {
            waiting = true; // the checkpoint stops before it until it is issued or dropped
            continue;
        }
        if !cp.beyond.contains(id) {
            let Some(found) = opened.remove(id) else {
                waiting = true; // gone between the two reads: next time
                continue;
            };
            cp.events.extend(found);
            (cp.counted, moved) = (cp.counted + 1, true);
            cp.beyond.insert(*id);
        }
        if !waiting {
            (cp.last_at, cp.last_id, moved) = (Some(*at), Some(*id), true);
            cp.beyond.remove(id);
        }
    }
    // Those counted above as issued are taken already, and so are those issued and counted by another reader between the
    // two reads (in the checkpoint, behind it).
    let counted: HashSet<Uuid> = cp.events.iter().map(|m| m.event.id).collect();
    let drafts: Vec<Movement> =
        pending_ids.iter().filter(|id| !counted.contains(id)).filter_map(|id| opened.remove(id).flatten()).collect();
    // Never waits: a sale's transaction holds other locks (the session's, a customer's), and another writer moving the
    // checkpoint meanwhile leaves this one to the next read. Nor for the company row the first row's foreign key
    // shares: a sign-off or a filing holds it exclusively while the ledger is read through other connections.
    if moved {
        sqlx::query(
            "INSERT INTO pos_loyalty (company_id, data) SELECT $1, $2 \
             WHERE pg_try_advisory_xact_lock(hashtextextended('pos_loyalty:' || $1::text, 0)) \
             AND EXISTS (SELECT 1 FROM companies WHERE id = $1 FOR KEY SHARE SKIP LOCKED) \
             ON CONFLICT (company_id) DO UPDATE SET data = $2, updated_at = now()",
        )
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "pos_loyalty", ctx.id, &cp))
        .execute(&mut *db)
        .await?;
    }
    let mut all: Vec<&Movement> = cp.events.iter().chain(&drafts).collect();
    all.sort_by_key(|c| (c.at, c.event.id));
    let mut out: HashMap<Uuid, Vec<PointsEvent>> = HashMap::new();
    for c in all {
        out.entry(c.customer).or_default().push(c.event.clone());
    }
    Ok(out)
}

/// Serialize withdrawals across registers, whether the customer spends points or returns goods.
async fn lock_points(db: &mut PgConnection, ctx: &CompanyCtx, customer: Uuid) -> AppResult<()> {
    sqlx::query("SELECT id FROM customers WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(customer)
        .bind(ctx.id)
        .execute(db)
        .await?;
    Ok(())
}

/// Outstanding awards, including points a refund can still withdraw while new awards are disabled.
async fn points_left(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    settings: &PosSettings,
    customer: Uuid,
) -> AppResult<Decimal> {
    let events = points_events(db, ctx, true).await?.remove(&customer).unwrap_or_default();
    Ok(points(&events, settings.legacy_expiry(), crate::invoices::today()).0)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PointsQuery {
    customer: Option<Uuid>,
}

/// `GET /pos/loyalty?customer`: a customer's points at the till and what they are worth.
async fn loyalty_balance(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<PointsQuery>,
) -> AppResult<Json<Value>> {
    can_sell(&ctx)?;
    let settings = load_settings(&st, &ctx).await?;
    let customer = q.customer.ok_or_else(|| AppError::field("customer", "required"))?;
    let Some(l) = settings.loyalty.clone().filter(|_| Some(customer) != settings.walk_in_customer_id) else {
        return Ok(Json(json!({ "enabled": settings.loyalty.is_some(), "points": "0", "worth": "0.00" })));
    };
    let left = points_left(&mut *st.db.acquire().await?, &ctx, &settings, customer).await?;
    // Down to the fils: a tender of it never takes more points than are left.
    let worth = (left * l.value).round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero);
    Ok(Json(json!({ "enabled": true, "points": left.normalize(), "value": l.value, "worth": format!("{worth:.2}") })))
}

/// Loyalty entries (both bases): points earned defer their share of the price from sales to 2400 on the sale's day, points a refund
/// takes back return it, points that expire unused become revenue on the day they expire (IFRS 15.B46 breakage).
async fn loyalty_postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let settings = load_settings(st, ctx).await?;
    let events = points_events(&mut *st.db.acquire().await?, ctx, false).await?;
    let entry = |date: time::Date, id: Uuid, memo: &str, aed: Decimal| Posting {
        date,
        source: "pos_loyalty",
        source_id: Some(id),
        reference: String::new(),
        memo: memo.into(),
        lines: if aed >= Decimal::ZERO {
            vec![PostLine::debit(acct::SALES, aed), PostLine::credit(acct::DEFERRED_REVENUE, aed)]
        } else {
            vec![PostLine::debit(acct::DEFERRED_REVENUE, -aed), PostLine::credit(acct::SALES, -aed)]
        },
    };
    let mut out = Vec::new();
    for (customer, list) in &events {
        let (_, expired) = point_movements(list, settings.legacy_expiry(), crate::invoices::today(), |e, cost| {
            // Previous documents keep the entries originally recognised for them.
            if !e.earned.is_zero() {
                let award = e.earned > Decimal::ZERO;
                let memo = if award { "Loyalty points earned" } else { "Loyalty points taken back" };
                let amount = match e.award {
                    Some(a) if award => a,
                    _ if award || e.terms.is_none() => round2(e.earned * e.value),
                    _ => -cost,
                };
                out.push(entry(e.date, e.id, memo, amount));
            }
            if e.terms.is_some() && e.redeemed > Decimal::ZERO && e.tender != cost {
                // The tender debits 2400 at face value. Release only the FIFO carrying amount.
                out.push(entry(e.date, e.id, "Loyalty redemption remeasurement", e.tender - cost));
            }
        });
        for (date, pts, value) in expired {
            out.push(entry(date, *customer, "Loyalty points expired", -round2(pts * value)));
        }
    }
    out.retain(|p| p.lines.iter().any(|l| !l.debit.is_zero()));
    Ok(out)
}

pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let mut out = loyalty_postings(st, ctx).await?;
    let rows =
        sqlx::query("SELECT id, number, data, closed_at FROM pos_sessions WHERE company_id = $1 AND status = 'closed'")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    for r in rows {
        let id: Uuid = r.get("id");
        let data: SessionData = open_doc(&ctx.dek, "pos_sessions", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let (Some(diff), Some(closed)) =
            (data.report.and_then(|x| x.difference), r.get::<Option<OffsetDateTime>, _>("closed_at"))
        else {
            continue;
        };
        out.extend(over_short(id, r.get("number"), closed.to_offset(time::macros::offset!(+4)).date(), diff));
    }
    Ok(out)
}

fn over_short(id: Uuid, number: i64, date: time::Date, diff: Decimal) -> Option<Posting> {
    let amount = diff.abs();
    let lines = if diff > Decimal::ZERO {
        vec![PostLine::debit(acct::CASH, amount), PostLine::credit(acct::CASH_OVER_SHORT, amount)]
    } else {
        vec![PostLine::debit(acct::CASH_OVER_SHORT, amount), PostLine::credit(acct::CASH, amount)]
    };
    let memo = if diff > Decimal::ZERO { "Cash over at closing" } else { "Cash short at closing" };
    (!diff.is_zero()).then(|| Posting {
        date,
        source: "pos_session",
        source_id: Some(id),
        reference: format!("Z-{number:05}"),
        memo: memo.into(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn points_are_used_oldest_first_and_expire_after_their_months() {
        let day = |s: &str| crate::validate::parse_date(s).unwrap();
        let ev = |d: &str, earned: &str, redeemed: &str| PointsEvent {
            id: Uuid::now_v7(),
            date: day(d),
            earned: earned.parse().unwrap(),
            redeemed: redeemed.parse().unwrap(),
            value: Decimal::new(5, 2),
            terms: None,
            tender: Decimal::ZERO,
            award: None,
        };
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        // 100 earned in January, 50 in March; 120 redeemed in April use January's 100 and 20 of March's.
        let list = [ev("2027-01-10", "100", "0"), ev("2027-03-01", "50", "0"), ev("2027-04-01", "0", "120")];
        assert_eq!(points(&list, Some(12), day("2027-04-02")), (d("30"), vec![]));
        // Twelve months after March what is left of it expires: the day before keeps it, the day itself not.
        assert_eq!(points(&list, Some(12), day("2028-02-29")).0, d("30"));
        let (left, expired) = points(&list, Some(12), day("2028-03-01"));
        assert_eq!((left, expired), (d("0"), vec![(day("2028-03-01"), d("30"), Decimal::new(5, 2))]));
        // A refund takes back what it earned; given back as points they are a new lot.
        let back = [ev("2027-01-10", "100", "0"), ev("2027-01-11", "-40", "0"), ev("2027-01-12", "0", "-10")];
        assert_eq!(points(&back, None, day("2030-01-01")).0, d("70"));
        // One day's sales count in the order the till recorded them, whatever their ids: earned, then paid with.
        let (mut morning, mut afternoon) = (ev("2027-05-01", "105", "0"), ev("2027-05-01", "99", "105"));
        (morning.id, afternoon.id) = (Uuid::from_u128(2), Uuid::from_u128(1));
        assert_eq!(points(&[morning, afternoon], None, day("2027-05-02")).0, d("99"));
        // 200 points worth 10.00 on a sale of 100.00 net take 100 x 10 / 110 = 9.09 of it: half of them are used
        // (4.545 left, 4.55 on the books, so 4.54 released), the rest expires.
        let (sale, used) = (ev("2027-01-10", "200", "0"), ev("2027-02-10", "0", "100"));
        let sale = PointsEvent { award: Some(award(d("100"), d("10"))), ..sale };
        assert_eq!(sale.award, Some(d("9.09")));
        let mut released = Vec::new();
        let (left, expired) = point_movements(&[sale, used], Some(12), day("2028-01-10"), |_, c| released.push(c));
        assert_eq!((left, released), (d("0"), vec![d("0"), d("4.54")]));
        assert_eq!(round2(expired[0].1 * expired[0].2), d("4.55"));
    }

    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn t(method: &str, amount: &str) -> Tender {
        Tender { method: method.into(), amount: d(amount), ..Default::default() }
    }
    fn usd(amount: &str) -> Tender {
        Tender { method: "cash".into(), amount: d(amount), currency: Some("USD".into()), terminal: None }
    }
    fn rates(c: &str) -> Option<Decimal> {
        (c == "USD").then(|| d("3.6725"))
    }
    fn aed(total: &str, given: &[Tender]) -> AppResult<(Vec<Tender>, Decimal)> {
        settle(d(total), given, "AED", rates).map(|s| (s.tenders, s.change))
    }

    #[test]
    fn the_series_takes_its_next_number_on_the_bound_device_only() {
        let data =
            SessionData { device: Some("till-1".into()), series: "POS-3-".into(), receipts: 4, ..Default::default() };
        let code = |r: AppResult<u32>| match r {
            Err(AppError::Api { code, .. }) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(next_number(&data, Some("till-1"), None).unwrap(), 5);
        assert_eq!(next_number(&data, Some("till-1"), Some(5)).unwrap(), 5);
        assert_eq!(code(next_number(&data, None, None)), "other_device", "a missing device is not the bound one");
        assert_eq!(code(next_number(&data, Some("till-2"), None)), "other_device");
        assert_eq!(code(next_number(&data, Some("till-1"), Some(4))), "number_taken");
        assert_eq!(code(next_number(&data, Some("till-1"), Some(6))), "out_of_order");
        let free = SessionData { receipts: 4, ..Default::default() };
        assert_eq!(next_number(&free, None, None).unwrap(), 5, "a session opened without a device");
        // Released: the last number is taken again, an earlier one is listed as void.
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut data = SessionData { receipts: 7, ..Default::default() };
        release(&mut data, a, Some(7));
        release(&mut data, b, Some(5));
        assert_eq!((data.receipts, data.voided.clone()), (6, vec![5]));
        // A sale's document id: the same for the same sale of a session, another one anywhere else.
        let (s1, s2, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::new_v4());
        assert_eq!(till_sale_id(s1, c), till_sale_id(s1, c));
        assert_ne!(till_sale_id(s1, c), till_sale_id(s2, c));
    }

    #[test]
    fn a_terminal_approval_pays_one_document_for_exactly_what_it_approved() {
        let tx = |status: &str, amount: Option<&str>| TerminalTx {
            status: status.into(),
            transaction_id: "T-1".into(),
            amount: amount.map(d),
            currency: Some("AED".into()),
            reference: Some("PSP-1".into()),
            ..Default::default()
        };
        let op = |id: Uuid, status: &str, approved: Option<&str>| TerminalOp {
            id,
            kind: "sale".into(),
            install: "i".into(),
            terminal: "t".into(),
            amount: d("105"),
            currency: "AED".into(),
            tx: Some(tx(status, approved)),
            ..Default::default()
        };
        let (full, part, waiting, doc) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mut data = SessionData {
            terminal_ops: vec![
                op(full, "approved", None),
                op(part, "approved", Some("50")),
                op(waiting, "pending", None),
            ],
            ..Default::default()
        };
        let card = |op: Uuid, amount: &str| Tender {
            method: "card".into(),
            amount: d(amount),
            terminal: Some(TerminalRef { operation: Some(op), transaction_id: "forged".into(), ..Default::default() }),
            ..Default::default()
        };
        let code = |r: AppResult<()>| match r {
            Err(AppError::Api { code, .. }) => code,
            other => panic!("{other:?}"),
        };
        let mut one = |tenders: &mut [Tender], currency: &str| use_ops(&mut data, tenders, "sale", None, currency, doc);
        assert_eq!(code(one(&mut [card(waiting, "105")], "AED")), "terminal_not_approved");
        assert_eq!(code(one(&mut [card(Uuid::now_v7(), "105")], "AED")), "terminal_not_approved", "unknown");
        assert_eq!(code(one(&mut [card(part, "105")], "AED")), "terminal_not_approved", "approved 50 only");
        assert_eq!(code(one(&mut [card(full, "105")], "USD")), "terminal_not_approved");
        let mut twice = [card(full, "105.00"), card(full, "105")];
        assert_eq!(code(one(&mut twice, "AED")), "terminal_used", "one approval within a split tender");
        let mut data = SessionData {
            terminal_ops: vec![op(full, "approved", None), op(part, "approved", Some("50"))],
            ..Default::default()
        };
        let mut paid = [card(full, "105.00"), card(part, "50")];
        use_ops(&mut data, &mut paid, "sale", None, "AED", doc).unwrap();
        let r = paid[0].terminal.clone().unwrap();
        assert_eq!(
            (r.transaction_id.as_str(), r.reference.as_deref(), r.install.as_str()),
            ("T-1", Some("PSP-1"), "i")
        );
        assert!(data.terminal_ops.iter().all(|o| o.used_by == Some(doc)));
        let refund = use_ops(&mut data, &mut [card(full, "105")], "refund", Some(doc), "AED", Uuid::now_v7());
        assert_eq!(code(refund), "terminal_not_approved", "a sale's approval never pays a refund");
        release(&mut data, doc, None);
        assert!(data.terminal_ops.iter().all(|o| o.used_by.is_none()), "a document that failed frees its approvals");
    }

    #[test]
    fn card_tenders_go_to_their_acquirers_clearing_account() {
        // B062: from its switch date a card tender is booked to the till's clearing account (by terminal or by hand),
        // cash never; before the switch date, 1010 as before.
        let clearing = crate::bank::Clearing::of(&[("pos", "2026-11-10", "1012")]);
        let terminal = TerminalRef { install: Uuid::now_v7().to_string(), ..Default::default() };
        let tenders = [
            Tender { method: "card".into(), amount: Decimal::from(100), ..Default::default() },
            Tender { method: "card".into(), amount: Decimal::from(50), terminal: Some(terminal), ..Default::default() },
            Tender { method: "cash".into(), amount: Decimal::from(20), ..Default::default() },
        ];
        let on = |day: &str| payments(&tenders, &[], day, &clearing).into_iter().map(|p| p.account).collect::<Vec<_>>();
        assert_eq!(on("2026-11-10"), [Some("1012".into()), Some("1012".into()), None]);
        assert_eq!(on("2026-11-09"), [None, None, None]);
    }

    #[test]
    fn refunds_one_by_one_add_up_to_the_sale() {
        // Refunds the sale's units one by one (each with what the earlier ones took), as `refund` does.
        let one_by_one = |price: &str, units: u32| -> Vec<calc::Totals> {
            let sold = vec![Line {
                quantity: Decimal::from(units),
                unit_price: d(price),
                tax_category: "S".into(),
                ..Default::default()
            }];
            let sale = calc::compute(&sold, &[], Decimal::ONE);
            let mut done: Vec<calc::Totals> = Vec::new();
            for k in 1..=units {
                let mut lines = vec![Line { quantity: Decimal::ONE, ..sold[0].clone() }];
                let rest = |_: &str| {
                    let s = &sale.breakdown[0];
                    done.iter()
                        .fold((s.taxable, s.tax), |(n, t), x| (n - x.breakdown[0].taxable, t - x.breakdown[0].tax))
                };
                let adjustments = allocate_rounding(&mut lines, rest, |_| k == units).unwrap();
                done.push(calc::compute_doc(&lines, &adjustments, &[], Decimal::ONE));
            }
            assert_eq!(done.iter().map(|t| t.tax_inclusive).sum::<Decimal>(), sale.tax_inclusive, "{units} × {price}");
            assert_eq!(done.iter().map(|t| t.tax_total).sum::<Decimal>(), sale.tax_total, "{units} × {price}");
            done
        };
        // 2 × 0.10: 0.20 + 0.01 VAT = 0.21, not 0.11 + 0.11.
        let two = one_by_one("0.10", 2);
        assert_eq!(two.iter().map(|t| t.tax_inclusive).collect::<Vec<_>>(), vec![d("0.09"), d("0.12")]);
        one_by_one("0.3333", 3); // 1.00 + 0.05 VAT, though each unit rounds to 0.33
        one_by_one("1.10", 2);
        one_by_one("19.99", 7);
        // Two lines of AED 0.50 returned one at a time (0.53 + 0.53 for a sale of 1.05).
        let half =
            Line { quantity: Decimal::ONE, unit_price: d("0.50"), tax_category: "S".into(), ..Default::default() };
        let sale = calc::compute(&[half.clone(), half.clone()], &[], Decimal::ONE);
        let mut first = vec![half.clone()];
        assert!(allocate_rounding(&mut first, |_| (d("1.00"), d("0.05")), |_| false).unwrap().is_empty());
        let first = calc::compute(&first, &[], Decimal::ONE);
        let mut second = vec![half];
        let rest = (d("1.00") - first.breakdown[0].taxable, d("0.05") - first.breakdown[0].tax);
        assert!(allocate_rounding(&mut second, |_| rest, |_| true).unwrap().is_empty());
        let second = calc::compute(&second, &[], Decimal::ONE);
        assert_eq!(first.tax_inclusive + second.tax_inclusive, sale.tax_inclusive);
        assert_eq!(first.tax_total + second.tax_total, sale.tax_total);
        // A refund that needs no allocation is left alone.
        let mut lines =
            vec![Line { quantity: Decimal::ONE, unit_price: d("20"), tax_category: "S".into(), ..Default::default() }];
        assert!(allocate_rounding(&mut lines, |_| (d("40"), d("2")), |_| false).unwrap().is_empty());
        assert_eq!((lines[0].unit_price, lines[0].discount_percent), (d("20"), None));
    }

    #[test]
    fn a_refund_keeps_the_discount_and_goods_given_free_cost_nothing() {
        // One of two units at 101 less 50%: 50.50 would leave VAT of 2.53 + 2.53 for the 5.05 taken.
        let mut half = vec![line("1", "101", Some("50"), "S")];
        let adjustments = allocate_rounding(&mut half, |_| (d("101"), d("5.05")), |_| false).unwrap();
        assert_eq!((half[0].unit_price, half[0].discount_percent), (d("101"), Some(d("50"))));
        let t = calc::compute_doc(&half, &adjustments, &[], Decimal::ONE);
        assert_eq!((t.allowance_total, t.tax_inclusive), (d("0.01"), d("53.01")));
        let mut free = vec![line("1", "100", Some("100"), "S")];
        assert!(allocate_rounding(&mut free, |_| (d("100"), d("5")), |_| false).unwrap().is_empty());
        // Three units at 10.01 less 33%: 9.91 off 30.03, given back as 3.30, 3.31 and 3.30.
        let input = InvoiceInput { lines: vec![line("3", "10.01", Some("33"), "S")], ..Default::default() };
        let sale = InvoiceDoc { input, ..Default::default() };
        let back: Vec<Decimal> = (0..=3).map(|n| discount_back(&sale, |_| Decimal::from(n))).collect();
        assert_eq!(back, [d("0"), d("3.30"), d("6.61"), d("9.91")]);
    }

    #[test]
    fn a_cashier_reaches_the_till_and_the_app_shell_only() {
        let c = "/api/companies/0190a1b2-0000-7000-8000-000000000001";
        for (m, tail, ok) in [
            (Method::GET, "", true),
            (Method::GET, "/logo", true),
            (Method::GET, "/pos", true),
            (Method::POST, "/pos/sales", true),
            (Method::GET, "/pos/items", true),
            (Method::PUT, "", false),
            (Method::GET, "/items", false),
            (Method::GET, "/customers", false),
            (Method::GET, "/invoices", false),
            (Method::GET, "/position", false),
            (Method::GET, "/ledger/accounts", false),
        ] {
            assert_eq!(cashier_route(&m, &format!("{c}{tail}")), ok, "{m} {tail}");
        }
    }

    #[test]
    fn cash_beyond_the_total_is_change_and_cards_never_give_change() {
        let (paid, change) = aed("45.50", &[t("cash", "50")]).unwrap();
        assert_eq!((paid, change), (vec![t("cash", "45.50")], d("4.50")));
        let (paid, change) = aed("100.00", &[t("cash", "50"), t("card", "60")]).unwrap();
        assert_eq!((paid, change), (vec![t("card", "60"), t("cash", "40.00")], d("10.00")));
        assert_eq!(aed("100.00", &[t("card", "100")]).unwrap().1, d("0.00"));
        assert!(aed("100.00", &[t("card", "100.01")]).is_err(), "a card is never charged more than is due");
        assert!(aed("100.00", &[t("cash", "60"), t("card", "39.99")]).is_err(), "not enough");
        assert!(aed("10.00", &[t("cheque", "10")]).is_err());
        assert!(aed("10.00", &[t("cash", "10.001")]).is_err());
        assert_eq!(aed("0.00", &[]).unwrap(), (vec![], d("0.00")), "a free sale needs no tender");
    }

    #[test]
    fn foreign_cash_on_an_aed_sale_gives_change_in_aed() {
        // USD 50 at 3.6725 = AED 183.63 (183.625 rounds up) for AED 110.80: AED 72.83 back.
        let s = settle(d("110.80"), &[usd("50")], "AED", rates).unwrap();
        assert_eq!((s.tenders, s.change), (vec![t("cash", "110.80")], d("72.83")));
        assert_eq!(
            s.foreign,
            vec![ForeignCash { currency: "USD".into(), amount: d("50.00"), rate: d("3.6725"), value: d("183.63") }]
        );
        let card_usd = Tender { method: "card".into(), ..usd("50") };
        assert!(settle(d("10.00"), &[card_usd], "AED", rates).is_err(), "only cash in another currency");
        assert!(settle(d("10.00"), &[Tender { currency: Some("EUR".into()), ..usd("50") }], "AED", rates).is_err());
        assert!(settle(d("10.00"), &[usd("50")], "EUR", rates).is_err(), "foreign cash only on an AED sale");
        let huge = usd("79228162514264337593543950335");
        assert!(settle(d("10.00"), &[huge.clone(), huge], "AED", rates).is_err(), "refused, no overflow");
        assert_eq!(
            settle(d("10.00"), &[t("cash", "20")], "USD", rates).unwrap().change,
            d("10.00"),
            "a USD sale in USD"
        );
        // AED 40 at 3.6725 = USD 10.891763… → 10.8918; a USD item keeps its price.
        assert_eq!(price_in(d("40"), "AED", "USD", Some(d("3.6725"))), Some(d("10.8918")));
        assert_eq!(price_in(d("12"), "USD", "USD", Some(d("3.6725"))), Some(d("12")));
        assert_eq!(price_in(d("12"), "EUR", "AED", None), None);
        assert_eq!(receipt_number("POS-12-", 7), "POS-12-0007");
    }

    fn sale(kind: &str, lines: Vec<Line>, tenders: Vec<Tender>) -> SessionDoc {
        let doc =
            InvoiceDoc { input: InvoiceInput { kind: kind.into(), lines, ..Default::default() }, ..Default::default() };
        SessionDoc {
            id: Uuid::nil(),
            kind: kind.into(),
            number: None,
            doc,
            sale: SaleData { tenders, ..Default::default() },
        }
    }
    fn line(qty: &str, price: &str, disc: Option<&str>, cat: &str) -> Line {
        Line {
            quantity: d(qty),
            unit_price: d(price),
            discount_percent: disc.map(d),
            tax_category: cat.into(),
            ..Default::default()
        }
    }

    #[test]
    fn report_totals_by_tender_and_vat_rate_net_of_refunds() {
        let docs = vec![
            // 2 × 10 = 20 + 1 VAT; 5 zero-rated: 26.00, cash
            sale("invoice", vec![line("2", "10", None, "S"), line("1", "5", None, "Z")], vec![t("cash", "26.00")]),
            // 100 − 10% = 90 + 4.50 VAT: 94.50, split
            sale("invoice", vec![line("1", "100", Some("10"), "S")], vec![t("card", "50"), t("cash", "44.50")]),
            // one unit returned: 10 + 0.50, cash back
            sale("credit_note", vec![line("1", "10", None, "S")], vec![t("cash", "10.50")]),
        ];
        let data = SessionData {
            float: d("200"),
            moves: vec![
                CashMove { kind: "in".into(), amount: d("50"), ..Default::default() },
                CashMove { kind: "out".into(), amount: d("100"), ..Default::default() },
            ],
            counted: Some(d("209.00")),
            ..Default::default()
        };
        let r = report(&data, &docs);
        assert_eq!((r.sales, r.refunds), (2, 1));
        assert_eq!((r.gross_sales, r.refunded, r.net_sales), (d("120.50"), d("10.50"), d("110.00")));
        assert_eq!(r.discounts, d("10.00"));
        let tender = |m: &str, s: &str, r: &str| TenderTotal {
            method: m.into(),
            currency: "AED".into(),
            sales: d(s),
            refunds: d(r),
        };
        assert_eq!(r.tenders, vec![tender("cash", "70.50", "10.50"), tender("card", "50.00", "0.00")]);
        let vat: Vec<_> = r.vat.iter().map(|v| (v.category.as_str(), v.taxable, v.tax)).collect();
        assert_eq!(vat, vec![("S", d("100.00"), d("5.00")), ("Z", d("5.00"), d("0.00"))]);
        // 200 + 50 − 100 + 70.50 − 10.50 = 210.00 expected; 209 counted: 1.00 short
        assert_eq!(r.expected_cash, d("210.00"));
        assert_eq!(r.difference, Some(d("-1.00")));
        let p = over_short(Uuid::nil(), 7, time::macros::date!(2027 - 01 - 05), d("-1.00")).unwrap();
        assert!(p.is_balanced());
        assert_eq!((p.lines[0].account.as_str(), p.lines[1].account.as_str()), (acct::CASH_OVER_SHORT, acct::CASH));
        assert_eq!(p.reference, "Z-00007");
        assert!(over_short(Uuid::nil(), 7, time::macros::date!(2027 - 01 - 05), d("0.00")).is_none());
    }

    #[test]
    fn each_currency_has_its_drawer_and_the_difference_is_valued_in_aed() {
        // AED 110.80 paid with USD 50 (AED 183.63): the AED drawer pays out 72.83 change.
        let mut paid = sale("invoice", vec![line("1", "105.5238", None, "S")], vec![t("cash", "110.80")]);
        paid.sale.foreign =
            vec![ForeignCash { currency: "USD".into(), amount: d("50.00"), rate: d("3.6725"), value: d("183.63") }];
        let data = SessionData {
            float: d("100"),
            counted: Some(d("27.17")),
            counted_foreign: vec![Counted { currency: "USD".into(), amount: d("49") }],
            ..Default::default()
        };
        let r = report(&data, &[paid]);
        let drawer = |c: &str| r.drawers.iter().find(|x| x.currency == c).unwrap().clone();
        assert_eq!((drawer("AED").cash_sales, drawer("AED").expected), (d("-72.83"), d("27.17")));
        assert_eq!((drawer("USD").expected, drawer("USD").difference), (d("50.00"), Some(d("-1.00"))));
        // USD 1 short at 3.6725 = AED 3.67 (3.6725 rounds down); the AED drawer is exact.
        assert_eq!(r.difference, Some(d("-3.67")));
        let usd = r.tenders.iter().find(|x| x.currency == "USD").unwrap();
        assert_eq!((usd.method.as_str(), usd.sales), ("cash", d("50.00")));
        // Not counted: no difference at all.
        let r = report(&SessionData { float: d("100"), ..Default::default() }, &[]);
        assert_eq!((r.expected_cash, r.difference), (d("100.00"), None));
    }

    #[test]
    fn change_against_foreign_cash_leaves_the_aed_drawer_and_cards_open_no_drawer() {
        // AED 100 paid by card in full, and USD 20 (AED 73.45) handed over: all of it is change, in dirhams.
        let mut exchanged = sale("invoice", vec![line("1", "95.2381", None, "S")], vec![t("card", "100.00")]);
        exchanged.sale.foreign =
            vec![ForeignCash { currency: "USD".into(), amount: d("20.00"), rate: d("3.6725"), value: d("73.45") }];
        // A USD sale paid by card only: no dollar passes through the drawer.
        let mut by_card = sale("invoice", vec![line("1", "10", None, "S")], vec![t("card", "10.50")]);
        by_card.doc.input.currency = "USD".into();
        by_card.doc.input.exchange_rate = Some(d("3.6725"));
        let data = SessionData {
            float: d("100"),
            counted: Some(d("26.55")),
            counted_foreign: vec![Counted { currency: "USD".into(), amount: d("20") }],
            ..Default::default()
        };
        let r = report(&data, &[exchanged, by_card]);
        let drawer = |c: &str| r.drawers.iter().find(|x| x.currency == c).cloned();
        assert_eq!(drawer("AED").map(|x| (x.cash_sales, x.expected)), Some((d("-73.45"), d("26.55"))));
        assert_eq!(drawer("USD").map(|x| x.expected), Some(d("20.00")), "the dollars handed over, not the card sale");
        assert_eq!(r.difference, Some(d("0.00")), "no false shortage");
        let r = report(&SessionData { float: d("0"), ..Default::default() }, &[sale("invoice", vec![], vec![])]);
        assert_eq!(r.drawers.len(), 1);
        let mut usd_card = sale("invoice", vec![line("1", "10", None, "S")], vec![t("card", "10.50")]);
        usd_card.doc.input.currency = "USD".into();
        usd_card.doc.input.exchange_rate = Some(d("3.6725"));
        let r = report(&SessionData::default(), &[usd_card]);
        assert_eq!(
            r.drawers.iter().map(|x| x.currency.as_str()).collect::<Vec<_>>(),
            vec!["AED"],
            "nothing to count in USD"
        );
    }

    #[test]
    fn a_sale_takes_the_rate_of_its_own_day() {
        let day = |s: &str| crate::validate::parse_date(s).unwrap();
        let usd = |rate: &str, date: &str| PosCurrency { code: "USD".into(), rate: d(rate), date: date.into() };
        let settings = PosSettings {
            currencies: vec![usd("3.6730", "2026-12-12")],
            earlier_rates: vec![usd("3.6720", "2026-12-10"), usd("3.6725", "2026-12-11")],
            ..Default::default()
        };
        assert_eq!(settings.rate_on("USD", day("2026-12-12")).unwrap(), d("3.6730"));
        assert_eq!(settings.rate_on("USD", day("2026-12-11")).unwrap(), d("3.6725"), "an offline sale of yesterday");
        assert_eq!(
            settings.rate_on("USD", day("2026-12-13")).unwrap(),
            d("3.6730"),
            "yesterday's until today's is out"
        );
        let code = |r: AppResult<Decimal>| match r {
            Err(AppError::Api { code, .. }) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(code(settings.rate_on("USD", day("2026-12-14"))), "rate_outdated");
        assert_eq!(code(settings.rate_on("USD", day("2026-12-09"))), "rate_outdated", "no rate entered for that day");
        assert!(settings.rate_on("EUR", day("2026-12-12")).is_err());
    }

    #[test]
    fn a_till_keeps_only_a_rate_it_can_have_had() {
        let day = |s: &str| crate::validate::parse_date(s).unwrap();
        let eur = |rate: &str, date: &str| PosCurrency { code: "EUR".into(), rate: d(rate), date: date.into() };
        let settings = PosSettings {
            currencies: vec![eur("4.10", "2026-12-12"), eur("4.20", "2026-12-14")],
            earlier_rates: vec![eur("3.90", "2026-12-10"), eur("4.00", "2026-12-11"), eur("4.05", "2026-12-12")],
            ..Default::default()
        };
        // Opened on the 12th, before that day's rate was entered: the 11th's was still the last one.
        let had = |rate: &str, on: &str| settings.published("EUR", d(rate), day("2026-12-12"), day(on));
        assert_eq!(had("4.00", "2026-12-12"), Some(day("2026-12-11")));
        assert_eq!(had("4.05", "2026-12-12"), Some(day("2026-12-12")), "corrected the same day");
        assert_eq!(had("4.1", "2026-12-13"), Some(day("2026-12-12")));
        assert_eq!(had("3.90", "2026-12-12"), None, "replaced before the register opened");
        assert_eq!(had("4.20", "2026-12-13"), None, "of a day still to come");
        assert_eq!(had("400", "2026-12-12"), None, "entered by nobody");
        assert_eq!(settings.published("USD", d("4.00"), day("2026-12-12"), day("2026-12-12")), None);
        let told = |rate: &str, on: &str| settings.other_rate("EUR", d(rate), day(on));
        assert_eq!((told("4.10", "2026-12-12"), told("4.20", "2026-12-14")), (None, None));
        assert_eq!(told("4.05", "2026-12-12").as_deref(), Some("EUR: taken at 4.05, the day's rate is 4.10"));
        assert_eq!(told("4.00", "2026-12-14").as_deref(), Some("EUR: taken at 4.00, the day's rate is 4.20"));
        assert_eq!(told("4.20", "2026-12-20").as_deref(), Some("EUR: taken at 4.20, no rate was entered for the day"));
    }
}
