//! Point of sale (docs/POS.md): register sessions, sales and refunds at a shop counter.
//!
//! A sale is an ordinary invoice built from catalogue items and issued through the invoice engine (in the
//! POS number series), with its payments already in the document; a refund is a credit note against the
//! sale with the money paid back. The ledger, the VAT return and stock therefore follow from the documents
//! as for any invoice. Only what documents cannot carry lives here: which session took the money, the change
//! handed back, the drawer's float, cash in and out, and the count at closing, whose difference posts to cash
//! over and short.
use std::collections::HashMap;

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
use crate::validate::{Errors, Input};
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
];

const MAX: i64 = 1_000_000_000;
const TENDERS: [&str; 2] = ["cash", "card"];

/// UNTDID 4461 payment means on the document: 10 cash (posts to 1000 Cash), 48 bank card (1010 Bank).
fn means(method: &str) -> &'static str {
    if method == "cash" { "10" } else { "48" }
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
    /// The shop's registers. Once there are any, a session opens on one of them and sells from its location.
    pub registers: Vec<PosRegister>,
}

/// A register and the stock location it sells from (`None`: the default location, `inventory::location_for`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PosRegister {
    pub name: String,
    pub location_id: Option<Uuid>,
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
    fn rate(&self, code: &str) -> Option<Decimal> {
        self.currencies.iter().find(|c| c.code == code).map(|c| c.rate)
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
            registers: Vec::new(),
        }
    }
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PosSettings> {
    let data: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM pos_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    data.map_or(Ok(PosSettings::default()), |d| open_doc(&ctx.dek, "pos_settings", ctx.id, &d))
}

async fn store_settings(st: &AppState, ctx: &CompanyCtx, s: &PosSettings) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "INSERT INTO pos_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "pos_settings", ctx.id, s))
    .execute(&mut *tx)
    .await?;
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
    (*method == Method::GET && (tail.is_empty() || tail == "logo")) || tail == "pos" || tail.starts_with("pos/")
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
    let id = customers::insert(st, &engine(ctx), data).await?.id;
    settings.walk_in_customer_id = Some(id);
    store_settings(st, ctx, settings).await?;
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

/// The terminal transaction behind a card tender. The server asks the plugin itself whether it was approved.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct TerminalRef {
    pub install: String,
    pub terminal: String,
    pub transaction_id: String,
    /// The provider's reference and the masked card, from the terminal's answer.
    pub reference: Option<String>,
    pub card: Option<String>,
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
        if t.amount <= Decimal::ZERO {
            e.add(format!("payments.{i}.amount"), "out_of_range");
        } else {
            e.decimal(&format!("payments.{i}.amount"), t.amount, Decimal::ZERO, Decimal::from(MAX), 2);
        }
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
        if t.method == "card" {
            card += value;
        } else {
            cash += value;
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
        .filter(|t| t.method == "card")
        .map(|t| Tender {
            method: "card".into(),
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
    /// Terminal transactions already paid for a sale, so one approval never pays twice.
    pub terminal_txs: Vec<String>,
    pub note: Option<String>,
    pub closed_by: Option<Uuid>,
    /// Frozen when the session closes, so its Z report never changes afterwards.
    pub report: Option<Report>,
}

/// A sale's or refund's till record (`pos_sales.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SaleData {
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
        discounts += sign * round2(t.lines.iter().map(|l| l.discount).sum::<Decimal>() * fx);
        for b in &t.breakdown {
            let row = entry(
                &mut vat,
                |v| v.category == b.category,
                || VatTotal { category: b.category.clone(), rate: b.rate, ..Default::default() },
            );
            row.taxable += sign * round2(b.taxable * fx);
            row.tax += sign * round2(b.tax * fx);
        }
        let foreign: Decimal = d.sale.foreign.iter().map(|f| f.value).sum();
        let own = drawer(&mut drawers, currency, fx);
        for p in &d.sale.tenders {
            let amount = if p.method == "cash" && !refund { p.amount - foreign } else { p.amount };
            take(&mut tenders, &p.method, currency, amount, refund);
            if p.method == "cash" {
                if refund { drawers[own].cash_refunds += amount } else { drawers[own].cash_sales += amount }
            }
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
            json!({ "id": d.id, "kind": d.kind, "number": d.number, "total": d.doc.totals().tax_inclusive,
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
        .route("/api/companies/{cid}/pos/sessions/{id}/report", get(report_pdf))
        .route("/api/companies/{cid}/pos/items", get(till_items))
        .route("/api/companies/{cid}/pos/terminals", get(list_terminals))
        .route("/api/companies/{cid}/pos/terminal/sale", post(terminal_sale))
        .route("/api/companies/{cid}/pos/terminal/refund", post(terminal_refund))
        .route("/api/companies/{cid}/pos/terminal/status", post(terminal_status))
        .route("/api/companies/{cid}/pos/terminal/cancel", post(terminal_cancel))
        .route("/api/companies/{cid}/pos/customers", get(till_customers))
        .route("/api/companies/{cid}/pos/sales", get(find_sale).post(sell))
        .route("/api/companies/{cid}/pos/sales/{id}", get(read_sale))
        .route("/api/companies/{cid}/pos/sales/{id}/refund", post(refund))
}

fn settings_json(ctx: &CompanyCtx, s: &PosSettings) -> Value {
    json!({
        "settings": { "prefix": s.prefix, "cashier_max_discount": s.cashier_max_discount,
                      "cashier_refunds": s.cashier_refunds, "walk_in_customer_id": s.walk_in_customer_id,
                      "currencies": s.currencies, "registers": s.registers },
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
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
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
    e.finish()?;
    let mut s = load_settings(&st, &ctx).await?;
    s.currencies = currencies;
    s.registers = registers;
    s.prefix = req.prefix;
    s.cashier_max_discount = req.cashier_max_discount;
    s.cashier_refunds = req.cashier_refunds;
    store_settings(&st, &ctx, &s).await?;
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
    tx.commit().await?;
    ctx.audit(&st.db, "pos.session_opened", json!({ "session_id": id, "number": number })).await;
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
    tx.commit().await?;
    ctx.audit(&st.db, "pos.cash_moved", json!({ "session_id": id, "kind": req.kind })).await;
    Ok(Json(detail(&st, &ctx, &s).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CloseIn {
    counted: Decimal,
    /// Cash counted in each other currency the drawer took.
    counted_foreign: Vec<Counted>,
    note: Option<String>,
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
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let mut s = lock_session(&mut tx, &ctx, id).await?;
    // A sale still being issued is dropped (it fails) rather than landing after the count: once the session
    // is locked no new one can start, and the documents read below include every one issued meanwhile.
    sqlx::query(
        "DELETE FROM invoices WHERE company_id = $1 AND status = 'draft' \
         AND id IN (SELECT invoice_id FROM pos_sales WHERE session_id = $2)",
    )
    .bind(ctx.id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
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
    tx.commit().await?;
    ctx.audit(&st.db, "pos.session_closed", json!({ "session_id": id, "number": s.number })).await;
    let row = sqlx::query(session_sql!("WHERE s.id = $1 AND s.company_id = $2"))
        .bind(id)
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    Ok(Json(detail(&st, &ctx, &decode_session(&ctx, &row)?).await?))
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
        let (en, ar) = if t.method == "cash" { ("Cash", "نقدًا") } else { ("Card", "بطاقة") };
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

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SaleLineIn {
    pub item_id: Option<Uuid>,
    pub quantity: Decimal,
    /// Line and order discount together (the app compounds them); within the member's limit.
    pub discount_percent: Option<Decimal>,
    /// An offline sale only: the unit price (excluding VAT, in the sale's currency) the till charged from its
    /// copy of the catalogue. Online, the price always comes from the catalogue.
    pub unit_price: Option<Decimal>,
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
    pub offline: Option<OfflineIn>,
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

/// Takes the next number of the session's series under a lock on the session: the one an offline till
/// assigned (`want`) only if it is exactly the next. Only the device that opened the session sells in it.
async fn take_number(
    db: &mut PgConnection,
    ctx: &CompanyCtx,
    session: Uuid,
    device: Option<&str>,
    want: Option<u32>,
    series: &str,
    card_txs: &[String],
) -> AppResult<(String, u32)> {
    let row = sqlx::query("SELECT status, data FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(session)
        .bind(ctx.id)
        .fetch_one(&mut *db)
        .await?;
    if row.get::<String, _>("status") != "open" {
        return Err(AppError::conflict("session_closed", "This register session is closed"));
    }
    let mut data: SessionData = open_doc(&ctx.dek, "pos_sessions", session, row.get::<Vec<u8>, _>("data").as_slice())?;
    if let (Some(bound), Some(dev)) = (data.device.as_deref(), device) {
        if bound != dev {
            return Err(AppError::conflict("other_device", "This register session belongs to another device"));
        }
    }
    if data.series.is_empty() {
        data.series = series.into(); // a session opened before registers had series
    }
    let seq = data.receipts + 1;
    if want.is_some_and(|w| w != seq) {
        return Err(AppError::conflict("out_of_order", format!("The register's next receipt is number {seq}")));
    }
    if card_txs.iter().any(|t| data.terminal_txs.contains(t)) {
        return Err(AppError::conflict("terminal_used", "This terminal payment already paid a sale"));
    }
    data.terminal_txs.extend_from_slice(card_txs);
    data.receipts = seq;
    sqlx::query("UPDATE pos_sessions SET data = $3 WHERE id = $1 AND company_id = $2")
        .bind(session)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "pos_sessions", session, &data))
        .execute(&mut *db)
        .await?;
    Ok((receipt_number(&data.series, seq), seq))
}

/// Gives back a number whose sale could not be issued: the series' last, so the next sale takes it; one taken
/// after it is recorded as void on the session (its Z report lists it), so the gap is explained.
async fn release_number(st: &AppState, ctx: &CompanyCtx, session: Uuid, seq: u32) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    let blob: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM pos_sessions WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(session)
            .bind(ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let mut data: SessionData = open_doc(&ctx.dek, "pos_sessions", session, &blob)?;
    if data.receipts == seq {
        data.receipts -= 1;
    } else {
        data.voided.push(seq);
    }
    sqlx::query("UPDATE pos_sessions SET data = $3 WHERE id = $1 AND company_id = $2")
        .bind(session)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "pos_sessions", session, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Issues a pending document through the invoice engine. One that cannot be issued was never a sale: it is
/// dropped, so it neither lingers as a draft nor counts in the session, and its number goes back.
async fn issue(st: &AppState, ctx: &CompanyCtx, id: Uuid, number: Option<(&str, Uuid, u32)>) -> AppResult<Stored> {
    match invoices::issue_in_series(st, &engine(ctx), id, number.map(|n| n.0)).await {
        Ok(s) => {
            for p in &s.doc.payments {
                invoices::emit_payment(st, ctx, &s, p.id).await;
            }
            Ok(s)
        }
        Err(e) => {
            sqlx::query("DELETE FROM invoices WHERE id = $1 AND company_id = $2 AND status = 'draft'")
                .bind(id)
                .bind(ctx.id)
                .execute(&st.db)
                .await?;
            if let Some((_, session, seq)) = number {
                release_number(st, ctx, session, seq).await?;
            }
            Err(e)
        }
    }
}

fn payments(tenders: &[Tender], foreign: &[ForeignCash], date: &str) -> Vec<Payment> {
    let note =
        foreign.iter().map(|f| format!("{} {} at {}", f.currency, f.amount, f.rate)).collect::<Vec<_>>().join(", ");
    tenders
        .iter()
        .map(|t| Payment {
            id: Uuid::now_v7(),
            date: date.into(),
            amount: t.amount,
            method: means(&t.method).into(),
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
    let c = settings
        .currencies
        .iter()
        .find(|c| c.code == currency)
        .ok_or_else(|| AppError::field("currency", "invalid"))?;
    let published = crate::validate::parse_date(&c.date).ok_or_else(|| AppError::field("currency", "invalid"))?;
    if published < day - time::Duration::days(1) {
        return Err(AppError::conflict(
            "rate_outdated",
            format!("Update the {currency} rate to the Central Bank's rate of the day"),
        ));
    }
    Ok(Some(c.rate))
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

/// The card tenders paid on a terminal, checked with its plugin: approved, for the tender's amount, in the
/// sale's currency. The plugin's answer decides, not the till's; its reference and masked card are kept.
async fn verify_cards(st: &AppState, ctx: &CompanyCtx, tenders: &mut [Tender], currency: &str) -> AppResult<()> {
    for t in tenders.iter_mut() {
        let Some(r) = t.terminal.as_mut() else { continue };
        let tx = terminal::status(st, ctx, &r.install, &r.terminal, &r.transaction_id).await?;
        let amount_ok = tx.amount.is_none_or(|a| round2(a) == round2(t.amount));
        if tx.status != "approved" || !amount_ok || tx.currency.as_deref().is_some_and(|c| c != currency) {
            return Err(AppError::conflict("terminal_not_approved", "The terminal has not approved this card payment"));
        }
        (r.transaction_id, r.reference, r.card) = (tx.transaction_id, tx.reference, tx.card);
    }
    Ok(())
}

/// Rings up a sale: catalogue prices, the member's discount limit, tenders; issues the receipt. An offline
/// sale (`offline`) is the same sale made earlier without the network: it keeps its number, time and the
/// prices the till charged; differences from today's catalogue are kept on it and reported, not refused.
async fn sell(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SaleIn>) -> AppResult<Response> {
    can_sell(&ctx)?;
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let mut settings = load_settings(&st, &ctx).await?;
    let mut e = Errors::default();
    e.opt_text("device", &req.device, 64);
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
    // A retried sync of a sale already issued answers with its receipt.
    if let Some(o) = &req.offline {
        let done: Option<Uuid> = sqlx::query_scalar(
            "SELECT p.invoice_id FROM pos_sales p JOIN invoices i ON i.id = p.invoice_id \
             WHERE p.session_id = $1 AND i.company_id = $2 AND i.number = $3 AND i.status = 'issued'",
        )
        .bind(session.id)
        .bind(ctx.id)
        .bind(receipt_number(
            if session.data.series.is_empty() { &settings.prefix } else { &session.data.series },
            o.seq,
        ))
        .fetch_optional(&st.db)
        .await?;
        if let Some(id) = done {
            return Ok(Json(receipt(&st, &ctx, id).await?).into_response());
        }
        // Without the network: the walk-in customer only, no terminal.
        if req.customer_id.is_some() {
            e.add("customer_id", "invalid");
        }
    }
    let customer_id = match req.customer_id {
        Some(id) => id,
        None => walk_in(&st, &ctx, &mut settings).await?,
    };
    let day = sold_at.to_offset(time::macros::offset!(+4)).date();
    let currency = req.currency.as_deref().unwrap_or("AED").to_ascii_uppercase();
    let rate = sale_rate(&settings, &currency, day)?;
    if req.lines.is_empty() || req.lines.len() > 200 {
        e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
    }
    let catalogue: HashMap<Uuid, items::Item> =
        items::load_items(&st, &ctx).await?.into_iter().map(|i| (i.id, i)).collect();
    let limit = max_discount(&ctx, &settings);
    let (mut lines, mut conflicts) = (Vec::with_capacity(req.lines.len()), Vec::new());
    for (i, l) in req.lines.iter().enumerate() {
        // Online the price is the catalogue's, never the request's. Offline, archived items still count (they
        // were sold), at the price the till charged.
        let item = l.item_id.and_then(|id| catalogue.get(&id)).filter(|it| req.offline.is_some() || !it.data.archived);
        let Some((item, price)) =
            item.and_then(|it| Some((it, price_in(it.data.price, &it.data.currency, &currency, rate)?)))
        else {
            e.add(format!("lines.{i}.item_id"), "invalid");
            continue;
        };
        let charged = match (&req.offline, l.unit_price) {
            (Some(_), Some(p)) => {
                e.decimal(&format!("lines.{i}.unit_price"), p, Decimal::ZERO, Decimal::from(MAX), 4);
                if p != price {
                    conflicts.push(format!("{}: sold at {p}, catalogue now {price}", item.data.name));
                }
                p
            }
            _ => price,
        };
        if req.offline.is_some() && item.data.archived {
            conflicts.push(format!("{}: archived since", item.data.name));
        }
        let discount = l.discount_percent.filter(|d| !d.is_zero());
        if discount.is_some_and(|d| d > limit) {
            e.add(format!("lines.{i}.discount_percent"), "discount_limit");
        }
        let d = &item.data;
        lines.push(Line {
            description: d.description.clone().unwrap_or_else(|| d.name.clone()),
            name: Some(d.name.clone()),
            item_type: d.item_type.clone(),
            hs_code: d.hs_code.clone(),
            quantity: l.quantity,
            unit_code: d.unit_code.clone(),
            unit_price: charged,
            discount_percent: discount,
            tax_category: d.tax_category.clone(),
            exemption_code: d.exemption_code.clone(),
            item_id: Some(item.id),
            ..Default::default()
        });
    }
    e.finish()?;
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
        ..Default::default()
    };
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    let total = calc::compute(&input.lines, &[], rate.unwrap_or(Decimal::ONE)).tax_inclusive;
    let Settled { mut tenders, change, foreign } = settle(total, &req.payments, &currency, |c| settings.rate(c))?;
    if req.offline.is_some() && tenders.iter().any(|t| t.terminal.is_some()) {
        return Err(AppError::field("payments", "invalid")); // a terminal needs the network
    }
    verify_cards(&st, &ctx, &mut tenders, &currency).await?;
    let card_txs: Vec<String> =
        tenders.iter().filter_map(|t| t.terminal.as_ref().map(|r| r.transaction_id.clone())).collect();
    input.payment_means =
        if !tenders.is_empty() && tenders.iter().all(|t| t.method == "card") { "48" } else { "10" }.into();
    let doc = InvoiceDoc {
        payments: payments(&tenders, &foreign, &date),
        input,
        created_by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    let sale = SaleData {
        tenders,
        change,
        foreign,
        sold_at: Some(rfc3339(sold_at)),
        offline: req.offline.is_some(),
        conflicts,
        ..Default::default()
    };
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let want = req.offline.as_ref().map(|o| o.seq);
    let series = format!("{}{}-", settings.prefix, session.number);
    let (number, seq) = take_number(&mut tx, &ctx, session.id, req.device.as_deref(), want, &series, &card_txs).await?;
    insert_pending(&mut tx, &ctx, id, &doc, session.id, None, &sale).await?;
    tx.commit().await?;
    issue(&st, &ctx, id, Some((&number, session.id, seq))).await?;
    ctx.audit(&st.db, "pos.sale", json!({ "invoice_id": id, "session_id": session.id, "offline": sale.offline })).await;
    Ok((StatusCode::CREATED, Json(receipt(&st, &ctx, id).await?)).into_response())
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
    Ok(Json(
        all.iter()
            .filter(|i| !i.data.archived && i.data.currency == "AED")
            .map(|i| {
                let d = &i.data;
                json!({ "id": i.id, "name": d.name, "description": d.description, "sku": d.sku, "barcode": d.barcode,
                        "category": d.category, "item_type": d.item_type, "unit_code": d.unit_code, "price": d.price,
                        "currency": d.currency, "tax_category": d.tax_category, "on_hand": stock.get(&i.id).map(|v| v.on_hand) })
            })
            .collect(),
    ))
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

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RefundLine {
    /// Index of the line on the sale.
    pub line: usize,
    pub quantity: Decimal,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RefundIn {
    pub lines: Vec<RefundLine>,
    /// A card refund already approved on a terminal (`POST /pos/terminal/refund`); none: refunded by hand.
    pub terminal: Option<TerminalRef>,
    /// How the money goes back: cash (from this drawer) or card.
    pub method: String,
    pub reason: Option<String>,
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
    let session = own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let orig = invoices::load(&st, &ctx, id).await?;
    if !orig.issued() || orig.kind != "invoice" {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    let mut e = Errors::default();
    if req.lines.is_empty() || req.lines.len() > 200 {
        e.add("lines", if req.lines.is_empty() { "required" } else { "too_long" });
    }
    if !TENDERS.contains(&req.method.as_str()) {
        e.add("method", "invalid");
    }
    e.opt_text("reason", &req.reason, 500);
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    // Locks the sale, so two refunds of it never both pass the quantity check below.
    let linked: Option<Uuid> = sqlx::query_scalar(
        "SELECT session_id FROM pos_sales WHERE invoice_id = $1 AND company_id = $2 AND refund_of IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&mut *tx)
    .await?;
    if linked.is_none() {
        return Err(AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"));
    }
    let back = returned(&mut tx, &ctx, id).await?;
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
        lines.push(Line { quantity: r.quantity, ..sold.clone() });
    }
    e.finish()?;
    let mut input = invoices::note_input(&orig, false, Some(lines), Some("DL8.61.1.D".into()), req.reason);
    input.payment_means = means(&req.method).into();
    invoices::normalize(&mut input);
    invoices::validate(&input)?;
    let total = calc::compute(&input.lines, &[], Decimal::ONE).tax_inclusive;
    let card_back = match req.terminal.clone().filter(|_| req.method == "card") {
        Some(r) => {
            let mut check = [Tender { method: "card".into(), amount: total, currency: None, terminal: Some(r) }];
            verify_cards(&st, &ctx, &mut check, &input.currency).await?;
            check[0].terminal.take()
        }
        None => None,
    };
    let tenders: Vec<Tender> = (!total.is_zero())
        .then(|| Tender { method: req.method.clone(), amount: total, currency: None, terminal: card_back })
        .into_iter()
        .collect();
    let doc = InvoiceDoc {
        payments: payments(&tenders, &[], &input.issue_date),
        input,
        created_by: Some(ctx.auth.user_id),
        ..Default::default()
    };
    let cn = Uuid::now_v7();
    let sale =
        SaleData { tenders, returned: taken, sold_at: Some(rfc3339(OffsetDateTime::now_utc())), ..Default::default() };
    insert_pending(&mut tx, &ctx, cn, &doc, session.id, Some(id), &sale).await?;
    tx.commit().await?;
    issue(&st, &ctx, cn, None).await?;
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
    install: String,
    terminal: String,
    transaction_id: String,
    amount: Decimal,
    currency: Option<String>,
    /// A refund: the sale whose card is paid back.
    sale_id: Option<Uuid>,
}

/// Sends a card payment to a terminal; the till then polls `status` and may `cancel`. Only with an open
/// session of this member: the payment is for the sale on the till.
async fn terminal_sale(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<TerminalTx>> {
    can_sell(&ctx)?;
    own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let mut e = Errors::default();
    if req.amount <= Decimal::ZERO {
        e.add("amount", "out_of_range");
    } else {
        e.decimal("amount", req.amount, Decimal::ZERO, Decimal::from(MAX), 2);
    }
    e.finish()?;
    let currency = req.currency.unwrap_or_else(|| "AED".into()).to_ascii_uppercase();
    let reference = Uuid::now_v7().simple().to_string();
    Ok(Json(terminal::sale(&st, &ctx, &req.install, &req.terminal, req.amount, &currency, &reference).await?))
}

async fn terminal_status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<TerminalTx>> {
    can_sell(&ctx)?;
    Ok(Json(terminal::status(&st, &ctx, &req.install, &req.terminal, &req.transaction_id).await?))
}

async fn terminal_cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<TerminalTx>> {
    can_sell(&ctx)?;
    Ok(Json(terminal::cancel(&st, &ctx, &req.install, &req.terminal, &req.transaction_id).await?))
}

/// Pays `amount` back to the card a POS sale was paid with on a terminal; the refund itself is then recorded
/// with `POST /pos/sales/:id/refund` and the approved transaction.
async fn terminal_refund(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TerminalIn>,
) -> AppResult<Json<TerminalTx>> {
    can_sell(&ctx)?;
    if !can_refund(&ctx, &load_settings(&st, &ctx).await?) {
        return Err(AppError::forbidden());
    }
    own_session(&st, &ctx).await?.ok_or_else(no_session)?;
    let sale = req.sale_id.ok_or_else(|| AppError::field("sale_id", "required"))?;
    let blob: Vec<u8> = sqlx::query_scalar(
        "SELECT data FROM pos_sales WHERE invoice_id = $1 AND company_id = $2 AND refund_of IS NULL",
    )
    .bind(sale)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::conflict("not_refundable", "Only an issued POS sale can be refunded"))?;
    let data: SaleData = open_doc(&ctx.dek, "pos_sales", sale, &blob)?;
    let paid = data
        .tenders
        .iter()
        .find_map(|t| t.terminal.as_ref().map(|r| (r.clone(), t.amount)))
        .ok_or_else(|| AppError::conflict("no_terminal_payment", "This sale was not paid on a terminal"))?;
    if req.amount <= Decimal::ZERO || req.amount > paid.1 {
        return Err(AppError::field("amount", "out_of_range"));
    }
    let currency = invoices::load(&st, &ctx, sale).await?.doc.input.currency;
    let reference = Uuid::now_v7().simple().to_string();
    let r = paid.0;
    Ok(Json(
        terminal::refund(&st, &ctx, &r.install, &r.terminal, &r.transaction_id, req.amount, &currency, &reference)
            .await?,
    ))
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// Cash over and short of closed sessions (see `registry::module_postings`): the counted cash replaces the
/// expected cash in 1000 Cash, on the closing day (Gulf time).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Posting>> {
    let rows =
        sqlx::query("SELECT id, number, data, closed_at FROM pos_sessions WHERE company_id = $1 AND status = 'closed'")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    let mut out = Vec::new();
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
}
